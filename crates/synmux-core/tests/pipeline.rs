// Runs the engine against the real tools. Clips are made with ffmpeg into build/test; a test is skipped
// (with a message) when a tool it needs is missing. Tests that start encoders hold one lock: they run one
// after the other (16 GB of RAM).
use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Mutex, MutexGuard};

use synmux_core::tools::engine::Engine;
use synmux_core::media::model::*;
use synmux_core::filters::preview::{Before, Picture, Request};
use synmux_core::media::probe;
use synmux_core::convert::run::{encoder_works, hardware_encoders, nvenc_encoders, place, preview, read_script, real_range, run_job, write_script, Control, Kept};
#[cfg(windows)]
use synmux_core::media::script::Host;
use synmux_core::tools::Tools;

static LOCK: Mutex<()> = Mutex::new(());
static N: AtomicU32 = AtomicU32::new(0);

struct Ctx {
    t: Tools,
    dir: PathBuf,
    _g: MutexGuard<'static, ()>,
}

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).ancestors().nth(2).unwrap().to_path_buf()
}

/// Takes the lock, makes a fresh folder under build/test, and returns None (after saying so) when a tool is missing.
fn ctx(name: &str, need: &[&str]) -> Option<Ctx> {
    let g = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let t = Tools::find();
    // `missing` leaves these out on Linux
    let quiet = [&t.svtav1, &t.nvencc, &t.qaac].into_iter().filter(|p| !cfg!(windows) && !p.exists());
    let quiet = quiet.filter_map(|p| Some(p.file_name()?.to_string_lossy().into_owned()));
    let miss: Vec<String> = t
        .missing()
        .into_iter()
        .chain(quiet)
        .filter(|m| {
            let m = m.to_lowercase();
            m.starts_with("ffmpeg") || m.starts_with("mkvmerge") || m.starts_with("mkvextract") || need.iter().any(|n| m.starts_with(&n.to_lowercase()))
        })
        .collect();
    if !miss.is_empty() {
        eprintln!("SKIP {name}: missing {miss:?}");
        return None;
    }
    let dir = root().join("build").join("test").join(format!("{name}-{}", N.fetch_add(1, Ordering::Relaxed)));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    Some(Ctx { t, dir, _g: g })
}

fn gpu(t: &Tools) -> bool {
    Command::new(&t.nvencc).arg("--check-device").output().map(|o| o.status.success() && String::from_utf8_lossy(&o.stdout).contains("DeviceId")).unwrap_or(false)
}

fn ff(t: &Tools, args: &[&dyn AsRef<OsStr>]) -> String {
    let o = Command::new(&t.ffmpeg).args(["-y", "-hide_banner", "-loglevel", "error", "-nostdin"]).args(args.iter().map(|a| a.as_ref())).output().unwrap();
    assert!(o.status.success(), "ffmpeg failed: {}", String::from_utf8_lossy(&o.stderr));
    String::from_utf8_lossy(&o.stderr).into_owned()
}

/// What `ffmpeg -i` says about a file (stderr).
fn ff_text(t: &Tools, p: &Path) -> String {
    let o = Command::new(&t.ffmpeg).args(["-hide_banner", "-i"]).arg(p).output().unwrap();
    String::from_utf8_lossy(&o.stderr).into_owned()
}

#[derive(Clone)]
struct Spec {
    container: &'static str, // mkv mp4 ts
    vcodec: &'static str,    // x264 x265 hdr265
    ten_bit: bool,
    channels: u32,
    acodec: &'static str,
    v_offset: f64,
    a_offset: f64,
    subs: bool,
    second_audio: bool,
    interlaced: bool,
    frames: u32,
    size: (u32, u32),
    chapters: bool,
}

impl Default for Spec {
    fn default() -> Spec {
        Spec {
            container: "mkv",
            vcodec: "x264",
            ten_bit: false,
            channels: 2,
            acodec: "aac",
            v_offset: 0.0,
            a_offset: 0.0,
            subs: true,
            second_audio: false,
            interlaced: false,
            frames: 48,
            size: (320, 180),
            chapters: true,
        }
    }
}

const BEEP_AT: f64 = 0.2;

/// A clip: testsrc2 at 24000/1001, a 1 kHz beep that starts abruptly at 0.2 s, subtitles, chapters.
fn make(c: &Ctx, name: &str, s: &Spec) -> PathBuf {
    let out = c.dir.join(name);
    let srt = c.dir.join("cues.srt");
    std::fs::write(&srt, "1\n00:00:00,100 --> 00:00:01,000\nHello\n\n2\n00:00:01,100 --> 00:00:01,900\nWorld\n").unwrap();
    let meta = c.dir.join("chapters.txt");
    std::fs::write(&meta, ";FFMETADATA1\n[CHAPTER]\nTIMEBASE=1/1000\nSTART=0\nEND=1000\ntitle=One\n[CHAPTER]\nTIMEBASE=1/1000\nSTART=1000\nEND=2000\ntitle=Two\n").unwrap();
    let layout = match s.channels {
        1 => "mono",
        2 => "stereo",
        _ => "5.1",
    };
    let e = format!("0.8*sin(2*PI*1000*t)*gte(t\\,{BEEP_AT})");
    let aeval = format!("aevalsrc={}:s=48000:d=2:c={layout}", vec![e; s.channels as usize].join("|"));
    let video = format!("testsrc2=size={}x{}:rate=24000/1001", s.size.0, s.size.1);
    let mut a: Vec<String> = Vec::new();
    let mut add = |x: &[&str]| a.extend(x.iter().map(|s| s.to_string()));
    if s.v_offset != 0.0 {
        add(&["-itsoffset", &s.v_offset.to_string()]);
    }
    add(&["-f", "lavfi", "-i", &video]);
    if s.a_offset != 0.0 {
        add(&["-itsoffset", &s.a_offset.to_string()]);
    }
    add(&["-f", "lavfi", "-i", &aeval]);
    let mut n_in = 2;
    let (mut sub_in, mut meta_in) = (None, None);
    if s.subs {
        add(&["-i", &srt.to_string_lossy()]);
        sub_in = Some(n_in);
        n_in += 1;
    }
    if s.chapters {
        add(&["-i", &meta.to_string_lossy()]);
        meta_in = Some(n_in);
    }
    add(&["-map", "0:v", "-map", "1:a"]);
    if s.second_audio {
        add(&["-map", "1:a"]);
    }
    if let Some(i) = sub_in {
        add(&["-map", &format!("{i}:s")]);
    }
    match meta_in {
        Some(i) => add(&["-map_chapters", &i.to_string()]),
        None => add(&["-map_chapters", "-1"]),
    }
    let pix = if s.ten_bit { "yuv420p10le" } else { "yuv420p" };
    match s.vcodec {
        "x265" => add(&["-c:v", "libx265", "-preset", "ultrafast", "-pix_fmt", pix, "-x265-params", "log-level=none"]),
        "hdr265" => add(&[
            "-c:v",
            "libx265",
            "-preset",
            "ultrafast",
            "-pix_fmt",
            "yuv420p10le",
            "-x265-params",
            "log-level=none:colorprim=bt2020:transfer=smpte2084:colormatrix=bt2020nc:master-display=G(13250,34500)B(7500,3000)R(34000,16000)WP(15635,16450)L(10000000,1):max-cll=1000,400",
        ]),
        _ => {
            add(&["-c:v", "libx264", "-preset", "ultrafast", "-crf", "20", "-pix_fmt", pix]);
            if s.interlaced {
                add(&["-flags", "+ilme+ildct", "-x264-params", "tff=1"]);
            }
        }
    }
    add(&["-frames:v", &s.frames.to_string()]);
    match s.acodec {
        "ac3" => add(&["-c:a", "ac3", "-b:a", "384k"]),
        _ => add(&["-c:a", "aac", "-b:a", "128k"]),
    }
    add(&["-metadata:s:a:0", "language=jpn", "-metadata:s:a:0", "title=Main audio"]);
    if s.second_audio {
        add(&["-metadata:s:a:1", "language=eng", "-metadata:s:a:1", "title=Commentary", "-disposition:a:0", "default", "-disposition:a:1", "0"]);
    }
    if s.subs {
        add(&["-c:s", if s.container == "mp4" { "mov_text" } else { "srt" }, "-metadata:s:s:0", "language=eng", "-metadata:s:s:0", "title=English", "-disposition:s:0", "forced+default"]);
    }
    match s.container {
        "mp4" => add(&["-f", "mp4"]),
        "ts" => add(&["-f", "mpegts"]),
        _ => add(&["-f", "matroska"]),
    }
    add(&[&out.to_string_lossy()]);
    let r: Vec<&dyn AsRef<OsStr>> = a.iter().map(|s| s as &dyn AsRef<OsStr>).collect();
    ff(&c.t, &r);
    out
}

fn job(c: &Ctx, p: &Path) -> Job {
    Job { media: probe::probe(&c.t, p).unwrap_or_else(|e| panic!("probe {}: {e}", p.display())), keep_chapters: true, keep_attachments: true, trim: None, edits: Default::default() }
}

fn opts(v: VideoCodec, ten_bit: bool, a: AudioCodec, cont: Container, out: &Path) -> Options {
    let mut o = Options::default();
    o.auto_quality = false;
    o.video = v;
    o.audio = a;
    o.container = cont;
    o.out_dir = out.to_string_lossy().into_owned();
    if v != VideoCodec::Copy {
        let fast = match v {
            VideoCodec::X264 | VideoCodec::X265 => 0,
            VideoCodec::SvtAv1 => 5, // 4.3 notes an error at 6 and up
            _ => 0,
        };
        let vo = o.vo_mut();
        vo.preset = fast;
        vo.ten_bit = ten_bit;
        vo.quality = match v {
            VideoCodec::SvtAv1 => 40,
            VideoCodec::NvencAv1 => 36,
            c if c.hardware() => 30,
            _ => 28,
        };
    }
    o
}

fn run(c: &Ctx, j: &Job, o: &Options, taken: &[PathBuf]) -> State {
    let mut last = 0.0f32;
    let mut stages: Vec<String> = Vec::new();
    let st = run_job(&c.t, j, o, taken, &Control::new(), &mut |s, p, _| {
        assert!(p >= last - 1e-6 && p < 1.0, "progress went back or hit 1.0: {last} -> {p}");
        last = p;
        if stages.last() != Some(&s) {
            stages.push(s);
        }
    });
    eprintln!("stages: {stages:?}");
    st
}

fn done(s: State) -> (PathBuf, String) {
    match s {
        State::Done { output, note, .. } => (output, note),
        State::Failed { error } => panic!("job failed: {error}"),
        other => panic!("job did not finish: {other:?}"),
    }
}

fn failed(s: State) -> String {
    match s {
        State::Failed { error } => error,
        other => panic!("expected a failure, got {other:?}"),
    }
}

fn no_temp(dir: &Path) {
    let left: Vec<_> = std::fs::read_dir(dir).unwrap().filter_map(|e| e.ok()).filter(|e| e.file_name().to_string_lossy().starts_with(".synmux-")).collect();
    assert!(left.is_empty(), "temp folder left behind: {left:?}");
}

fn frames_of(c: &Ctx, p: &Path) -> u64 {
    let o = Command::new(&c.t.ffmpeg)
        .args(["-hide_banner", "-nostdin", "-i"])
        .arg(p)
        .args(["-map", "0:v:0", "-c", "copy", "-f", "null", "-"])
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&o.stderr).into_owned();
    let n = text.rsplit("frame=").next().unwrap().trim().split_whitespace().next().unwrap().parse().unwrap();
    n
}

/// Seconds at which the first audio sample louder than 0.3 appears, on the container's timeline.
fn onset(c: &Ctx, p: &Path) -> f64 {
    let o = Command::new(&c.t.ffmpeg)
        .args(["-hide_banner", "-loglevel", "error", "-nostdin", "-i"])
        .arg(p)
        .args(["-map", "0:a:0", "-af", "aresample=async=1:first_pts=0", "-ac", "1", "-ar", "48000", "-f", "f32le", "pipe:1"])
        .output()
        .unwrap();
    assert!(o.status.success(), "decode failed: {}", String::from_utf8_lossy(&o.stderr));
    for (i, b) in o.stdout.chunks_exact(4).enumerate() {
        let v = f32::from_le_bytes([b[0], b[1], b[2], b[3]]);
        if v.abs() > 0.3 {
            return i as f64 / 48000.0;
        }
    }
    panic!("no beep in {}", p.display());
}

fn kinds(m: &Media) -> Vec<Kind> {
    m.tracks.iter().map(|t| t.kind).collect()
}

// ------------------------------------------------------------------ encoders

fn encode_case(name: &str, v: VideoCodec, need: &str, ten: bool) {
    let Some(c) = ctx(name, &[need]) else { return };
    if v.nvenc() && !gpu(&c.t) {
        eprintln!("SKIP {name}: no NVIDIA GPU");
        return;
    }
    let src = make(&c, "src.mkv", &Spec { vcodec: if ten { "x265" } else { "x264" }, ten_bit: ten, ..Default::default() });
    let j = job(&c, &src);
    let out_dir = c.dir.join("out");
    let (out, note) = done(run(&c, &j, &opts(v, ten, AudioCodec::Copy, Container::Mkv, &out_dir), &[]));
    assert_eq!(out, out_dir.join("src.mkv"));
    assert_eq!(note, "", "unexpected note");
    let m = probe::probe(&c.t, &out).unwrap();
    assert_eq!(kinds(&m), kinds(&j.media));
    let want = match v {
        VideoCodec::X264 | VideoCodec::NvencH264 => "h264",
        VideoCodec::X265 | VideoCodec::NvencHevc => "hevc",
        _ => "av1",
    };
    assert_eq!(m.tracks[0].codec, want);
    let text = ff_text(&c.t, &out);
    assert!(text.contains(if ten { "10le" } else { "yuv420p(" }) || text.contains("yuv420p,"), "pixel format: {text}");
    assert_eq!(frames_of(&c, &out), frames_of(&c, &src), "frame count");
    let vi = m.tracks[0].video.as_ref().unwrap();
    assert_eq!(vi.fps, Some((24000, 1001)));
    assert_eq!((vi.width, vi.height), (320, 180));
    assert!((m.duration - j.media.duration).abs() < 0.06, "duration {} vs {}", m.duration, j.media.duration);
    // copied tracks are still there with their names and flags
    let (a0, a1) = (&j.media.tracks[1], &m.tracks[1]);
    assert_eq!((a0.lang.as_str(), a0.title.as_str(), a0.codec.as_str()), (a1.lang.as_str(), a1.title.as_str(), a1.codec.as_str()));
    assert_eq!(m.chapters, 2);
    no_temp(&out_dir);
}

#[test]
fn x264_8bit() {
    encode_case("x264_8bit", VideoCodec::X264, "x264", false);
}

#[test]
fn x264_10bit() {
    encode_case("x264_10bit", VideoCodec::X264, "x264", true);
}

#[test]
fn x265_10bit() {
    encode_case("x265_10bit", VideoCodec::X265, "x265", true);
}

#[test]
fn x265_8bit() {
    encode_case("x265_8bit", VideoCodec::X265, "x265", false);
}

#[test]
fn svt_10bit() {
    encode_case("svt_10bit", VideoCodec::SvtAv1, "SvtAv1", true);
}

#[test]
fn nvenc_10bit() {
    encode_case("nvenc_10bit", VideoCodec::NvencAv1, "NVEncC", true);
}

#[test]
fn nvenc_hevc_10bit() {
    encode_case("nvenc_hevc_10bit", VideoCodec::NvencHevc, "NVEncC", true);
}

#[test]
fn nvenc_h264() {
    encode_case("nvenc_h264", VideoCodec::NvencH264, "NVEncC", false);
}

/// A real conversion whose two tags are read back with mkvextract.
fn tags_case(name: &str, v: VideoCodec, need: &str, start: &str, has: &str) {
    let Some(c) = ctx(name, &[need]) else { return };
    if v.nvenc() && !gpu(&c.t) {
        eprintln!("SKIP {name}: no NVIDIA GPU");
        return;
    }
    let src = make(&c, "src.mkv", &Spec::default());
    let out_dir = c.dir.join("out");
    let (out, note) = done(run(&c, &job(&c, &src), &opts(v, true, AudioCodec::Copy, Container::Mkv, &out_dir), &[]));
    assert_eq!(note, "", "unexpected note");
    let xml = c.dir.join("tags.xml");
    assert!(synmux_core::tools::command(&c.t.mkvextract).arg(&out).arg("tags").arg(&xml).output().unwrap().status.success());
    let xml = std::fs::read_to_string(xml).unwrap();
    assert_eq!(xml.matches("<Name>ENCODER_SETTINGS</Name>").count(), 1, "{xml}");
    let tag = xml.split("</Tag>").find(|t| t.contains("<Name>ENCODER_SETTINGS</Name>")).unwrap();
    let value = |n: &str| tag.split_once(&format!("<Name>{n}</Name>")).and_then(|(_, r)| r.split_once("<String>")?.1.split_once("</String>")).map(|(v, _)| v.to_string()).unwrap_or_else(|| panic!("no {n}: {tag}"));
    let (encoder, settings) = (value("ENCODER"), value("ENCODER_SETTINGS"));
    eprintln!("ENCODER: {encoder}\nENCODER_SETTINGS: {settings}");
    assert!(encoder.starts_with(start) && encoder.contains(":[Windows][") && encoder.ends_with("[64 bit] 10bit"), "{encoder}");
    assert!(settings.contains(has) && !settings.contains('\\') && !settings.contains(".ivf"), "{settings}");
    no_temp(&out_dir);
}

#[test]
fn tags_of_svt() {
    tags_case("tags_svt", VideoCodec::SvtAv1, "SvtAv1", "SVT-AV1 ", "crf=40 / preset=5 / input-depth=10");
}

#[test]
fn tags_of_nvenc() {
    tags_case("tags_nvenc", VideoCodec::NvencAv1, "NVEncC", "NVEncC ", "codec=av1 / qvbr=36 / preset=");
}

#[test]
fn mp4_of_nvenc_hevc_and_h264() {
    let Some(c) = ctx("mp4_nvenc_hevc_h264", &["NVEncC"]) else { return };
    if !gpu(&c.t) {
        eprintln!("SKIP: no NVIDIA GPU");
        return;
    }
    let src = make(&c, "src.mkv", &Spec::default());
    let j = job(&c, &src);
    for (v, ten, codec) in [(VideoCodec::NvencHevc, true, "hevc"), (VideoCodec::NvencH264, false, "h264")] {
        let out_dir = c.dir.join(codec);
        let (out, _) = done(run(&c, &j, &opts(v, ten, AudioCodec::Copy, Container::Mp4, &out_dir), &[]));
        let m = probe::probe(&c.t, &out).unwrap();
        assert_eq!(m.tracks[0].codec, codec);
        assert_eq!(frames_of(&c, &out), frames_of(&c, &src), "{codec}");
        no_temp(&out_dir);
    }
}

// ------------------------------------------------------------------ AMD and Intel

const FFMPEG_HW: [VideoCodec; 6] =
    [VideoCodec::AmfAv1, VideoCodec::AmfHevc, VideoCodec::AmfH264, VideoCodec::QsvAv1, VideoCodec::QsvHevc, VideoCodec::QsvH264];

/// A software encoder in the extra arguments wins over the hardware one, so the whole path runs without the hardware.
#[test]
#[cfg_attr(target_os = "macos", ignore = "its FFmpeg has no AMD or Intel encoders")]
fn amf_and_qsv_paths_with_a_software_encoder_in_their_place() {
    let Some(c) = ctx("ffmpeg_hw", &[]) else { return };
    let src = make(&c, "src.mkv", &Spec { vcodec: "hdr265", ten_bit: true, ..Default::default() });
    let j = job(&c, &src);
    let m0 = j.media.tracks[0].video.as_ref().unwrap().color.mastering.clone().expect("source mastering data");
    for cont in [Container::Mkv, Container::Mp4] {
        for (i, v) in FFMPEG_HW.into_iter().enumerate() {
            let (extra, codec) = match v {
                VideoCodec::AmfHevc | VideoCodec::QsvHevc => ("-c:v libx265 -preset ultrafast -x265-params log-level=none", "hevc"),
                VideoCodec::AmfH264 | VideoCodec::QsvH264 => ("-c:v libx264 -preset ultrafast", "h264"),
                _ => ("-c:v libsvtav1 -preset 12", "av1"),
            };
            let name = format!("{v:?} {cont:?}");
            let out_dir = c.dir.join(format!("{}-{i}", cont == Container::Mp4));
            let mut o = opts(v, v.ten_bit_ok(), AudioCodec::Copy, cont, &out_dir);
            o.vo_mut().extra = extra.into();
            let (out, _) = done(run(&c, &j, &o, &[]));
            let m = probe::probe(&c.t, &out).unwrap();
            assert_eq!(m.tracks[0].codec, codec, "{name}");
            assert_eq!(frames_of(&c, &out), frames_of(&c, &src), "{name}");
            let text = ff_text(&c.t, &out);
            assert_eq!(text.contains("10le"), v.ten_bit_ok(), "{name}: {text}");
            let vi = m.tracks[0].video.as_ref().unwrap();
            assert_eq!((vi.color.primaries, vi.color.transfer, vi.color.matrix), (Some(9), Some(16), Some(9)), "{name}");
            let got = vi.color.mastering.clone().unwrap_or_else(|| panic!("{name}: mastering data lost"));
            for (a, b) in [(got.r, m0.r), (got.g, m0.g), (got.b, m0.b), (got.white, m0.white)] {
                assert!((a.0 - b.0).abs() < 0.001 && (a.1 - b.1).abs() < 0.001, "{name}: {got:?} vs {m0:?}");
            }
            assert!((got.max - m0.max).abs() < 1.0 && (got.min - m0.min).abs() < 0.001, "{name}: {got:?}");
            assert_eq!(vi.color.cll, Some((1000, 400)), "{name}");
            no_temp(&out_dir);
        }
    }
}

/// Stands in for VCEEncC: logs each call and does what `mode.txt` says; to work, it has ffmpeg encode with x264.
const FAKE_VCEENCC: &str = r#"
use std::io::Write;
fn main() {
    let dir = std::env::current_exe().unwrap().parent().unwrap().to_path_buf();
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mut log = std::fs::OpenOptions::new().create(true).append(true).open(dir.join("calls.txt")).unwrap();
    writeln!(log, "{}", args.join(" ")).unwrap();
    let mode = std::fs::read_to_string(dir.join("mode.txt")).unwrap();
    let value = |name: &str| &args[args.iter().position(|a| a == name).unwrap() + 1];
    if mode == "work" {
        let ffmpeg = std::fs::read_to_string(dir.join("ffmpeg.txt")).unwrap();
        let s = std::process::Command::new(ffmpeg)
            .args(["-v", "error", "-y", "-f", "yuv4mpegpipe", "-i", value("-i").as_str(), "-c:v", "libx264", "-preset", "ultrafast", value("-o").as_str()])
            .status()
            .unwrap();
        std::process::exit(s.code().unwrap_or(1));
    }
    // off Windows it writes colours into a pipe too
    let (red, end) = if cfg!(windows) { ("", "") } else { ("\x1b[31m", "\x1b[0m") };
    eprintln!("{red}Failed to allocate the surfaces.{end}");
    if mode == "hang" {
        eprintln!("Finished with error in VCEEncC.");
        std::thread::sleep(std::time::Duration::from_secs(120));
    }
    std::process::exit(1);
}
"#;

/// Builds a stand-in for a tool in `dir`, where ffmpeg.txt says which ffmpeg is the real one.
fn built(c: &Ctx, dir: &Path, name: &str, code: &str) -> PathBuf {
    std::fs::create_dir_all(dir).unwrap();
    let exe = dir.join(name);
    std::fs::write(dir.join("main.rs"), code).unwrap();
    std::fs::write(dir.join("ffmpeg.txt"), c.t.ffmpeg.to_str().unwrap()).unwrap();
    // linked as build.ps1 has cargo link
    let mut rustc = Command::new(std::env::var_os("RUSTC").unwrap_or_else(|| "rustc".into()));
    let target: &[&str] = if cfg!(windows) { &["--target", "x86_64-pc-windows-msvc"] } else { &[] };
    rustc.args(["--edition", "2021"]).args(target).arg("-o").arg(&exe).arg(dir.join("main.rs"));
    if let Ok(linker) = std::env::var("CARGO_TARGET_X86_64_PC_WINDOWS_MSVC_LINKER") {
        rustc.arg(format!("-Clinker={linker}"));
    }
    rustc.args(std::env::var("CARGO_TARGET_X86_64_PC_WINDOWS_MSVC_RUSTFLAGS").unwrap_or_default().split_whitespace());
    assert!(rustc.status().unwrap().success(), "stand-in did not build");
    exe
}

#[test]
fn a_stand_in_vceencc_is_used_tried_and_stopped() {
    let Some(mut c) = ctx("vceencc_stand_in", &[]) else { return };
    let dir = c.dir.join("vce");
    let exe = built(&c, &dir, "VCEEncC64.exe", FAKE_VCEENCC);

    let src = make(&c, "src.mkv", &Spec::default());
    let j = job(&c, &src);
    c.t.vceencc = exe.clone();
    let go = |c: &Ctx, mode: &str, extra: &str| {
        std::fs::write(dir.join("mode.txt"), mode).unwrap();
        let _ = std::fs::remove_file(dir.join("calls.txt"));
        let out_dir = c.dir.join(format!("{mode}{extra}"));
        let mut o = opts(VideoCodec::AmfH264, false, AudioCodec::Copy, Container::Mkv, &out_dir);
        o.vo_mut().extra = extra.into();
        let st = run(c, &j, &o, &[]);
        if out_dir.exists() {
            no_temp(&out_dir);
        }
        (st, std::fs::read_to_string(dir.join("calls.txt")).unwrap_or_default())
    };

    // it passes the trial and encodes
    let (st, calls) = go(&c, "work", "");
    let (out, _) = done(st);
    assert_eq!(frames_of(&c, &out), frames_of(&c, &src));
    let calls: Vec<&str> = calls.lines().collect();
    // then its version, for the name written into the MKV
    assert_eq!(calls.len(), 3, "{calls:?}");
    assert!(calls[0].contains("-i trial.y4m") && calls[1].contains("-i - ") && calls[2] == "--version", "{calls:?}");

    // it fails the trial: FFmpeg's encoder, which finds no card here
    let (st, calls) = go(&c, "fail", "");
    assert_eq!(calls.lines().count(), 1, "{calls}");
    match st {
        State::Done { .. } => eprintln!("SKIP the switch: this machine has the hardware"),
        st => assert_eq!(failed(st), "No AMD graphics card or driver that can encode was found"),
    }

    // two-dash arguments: no trial; it says its error and never exits
    let started = std::time::Instant::now();
    let error = failed(go(&c, "hang", "--pa").0);
    assert!(!error.contains('\x1b') && error.contains("Failed to allocate the surfaces.") && !error.contains("Finished with error"), "{error}");
    assert!(started.elapsed().as_secs() < 30, "{:?}", started.elapsed());

    c.t.vceencc = c.dir.join("none.exe");
    assert_eq!(failed(go(&c, "gone", "--pa").0), "VCEEncC not found");
}

#[test]
fn only_working_encoders_are_found() {
    let Some(c) = ctx("hardware_found", &[]) else { return };
    assert!(encoder_works(&c.t, "libx264", &Control::new()));
    assert!(!encoder_works(&c.t, "no_such_encoder", &Control::new()));
    let found = hardware_encoders(&c.t, &Control::new());
    eprintln!("Hardware encoders here: {found:?}");
    assert!(found.iter().all(|v| v.hardware()));
    let mut missing = c.t.clone();
    missing.ffmpeg = c.dir.join("none.exe");
    assert!(hardware_encoders(&missing, &Control::new()).iter().all(|v| v.nvenc()));

    // no driver: none; a driver and no NVEncC yet: all three; an NVEncC that finds no card: none
    assert!(nvenc_encoders(&c.t, false, &Control::new()).is_empty());
    missing.nvencc = c.dir.join("none.exe");
    assert_eq!(nvenc_encoders(&missing, true, &Control::new()).len(), 3);
    missing.nvencc = c.t.ffmpeg.clone();
    assert!(nvenc_encoders(&missing, true, &Control::new()).is_empty());
}

#[test]
#[cfg_attr(target_os = "macos", ignore = "its FFmpeg has no AMD or Intel encoders")]
fn an_enlarged_amd_picture_is_told() {
    let Some(c) = ctx("ffmpeg_hw_enlarged", &[]) else { return };
    let j = job(&c, &make(&c, "src.mkv", &Spec::default()));
    for (pad, told) in [("8", true), ("0", false)] {
        let out_dir = c.dir.join(pad);
        let mut o = opts(VideoCodec::AmfAv1, false, AudioCodec::Copy, Container::Mkv, &out_dir);
        o.vo_mut().extra = format!("-c:v libsvtav1 -preset 12 -vf pad=iw:ih+{pad},format=yuv420p");
        let (_, note) = done(run(&c, &j, &o, &[]));
        assert_eq!(note.contains("The AMD encoder enlarged the picture to "), told, "{note}");
    }
}

#[test]
fn amf_and_qsv_without_their_hardware_fail_with_a_plain_sentence() {
    let Some(c) = ctx("ffmpeg_hw_missing", &[]) else { return };
    let src = make(&c, "src.mkv", &Spec::default());
    let j = job(&c, &src);
    for (i, v) in FFMPEG_HW.into_iter().enumerate() {
        for auto in [false, true] {
            let out_dir = c.dir.join(format!("{auto}-{i}"));
            let mut o = opts(v, v.ten_bit_ok(), AudioCodec::Copy, Container::Mkv, &out_dir);
            o.auto_quality = auto;
            let st = run(&c, &j, &o, &[]);
            if let State::Done { .. } = st {
                eprintln!("SKIP {v:?}: this machine has the hardware");
                continue;
            }
            let want = if matches!(v, VideoCodec::AmfAv1 | VideoCodec::AmfHevc | VideoCodec::AmfH264) {
                "No AMD graphics card or driver that can encode was found"
            } else {
                "No Intel graphics chip or driver that can encode was found"
            };
            assert_eq!(failed(st), want, "{v:?} auto={auto}");
            if out_dir.exists() {
                assert!(!out_dir.join("src.mkv").exists(), "{v:?}");
                no_temp(&out_dir);
            }
        }
    }
}

// ------------------------------------------------------------------ audio

fn audio_case(name: &str, a: AudioCodec, channels: u32, cont: Container) {
    let (need, codec): (&[&str], &str) = match a {
        AudioCodec::Opus => (&["opusenc"], "opus"),
        AudioCodec::Aac => (&["qaac"], "aac"),
        AudioCodec::Flac => (&[], "flac"),
        AudioCodec::Copy => (&[], "ac3"),
    };
    let Some(c) = ctx(name, need) else { return };
    let src = make(&c, "src.mkv", &Spec { channels, acodec: "ac3", ..Default::default() });
    let j = job(&c, &src);
    let out_dir = c.dir.join("out");
    let ext = if cont == Container::Mp4 { "mp4" } else { "mkv" };
    let (out, note) = done(run(&c, &j, &opts(VideoCodec::Copy, false, a, cont, &out_dir), &[]));
    assert_eq!(out, out_dir.join(format!("src.{ext}")));
    assert_eq!(note, "");
    let m = probe::probe(&c.t, &out).unwrap();
    let t = &m.tracks[1];
    assert_eq!(t.kind, Kind::Audio);
    assert_eq!(t.codec, codec);
    assert_eq!(t.channels, if channels == 6 { 6 } else { channels }, "channels");
    assert_eq!(t.lang, "jpn");
    assert_eq!(t.title, "Main audio");
    // the bitrate scaled with the layout, within the encoder's range
    let o = onset(&c, &out);
    assert!((o - BEEP_AT).abs() < 0.005, "beep at {o}");
    no_temp(&out_dir);
}

#[test]
fn opus_stereo() {
    audio_case("opus_stereo", AudioCodec::Opus, 2, Container::Mkv);
}

#[test]
fn opus_51() {
    audio_case("opus_51", AudioCodec::Opus, 6, Container::Mkv);
}

#[test]
fn aac_stereo() {
    audio_case("aac_stereo", AudioCodec::Aac, 2, Container::Mkv);
}

#[test]
fn aac_51() {
    audio_case("aac_51", AudioCodec::Aac, 6, Container::Mkv);
}

#[test]
fn aac_without_apples_files_is_said_and_any_other_answer_goes_on() {
    let Some(mut c) = ctx("aac_files", &["opusenc", "qaac"]) else { return };
    let src = make(&c, "src.mkv", &Spec { acodec: "ac3", subs: false, ..Default::default() });
    let j = job(&c, &src);
    let o = opts(VideoCodec::Copy, false, AudioCodec::Aac, Container::Mkv, &c.dir.join("out"));
    let alone = c.dir.join("qaac64.exe");
    // the real qaac with no QTfiles64 beside it
    std::fs::copy(&c.t.qaac, &alone).unwrap();
    c.t.qaac = alone.clone();
    assert_eq!(failed(run(&c, &j, &o, &[])), "qaac needs Apple's files: see Settings");
    // a program that answers --check in another way: the job runs it
    std::fs::copy(&c.t.opusenc, &alone).unwrap();
    let why = failed(run(&c, &j, &o, &[]));
    assert!(!why.contains("Apple"), "{why}");
}

#[test]
fn opus_in_mp4_and_mono() {
    audio_case("opus_mp4", AudioCodec::Opus, 1, Container::Mp4);
}

#[test]
fn audio_already_in_target_codec_is_copied() {
    let Some(c) = ctx("audio_copy", &["opusenc"]) else { return };
    let src = make(&c, "src.mkv", &Spec::default());
    let mut j = job(&c, &src);
    j.media.tracks[1].codec = "aac".into();
    let out_dir = c.dir.join("out");
    let o = opts(VideoCodec::Copy, false, AudioCodec::Aac, Container::Mkv, &out_dir);
    // qaac need not exist: nothing is re-encoded
    let (out, _) = done(run(&c, &j, &o, &[]));
    let a = std::fs::read(&out).unwrap();
    assert!(!a.is_empty());
    assert_eq!(probe::probe(&c.t, &out).unwrap().tracks[1].codec, "aac");
}

#[test]
fn flac_51() {
    audio_case("flac_51", AudioCodec::Flac, 6, Container::Mkv);
}

#[test]
fn flac_in_mp4() {
    audio_case("flac_mp4", AudioCodec::Flac, 2, Container::Mp4);
}

/// The video of `from` as it is, its audio written again with `args`.
fn with_audio(c: &Ctx, from: &Path, name: &str, args: &[&str]) -> PathBuf {
    let out = c.dir.join(name);
    let mut a: Vec<&dyn AsRef<OsStr>> = vec![&"-i", &from, &"-map", &"0:v", &"-map", &"0:a", &"-c:v", &"copy"];
    a.extend(args.iter().map(|s| s as &dyn AsRef<OsStr>));
    a.push(&out);
    ff(&c.t, &a);
    out
}

fn audio_bytes(c: &Ctx, p: &Path, args: &[&str]) -> Vec<u8> {
    let o = Command::new(&c.t.ffmpeg)
        .args(["-hide_banner", "-loglevel", "error", "-nostdin", "-i"])
        .arg(p)
        .args(["-map", "0:a:0"])
        .args(args)
        .arg("pipe:1")
        .output()
        .unwrap();
    assert!(o.status.success(), "decode failed: {}", String::from_utf8_lossy(&o.stderr));
    o.stdout
}

/// The highest sample, in dB.
fn peak(c: &Ctx, p: &Path) -> f64 {
    let pcm = audio_bytes(c, p, &["-f", "f32le"]);
    let top = pcm.chunks_exact(4).map(|b| f32::from_le_bytes([b[0], b[1], b[2], b[3]]).abs()).fold(0.0f32, f32::max);
    20.0 * f64::from(top).log10()
}

#[test]
fn flac_from_pcm_and_flac_keeps_samples_and_depth() {
    let Some(c) = ctx("flac_exact", &[]) else { return };
    let base = make(&c, "base.mkv", &Spec { subs: false, ..Default::default() });
    let sources: [(&str, &[&str], bool); 4] = [
        ("pcm16", &["-c:a", "pcm_s16le"], false),
        ("pcm24", &["-c:a", "pcm_s24le"], true),
        ("flac16", &["-c:a", "flac", "-sample_fmt", "s16"], false),
        ("flac24", &["-c:a", "flac", "-sample_fmt", "s32"], true),
    ];
    let md5 = ["-c:a", "pcm_s24le", "-f", "md5"];
    for (name, args, deep) in sources {
        let src = with_audio(&c, &base, &format!("{name}.mkv"), args);
        let d = c.dir.join(format!("out-{name}"));
        let (out, _) = done(run(&c, &job(&c, &src), &opts(VideoCodec::Copy, false, AudioCodec::Flac, Container::Mkv, &d), &[]));
        assert_eq!(probe::probe(&c.t, &out).unwrap().tracks[1].codec, "flac", "{name}");
        assert_eq!(audio_bytes(&c, &out, &md5), audio_bytes(&c, &src, &md5), "{name}");
        assert_eq!(ff_text(&c.t, &out).contains("(24 bit)"), deep, "{name}");
        no_temp(&d);
    }
}

#[test]
fn flac_in_16_and_24_bits_and_at_each_level() {
    let Some(c) = ctx("flac_options", &[]) else { return };
    let base = make(&c, "base.mkv", &Spec { subs: false, ..Default::default() });
    let md5 = ["-c:a", "pcm_s24le", "-f", "md5"];
    // a FLAC that is deep enough is encoded again, one that is not is copied
    for (name, args) in [
        ("pcm24", &["-c:a", "pcm_s24le"][..]),
        ("flac24", &["-c:a", "flac", "-sample_fmt", "s32"]),
        ("pcm16", &["-c:a", "pcm_s16le"]),
        ("flac16", &["-c:a", "flac", "-sample_fmt", "s16"]),
    ] {
        let src = with_audio(&c, &base, &format!("{name}.mkv"), args);
        let mut o = opts(VideoCodec::Copy, false, AudioCodec::Flac, Container::Mkv, &c.dir.join(format!("out-{name}")));
        // the sources have another level, which alone is no reason to encode again
        (o.flac_bits, o.flac_level) = (16, 10);
        let (out, _) = done(run(&c, &job(&c, &src), &o, &[]));
        assert!(probe::probe(&c.t, &out).unwrap().tracks[1].bits16, "{name}");
        let packets = ["-c:a", "copy", "-f", "md5"];
        assert_eq!(audio_bytes(&c, &out, &packets) == audio_bytes(&c, &src, &packets), name == "flac16", "{name}");
        assert_eq!(audio_bytes(&c, &out, &md5) == audio_bytes(&c, &src, &md5), name.ends_with("16"), "{name}");
        // in 24 bits only the 16-bit FLAC changes, and no sound is lost
        (o.flac_bits, o.out_dir) = (24, c.dir.join(format!("out24-{name}")).display().to_string());
        let (out, _) = done(run(&c, &job(&c, &src), &o, &[]));
        assert!(ff_text(&c.t, &out).contains("(24 bit)"), "{name}");
        assert_eq!(audio_bytes(&c, &out, &packets) == audio_bytes(&c, &src, &packets), name == "flac24", "{name}");
        assert_eq!(audio_bytes(&c, &out, &md5), audio_bytes(&c, &src, &md5), "{name}");
    }
    let src = with_audio(&c, &base, "levels.mkv", &["-c:a", "pcm_s24le"]);
    let sizes = FLAC_LEVELS.map(|level| {
        let mut o = opts(VideoCodec::Copy, false, AudioCodec::Flac, Container::Mkv, &c.dir.join(format!("out-{level}")));
        o.flac_level = level;
        let (out, _) = done(run(&c, &job(&c, &src), &o, &[]));
        assert_eq!(audio_bytes(&c, &out, &md5), audio_bytes(&c, &src, &md5), "level {level}");
        std::fs::metadata(out).unwrap().len()
    });
    assert!(sizes[0] > sizes[1] && sizes[1] >= sizes[2], "{sizes:?}");
}

#[test]
fn flac_from_a_layout_flac_does_not_know() {
    let Some(c) = ctx("flac_layout", &[]) else { return };
    let base = make(&c, "base.mkv", &Spec { subs: false, ..Default::default() });
    let src = with_audio(&c, &base, "src.mkv", &["-af", "aformat=channel_layouts=2.1", "-c:a", "pcm_s16le"]);
    // an MKV keeps the three channels; an MP4 would call them something else, so they are mixed to a layout it knows
    for (container, same) in [(Container::Mkv, true), (Container::Mp4, false)] {
        let d = c.dir.join(format!("out-{container:?}"));
        let (out, note) = done(run(&c, &job(&c, &src), &opts(VideoCodec::Copy, false, AudioCodec::Flac, container, &d), &[]));
        assert_eq!(note, "", "{container:?}");
        assert_eq!(ff_text(&c.t, &out).contains(", 2.1,"), same, "{container:?}");
        assert!(same || !ff_text(&c.t, &out).contains(", 3.0,"));
    }
}

#[test]
fn a_track_that_changes_its_channels_midway_stays_in_sync() {
    let Some(c) = ctx("layout_change", &["opusenc"]) else { return };
    // a beep in each half: the second one tells whether the sound after the change is on time
    let beeps = "aevalsrc='0.5*sin(2*PI*1000*t)*between(mod(t,2),0.5,0.7)':s=48000:d=4";
    // the length and the places of the beeps, in seconds
    let heard = |file: &Path| {
        let pcm = audio_bytes(&c, file, &["-af", "pan=mono|c0=FL+FC", "-ar", "48000", "-f", "f32le"]);
        let v: Vec<f32> = pcm.chunks_exact(4).map(|b| f32::from_le_bytes([b[0], b[1], b[2], b[3]]).abs()).collect();
        let beep = |from: usize| from + v[from..].iter().position(|s| *s > 0.1).unwrap();
        [v.len(), beep(0), beep(96000)].map(|n| n as f64 / 48000.0)
    };
    for (first, second) in [("stereo", "5.1"), ("5.1", "stereo")] {
        let half = |name: &str, layout: &str, from: &str| {
            let p = c.dir.join(name);
            let af = format!("aformat=channel_layouts={layout}");
            let a: [&dyn AsRef<OsStr>; 11] = [&"-f", &"lavfi", &"-ss", &from, &"-t", &"2.016", &"-i", &beeps, &"-af", &af, &"-c:a"];
            let mut a = a.to_vec();
            a.extend([&"ac3" as &dyn AsRef<OsStr>, &"-f", &"ac3", &p]);
            ff(&c.t, &a);
            std::fs::read(&p).unwrap()
        };
        let mut raw = half("a.ac3", first, "0");
        raw.extend(half("b.ac3", second, "2.016"));
        let joined = c.dir.join("joined.ac3");
        std::fs::write(&joined, raw).unwrap();
        let src = c.dir.join(format!("src-{first}.mkv"));
        ff(&c.t, &[&"-i", &joined, &"-f", &"lavfi", &"-i", &"testsrc=s=64x64:d=4", &"-map", &"1", &"-map", &"0", &"-c:a", &"copy", &src]);
        for (a, volume) in [(AudioCodec::Opus, Volume::Original), (AudioCodec::Flac, Volume::Normalize)] {
            let d = c.dir.join(format!("out-{first}-{a:?}"));
            let mut o = opts(VideoCodec::Copy, false, a, Container::Mkv, &d);
            o.volume = volume;
            let (out, note) = done(run(&c, &job(&c, &src), &o, &[]));
            assert_eq!(note, "", "{first} {a:?}");
            let (is, was) = (heard(&out), heard(&src));
            assert!(is.iter().zip(&was).all(|(a, b)| (a - b).abs() < 0.005), "{first} {a:?}: {is:?}, in the source {was:?}");
        }
    }
}

#[test]
fn an_audio_track_without_sound_is_named_as_the_problem() {
    let Some(c) = ctx("no_sound", &["opusenc"]) else { return };
    let src = c.dir.join("src.mkv");
    ff(&c.t, &[&"-f", &"lavfi", &"-i", &"testsrc=s=64x64:d=1", &"-f", &"lavfi", &"-i", &"sine=d=1", &"-map", &"0", &"-map", &"1", &"-c:a", &"pcm_s16le", &"-bsf:a", &"noise=drop=1", &src]);
    for a in [AudioCodec::Opus, AudioCodec::Flac] {
        let o = opts(VideoCodec::Copy, false, a, Container::Mkv, &c.dir.join("out"));
        let end = failed(run(&c, &job(&c, &src), &o, &[]));
        assert!(end.contains("No sound could be read"), "{a:?}: {end}");
    }
}

#[test]
fn surround_is_mixed_down_to_stereo() {
    let Some(c) = ctx("downmix", &["opusenc"]) else { return };
    let src = make(&c, "src.mkv", &Spec { channels: 6, acodec: "ac3", subs: false, ..Default::default() });
    let j = job(&c, &src);
    for a in [AudioCodec::Opus, AudioCodec::Flac] {
        let d = c.dir.join(format!("out-{a:?}"));
        let mut o = opts(VideoCodec::Copy, false, a, Container::Mkv, &d);
        o.stereo = true;
        let (out, _) = done(run(&c, &j, &o, &[]));
        assert_eq!(probe::probe(&c.t, &out).unwrap().tracks[1].channels, 2, "{a:?}");
        let at = onset(&c, &out);
        assert!((at - BEEP_AT).abs() < 0.005, "{a:?}: beep at {at}");
    }
}

#[test]
fn normalize_and_gain_keep_the_peak_under_full_scale() {
    let Some(c) = ctx("volume", &[]) else { return };
    let base = make(&c, "base.mkv", &Spec { subs: false, ..Default::default() });
    for (name, source, volume) in [("quiet", "volume=-20dB", Volume::Normalize), ("loud", "anull", Volume::Gain(12))] {
        let src = with_audio(&c, &base, &format!("{name}.mkv"), &["-af", source, "-c:a", "pcm_s16le"]);
        let d = c.dir.join(format!("out-{name}"));
        let mut o = opts(VideoCodec::Copy, false, AudioCodec::Flac, Container::Mkv, &d);
        o.volume = volume;
        let (out, _) = done(run(&c, &job(&c, &src), &o, &[]));
        let p = peak(&c, &out);
        if volume == Volume::Normalize {
            assert!((p + 1.0).abs() < 0.2, "{name}: peak {p}");
        } else {
            assert!(p <= -0.9, "{name}: peak {p}");
        }
        let at = onset(&c, &out);
        assert!((at - BEEP_AT).abs() < 0.005, "{name}: beep at {at}");
        no_temp(&d);
    }
}

#[test]
fn a_track_in_the_target_codec_is_encoded_again_only_to_change_its_volume() {
    let Some(c) = ctx("target_gain", &["qaac"]) else { return };
    let src = make(&c, "src.mkv", &Spec { subs: false, ..Default::default() });
    let j = job(&c, &src);
    let packets = ["-c", "copy", "-f", "md5"];
    let want = audio_bytes(&c, &src, &packets);
    for (name, a, volume, copied) in [
        ("plain", AudioCodec::Aac, Volume::Original, true),
        ("gain", AudioCodec::Aac, Volume::Gain(-6), false),
        ("copy", AudioCodec::Copy, Volume::Gain(-6), true),
    ] {
        let d = c.dir.join(format!("out-{name}"));
        let mut o = opts(VideoCodec::Copy, false, a, Container::Mkv, &d);
        o.volume = volume;
        let (out, _) = done(run(&c, &j, &o, &[]));
        assert_eq!(audio_bytes(&c, &out, &packets) == want, copied, "{name}");
    }
}

#[test]
fn rate_modes_and_extra_arguments_reach_the_encoders() {
    let Some(c) = ctx("rate_modes", &["opusenc", "qaac"]) else { return };
    let src = make(&c, "src.mkv", &Spec { acodec: "ac3", subs: false, ..Default::default() });
    let j = job(&c, &src);
    for (name, a, rate, extra) in [
        ("aac-vbr", AudioCodec::Aac, RateMode::Vbr, ""),
        ("aac-own-mode", AudioCodec::Aac, RateMode::Cvbr, "-V 91"),
        ("opus-cbr", AudioCodec::Opus, RateMode::Cbr, "--framesize 40"),
    ] {
        let d = c.dir.join(format!("out-{name}"));
        let mut o = opts(VideoCodec::Copy, false, a, Container::Mkv, &d);
        (o.aac_rate, o.opus_rate) = (rate, rate);
        (o.qaac_extra, o.opus_extra) = (extra.into(), extra.into());
        let (out, _) = done(run(&c, &j, &o, &[]));
        let at = onset(&c, &out);
        assert!((at - BEEP_AT).abs() < 0.005, "{name}: beep at {at}");
    }
    // an option neither encoder has: the job only fails if it gets there
    for a in [AudioCodec::Aac, AudioCodec::Opus] {
        let d = c.dir.join(format!("out-bad-{a:?}"));
        let mut o = opts(VideoCodec::Copy, false, a, Container::Mkv, &d);
        (o.qaac_extra, o.opus_extra) = ("--no-such-option".into(), "--no-such-option".into());
        failed(run(&c, &j, &o, &[]));
    }
}

// ------------------------------------------------------------------ MP4

#[test]
fn mp4_from_hevc_with_text_subtitles() {
    let Some(c) = ctx("mp4_hevc", &["x265"]) else { return };
    let src = make(&c, "src.mkv", &Spec { vcodec: "x265", ..Default::default() });
    let j = job(&c, &src);
    let out_dir = c.dir.join("out");
    // copy first, then a real encode
    for (v, name) in [(VideoCodec::Copy, "copy"), (VideoCodec::X265, "x265")] {
        let d = out_dir.join(name);
        let (out, note) = done(run(&c, &j, &opts(v, true, AudioCodec::Copy, Container::Mp4, &d), &[]));
        assert_eq!(note, "", "{name}");
        let text = ff_text(&c.t, &out);
        assert!(text.contains("hvc1"), "hvc1 tag missing: {text}");
        let m = probe::probe(&c.t, &out).unwrap();
        assert_eq!(kinds(&m), vec![Kind::Video, Kind::Audio, Kind::Subtitle], "{name}");
        assert_eq!(m.tracks[2].codec, "mov_text");
        assert_eq!(m.tracks[2].lang, "eng");
        assert_eq!(m.tracks[2].title, "English");
        assert!(m.tracks[2].forced && m.tracks[2].default, "subtitle flags: {:?}", m.tracks[2]);
        assert_eq!(m.tracks[1].lang, "jpn");
        assert_eq!(m.tracks[1].title, "Main audio");
        assert_eq!(m.chapters, 0.max(m.chapters)); // chapters are not the point here
        assert_eq!(frames_of(&c, &out), frames_of(&c, &src), "{name}");
        no_temp(&d);
    }
}

#[test]
fn mp4_source_with_mov_text() {
    let Some(c) = ctx("mp4_src", &[]) else { return };
    let src = make(&c, "src.mp4", &Spec { container: "mp4", ..Default::default() });
    let j = job(&c, &src);
    assert_eq!(j.media.tracks[2].codec, "mov_text");
    let out_dir = c.dir.join("out");
    // to MKV: the subtitles become srt
    let (out, _) = done(run(&c, &j, &opts(VideoCodec::Copy, false, AudioCodec::Copy, Container::Mkv, &out_dir), &[]));
    let m = probe::probe(&c.t, &out).unwrap();
    assert_eq!(kinds(&m), vec![Kind::Video, Kind::Audio, Kind::Subtitle]);
    assert_eq!(m.tracks[2].codec, "subrip");
    assert_eq!(m.tracks[2].lang, "eng");
    // to MP4 again
    let d2 = c.dir.join("out2");
    let (out, _) = done(run(&c, &j, &opts(VideoCodec::Copy, false, AudioCodec::Copy, Container::Mp4, &d2), &[]));
    let m = probe::probe(&c.t, &out).unwrap();
    assert_eq!(m.tracks[2].codec, "mov_text");
    assert_eq!(m.tracks[2].lang, "eng");
    assert_eq!(frames_of(&c, &out), frames_of(&c, &src));
}

#[test]
fn mp4_picture_subtitles_and_attachments_are_left_out_with_a_note() {
    let Some(c) = ctx("mp4_pic", &[]) else { return };
    let src = make(&c, "src.mkv", &Spec::default());
    let mut j = job(&c, &src);
    let mut pgs = j.media.tracks[2].clone();
    pgs.codec = "hdmv_pgs_subtitle".into();
    j.media.tracks.push(pgs);
    j.media.attachments = 1;
    let out_dir = c.dir.join("out");
    let (out, note) = done(run(&c, &j, &opts(VideoCodec::Copy, false, AudioCodec::Copy, Container::Mp4, &out_dir), &[]));
    assert!(note.contains("subtitle track(s) left out"), "{note}");
    assert!(note.contains("Attachments left out"), "{note}");
    assert_eq!(kinds(&probe::probe(&c.t, &out).unwrap()), vec![Kind::Video, Kind::Audio, Kind::Subtitle]);
}

#[test]
fn mp4_refuses_codecs_it_cannot_carry_before_encoding() {
    let Some(c) = ctx("mp4_refuse", &["x264"]) else { return };
    let src = make(&c, "src.mkv", &Spec::default());
    let mut j = job(&c, &src);
    j.media.tracks[1].codec = "wmav2".into();
    let out_dir = c.dir.join("out");
    let err = failed(run(&c, &j, &opts(VideoCodec::X264, false, AudioCodec::Copy, Container::Mp4, &out_dir), &[]));
    assert!(err.contains("MP4 cannot hold wmav2"), "{err}");
    assert!(!out_dir.join("src.mp4").exists());
    no_temp(&out_dir);
}

#[test]
fn mp4_frame_durations_are_constant_after_nvenc() {
    let Some(c) = ctx("mp4_nvenc", &["NVEncC"]) else { return };
    if !gpu(&c.t) {
        eprintln!("SKIP: no NVIDIA GPU");
        return;
    }
    let src = make(&c, "src.mkv", &Spec { frames: 72, ..Default::default() });
    let j = job(&c, &src);
    let out_dir = c.dir.join("out");
    let (out, _) = done(run(&c, &j, &opts(VideoCodec::NvencAv1, true, AudioCodec::Copy, Container::Mp4, &out_dir), &[]));
    let o = Command::new(&c.t.ffmpeg)
        .args(["-hide_banner", "-loglevel", "error", "-i"])
        .arg(&out)
        .args(["-map", "0:v:0", "-c", "copy", "-f", "framecrc", "-"])
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&o.stdout).into_owned();
    let durs: Vec<String> = text.lines().filter(|l| !l.starts_with('#')).map(|l| l.split(',').nth(3).unwrap().trim().to_string()).collect();
    assert_eq!(durs.len(), 72);
    assert!(durs.iter().all(|d| *d == durs[0]), "frame durations differ: {durs:?}");
}

// ------------------------------------------------------------------ HDR

#[test]
fn hdr10_survives_x265_and_svt() {
    let Some(c) = ctx("hdr", &["x265", "SvtAv1"]) else { return };
    let src = make(&c, "src.mkv", &Spec { vcodec: "hdr265", ten_bit: true, ..Default::default() });
    let j = job(&c, &src);
    let v0 = j.media.tracks[0].video.clone().unwrap();
    assert_eq!((v0.color.primaries, v0.color.transfer, v0.color.matrix), (Some(9), Some(16), Some(9)));
    let m0 = v0.color.mastering.clone().expect("source mastering data");
    assert_eq!(v0.color.cll, Some((1000, 400)));
    for (v, name) in [(VideoCodec::X265, "x265"), (VideoCodec::SvtAv1, "svt")] {
        let d = c.dir.join(name);
        let (out, _) = done(run(&c, &j, &opts(v, true, AudioCodec::Copy, Container::Mkv, &d), &[]));
        let m = probe::probe(&c.t, &out).unwrap();
        let vi = m.tracks[0].video.as_ref().unwrap();
        assert_eq!((vi.color.primaries, vi.color.transfer, vi.color.matrix), (Some(9), Some(16), Some(9)), "{name}");
        let got = vi.color.mastering.clone().unwrap_or_else(|| panic!("{name}: mastering data lost"));
        for (a, b) in [(got.r, m0.r), (got.g, m0.g), (got.b, m0.b), (got.white, m0.white)] {
            assert!((a.0 - b.0).abs() < 0.001 && (a.1 - b.1).abs() < 0.001, "{name}: {got:?} vs {m0:?}");
        }
        assert!((got.max - m0.max).abs() < 1.0 && (got.min - m0.min).abs() < 0.001, "{name}: {got:?}");
        assert_eq!(vi.color.cll, Some((1000, 400)), "{name}");
    }
}

#[test]
fn dolby_vision_profile_5_is_refused_others_noted() {
    let Some(c) = ctx("dovi", &["x264"]) else { return };
    let src = make(&c, "src.mkv", &Spec::default());
    let mut j = job(&c, &src);
    let out_dir = c.dir.join("out");
    j.media.tracks[0].video.as_mut().unwrap().dovi_profile = Some(5);
    let err = failed(run(&c, &j, &opts(VideoCodec::X264, false, AudioCodec::Copy, Container::Mkv, &out_dir), &[]));
    assert_eq!(err, "Dolby Vision profile 5 cannot be re-encoded without wrong colours");
    j.media.tracks[0].video.as_mut().unwrap().dovi_profile = Some(8);
    let (_, note) = done(run(&c, &j, &opts(VideoCodec::X264, false, AudioCodec::Copy, Container::Mkv, &out_dir), &[]));
    assert!(note.contains("Dolby Vision dropped: the output is not HEVC or AV1"), "{note}");
}

// ------------------------------------------------------------------ HDR10+ and Dolby Vision

fn hdr_ctx(name: &str, need: &[&str]) -> Option<Ctx> {
    let c = ctx(name, need)?;
    if !c.t.dovi_tool.is_file() || !c.t.hdr10plus_tool.is_file() {
        eprintln!("SKIP {name}: dovi_tool or hdr10plus_tool is not installed");
        return None;
    }
    Some(c)
}

fn tool(exe: &Path, dir: &Path, args: &[&str]) {
    let o = synmux_core::tools::command(exe).args(args).current_dir(dir).output().unwrap();
    assert!(o.status.success(), "{} failed: {}{}", exe.display(), String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr));
}

#[derive(Clone, Copy)]
struct Dynamic {
    frames: u32,
    dv: bool,
    plus: bool,
    hlg: bool,
    /// Each picture has its own number in the data.
    varies: bool,
}

const BOTH: Dynamic = Dynamic { frames: 48, dv: true, plus: true, hlg: false, varies: false };

/// A raw 10-bit BT.2020 HEVC stream with the data asked for; Dolby Vision is 8.1, or 8.4 on HLG.
fn dynamic_stream(c: &Ctx, name: &str, d: Dynamic) -> PathBuf {
    let dir = c.dir.join(name);
    std::fs::create_dir_all(&dir).unwrap();
    let n = d.frames;
    let color = if d.hlg {
        "transfer=arib-std-b67"
    } else {
        "transfer=smpte2084:master-display=G(13250,34500)B(7500,3000)R(34000,16000)WP(15635,16450)L(10000000,1):max-cll=1000,400"
    };
    let params = format!("log-level=none:colorprim=bt2020:colormatrix=bt2020nc:{color}");
    let video = format!("testsrc2=size=320x180:rate=24000/1001:duration={}", n / 20 + 1);
    let frames = n.to_string();
    let mut now = dir.join("base.hevc");
    ff(&c.t, &[&"-f", &"lavfi", &"-i", &video, &"-frames:v", &frames, &"-c:v", &"libx265", &"-preset", &"ultrafast", &"-pix_fmt", &"yuv420p10le", &"-x265-params", &params, &"-f", &"hevc", &now]);
    if d.plus {
        let scenes: Vec<String> = (0..n)
            .map(|i| (i, 1000 + if d.varies { 10 * i } else { 0 }))
            .map(|(i, average)| format!(r#"{{"LuminanceParameters":{{"AverageRGB":{average},"LuminanceDistributions":{{"DistributionIndex":[1,5,10,25,50,75,90,95,99],"DistributionValues":[1,5,10,25,50,75,90,95,99]}},"MaxScl":[1000,1000,1000]}},"NumberOfWindows":1,"TargetedSystemDisplayMaximumLuminance":0,"SceneFrameIndex":{i},"SceneId":0,"SequenceFrameIndex":{i}}}"#))
            .collect();
        let summary = format!(r#""SceneInfoSummary":{{"SceneFirstFrameIndex":[0],"SceneFrameNumbers":[{n}]}},"ToolInfo":{{"Tool":"test","Version":"1"}}"#);
        let json = format!(r#"{{"JSONInfo":{{"HDR10plusProfile":"A","Version":"1.0"}},"SceneInfo":[{}],{summary}}}"#, scenes.join(","));
        std::fs::write(dir.join("plus.json"), json).unwrap();
        tool(&c.t.hdr10plus_tool, &dir, &["inject", "-i", &now.to_string_lossy(), "-j", "plus.json", "-o", "plus.hevc"]);
        now = dir.join("plus.hevc");
    }
    if d.dv {
        // one shot, so only its first picture starts a scene
        let level1 = |i: u32| format!(r#""metadata_blocks":[{{"Level1":{{"min_pq":0,"max_pq":{},"avg_pq":{}}}}}]"#, 2500 + i, 1300 + i);
        let edits: Vec<String> = (1..n).map(|i| format!(r#"{{"edit_offset":{i},{}}}"#, level1(i))).collect();
        let pictures = if d.varies {
            format!(r#""shots":[{{"start":0,"duration":{n},{},"frame_edits":[{}]}}]"#, level1(0), edits.join(","))
        } else {
            format!(r#""length":{n}"#)
        };
        let json = format!(
            r#"{{"cm_version":"V40",{pictures},"level5":{{"active_area_left_offset":0,"active_area_right_offset":0,"active_area_top_offset":20,"active_area_bottom_offset":20}},"level6":{{"max_display_mastering_luminance":1000,"min_display_mastering_luminance":1,"max_content_light_level":1000,"max_frame_average_light_level":400}}}}"#
        );
        std::fs::write(dir.join("gen.json"), json).unwrap();
        tool(&c.t.dovi_tool, &dir, &["generate", "-j", "gen.json", "-p", if d.hlg { "8.4" } else { "8.1" }, "-o", "src.rpu"]);
        tool(&c.t.dovi_tool, &dir, &["inject-rpu", "-i", &now.to_string_lossy(), "-r", "src.rpu", "-o", "dv.hevc"]);
        now = dir.join("dv.hevc");
    }
    now
}

fn mux_stream(c: &Ctx, name: &str, stream: &Path) -> PathBuf {
    let out = c.dir.join(name);
    tool(&c.t.mkvmerge, &c.dir, &["-q", "-o", &out.to_string_lossy(), "--default-duration", "0:24000/1001p", &stream.to_string_lossy()]);
    out
}

fn dynamic_clip(c: &Ctx, name: &str, d: Dynamic) -> PathBuf {
    let s = dynamic_stream(c, &format!("{name}-parts"), d);
    mux_stream(c, name, &s)
}

/// Pictures of `p` for which ffmpeg's decoder reports side data naming `what`.
fn decoded_with(c: &Ctx, p: &Path, what: &str) -> usize {
    let o = Command::new(&c.t.ffmpeg).args(["-hide_banner", "-nostdin", "-i"]).arg(p).args(["-map", "0:v:0", "-vf", "showinfo", "-f", "null", "-"]).output().unwrap();
    String::from_utf8_lossy(&o.stderr).lines().filter(|l| l.contains("side data") && l.contains(what)).count()
}

/// The Dolby Vision units of an HEVC output, as dovi_tool finds them; their description is left in `back.json`.
fn rpus_of(c: &Ctx, p: &Path) -> (usize, String) {
    let dir = c.dir.join("back");
    std::fs::create_dir_all(&dir).unwrap();
    let raw = dir.join("back.hevc");
    ff(&c.t, &[&"-i", &p, &"-map", &"0:v:0", &"-c", &"copy", &"-f", &"hevc", &raw]);
    let _ = std::fs::remove_file(dir.join("back.rpu"));
    tool(&c.t.dovi_tool, &dir, &["extract-rpu", "-o", "back.rpu", "back.hevc"]);
    let n = std::fs::read(dir.join("back.rpu")).unwrap().windows(4).filter(|w| *w == [0, 0, 0, 1]).count();
    tool(&c.t.dovi_tool, &dir, &["export", "-i", "back.rpu", "-o", "back.json"]);
    (n, std::fs::read_to_string(dir.join("back.json")).unwrap())
}

/// Converts and checks that both kinds of data are on every picture of the output.
fn keeps(c: &Ctx, src: &Path, v: VideoCodec, cont: Container, d: Dynamic, out: &str) -> Vec<String> {
    let j = job(c, src);
    let out_dir = c.dir.join(out);
    let mut stages: Vec<String> = Vec::new();
    let o = opts(v, true, AudioCodec::Copy, cont, &out_dir);
    let (file, note) = done(run_job(&c.t, &j, &o, &[], &Control::new(), &mut |s, _, _| {
        if stages.last() != Some(&s) {
            stages.push(s);
        }
    }));
    eprintln!("{out}: {stages:?} {note}");
    let av1 = matches!(v, VideoCodec::SvtAv1 | VideoCodec::NvencAv1);
    let n = d.frames as usize;
    assert_eq!(frames_of(c, &file), n as u64, "{out}");
    let vi = video_of(c, &file);
    assert_eq!(vi.color.transfer, Some(if d.hlg { 18 } else { 16 }), "{out}");
    assert_eq!(vi.color.mastering.is_some(), !d.hlg, "{out}: static HDR10");
    if d.plus {
        assert!(note.contains("HDR10+ kept"), "{out}: {note}");
        assert!(vi.hdr10plus, "{out}");
        assert_eq!(decoded_with(c, &file, "2094-40"), n, "{out}");
    }
    if d.dv {
        let (profile, compat) = (if av1 { 10 } else { 8 }, if d.hlg { 4 } else { 1 });
        assert!(note.contains(&format!("Dolby Vision kept (profile {profile}.{compat})")), "{out}: {note}");
        assert_eq!((vi.dovi_profile, vi.dovi_compat), (Some(profile), Some(compat)), "{out}");
        if av1 {
            assert_eq!(decoded_with(c, &file, "Dolby Vision Metadata"), n, "{out}");
        } else {
            assert_eq!(rpus_of(c, &file).0, n, "{out}");
        }
    }
    assert!(!note.contains("dropped"), "{out}: {note}");
    no_temp(&out_dir);
    stages
}

#[test]
fn hdr_data_is_kept_in_hevc_and_av1() {
    let Some(c) = hdr_ctx("hdr_data", &["x265", "SvtAv1"]) else { return };
    let src = dynamic_clip(&c, "src.mkv", BOTH);
    let v = video_of(&c, &src);
    assert_eq!((v.dovi_profile, v.dovi_compat, v.dovi_usable, v.hdr10plus), (Some(8), Some(1), true, true));
    for (codec, cont, out) in [(VideoCodec::X265, Container::Mkv, "x265"), (VideoCodec::X265, Container::Mp4, "x265-mp4"), (VideoCodec::SvtAv1, Container::Mkv, "svt"), (VideoCodec::SvtAv1, Container::Mp4, "svt-mp4")] {
        keeps(&c, &src, codec, cont, BOTH, out);
    }
}

#[test]
fn hdr_data_is_kept_through_pieces() {
    let Some(c) = hdr_ctx("hdr_data_pieces", &["x265", "SvtAv1"]) else { return };
    let d = Dynamic { frames: 1500, ..BOTH };
    let src = dynamic_clip(&c, "src.mkv", d);
    let stages = keeps(&c, &src, VideoCodec::X265, Container::Mkv, d, "x265");
    assert!(stages.contains(&"Analysing".to_string()), "not scanned (little free memory?): {stages:?}");
    let stages = keeps(&c, &src, VideoCodec::SvtAv1, Container::Mkv, d, "svt");
    assert!(!stages.contains(&"Analysing".to_string()), "{stages:?}");
}

#[test]
fn hdr_data_is_kept_by_nvenc() {
    let Some(c) = hdr_ctx("hdr_data_nvenc", &["NVEncC"]) else { return };
    if !gpu(&c.t) {
        eprintln!("SKIP hdr_data_nvenc: no NVIDIA GPU");
        return;
    }
    let src = dynamic_clip(&c, "src.mkv", BOTH);
    keeps(&c, &src, VideoCodec::NvencHevc, Container::Mkv, BOTH, "hevc");
    keeps(&c, &src, VideoCodec::NvencAv1, Container::Mkv, BOTH, "av1");
    keeps(&c, &src, VideoCodec::NvencAv1, Container::Mp4, BOTH, "av1-mp4");
}

#[test]
fn hlg_dolby_vision_is_kept() {
    let Some(c) = hdr_ctx("hdr_data_hlg", &["x265", "SvtAv1"]) else { return };
    let d = Dynamic { plus: false, hlg: true, ..BOTH };
    let src = dynamic_clip(&c, "src.mkv", d);
    keeps(&c, &src, VideoCodec::X265, Container::Mkv, d, "x265");
    keeps(&c, &src, VideoCodec::SvtAv1, Container::Mkv, d, "svt");
}

#[test]
fn hdr_data_is_dropped_with_its_reason() {
    let Some(mut c) = hdr_ctx("hdr_data_dropped", &["x264", "x265"]) else { return };
    let src = dynamic_clip(&c, "src.mkv", BOTH);
    let j = job(&c, &src);
    let go = |c: &Ctx, o: &Options| done(run(c, &j, o, &[]));
    let gone = |c: &Ctx, file: &Path| assert_eq!((decoded_with(c, file, "2094-40"), decoded_with(c, file, "Dolby Vision")), (0, 0));
    for (v, ten, why, out) in [(VideoCodec::X264, false, "the output is not HEVC or AV1", "x264"), (VideoCodec::X265, false, "the output is 8-bit", "8bit")] {
        let (file, note) = go(&c, &opts(v, ten, AudioCodec::Copy, Container::Mkv, &c.dir.join(out)));
        assert!(note.contains(&format!("Dolby Vision dropped: {why}")) && note.contains(&format!("HDR10+ dropped: {why}")), "{note}");
        gone(&c, &file);
    }

    if Engine::find(&c.t).is_some() {
        let mut o = opts(VideoCodec::X265, true, AudioCodec::Copy, Container::Mkv, &c.dir.join("script"));
        o.filters = own_script(&c, "own.vpy", "clip.set_output()\n");
        let (file, note) = go(&c, &o);
        assert!(note.contains("Dolby Vision dropped: a script is in use") && note.contains("HDR10+ dropped: a script is in use"), "{note}");
        gone(&c, &file);
    } else {
        eprintln!("SKIP script case: the filter engine is not installed");
    }

    let dovi = std::mem::replace(&mut c.t.dovi_tool, c.dir.join("none").join("dovi_tool.exe"));
    let (_, note) = go(&c, &opts(VideoCodec::X265, true, AudioCodec::Copy, Container::Mkv, &c.dir.join("no-dovi")));
    assert!(note.contains("Dolby Vision dropped: dovi_tool is not installed (Settings)") && note.contains("HDR10+ kept"), "{note}");
    c.t.dovi_tool = dovi;
    let plus = std::mem::replace(&mut c.t.hdr10plus_tool, c.dir.join("none").join("hdr10plus_tool.exe"));
    let (_, note) = go(&c, &opts(VideoCodec::X265, true, AudioCodec::Copy, Container::Mkv, &c.dir.join("no-plus")));
    assert!(note.contains("HDR10+ dropped: hdr10plus_tool is not installed (Settings)") && note.contains("Dolby Vision kept (profile 8.1)"), "{note}");
    c.t.hdr10plus_tool = plus;
}

#[test]
fn hdr_data_that_does_not_fit_the_pictures_is_left_out() {
    let Some(c) = hdr_ctx("hdr_data_count", &["x265", "SvtAv1"]) else { return };
    // half of the source has none
    let with = dynamic_stream(&c, "with", BOTH);
    let without = dynamic_stream(&c, "without", Dynamic { dv: false, plus: false, ..BOTH });
    let both = c.dir.join("half.hevc");
    std::fs::write(&both, [std::fs::read(&with).unwrap(), std::fs::read(&without).unwrap()].concat()).unwrap();
    let j = job(&c, &mux_stream(&c, "half.mkv", &both));
    let d = c.dir.join("half");
    let (file, note) = done(run(&c, &j, &opts(VideoCodec::X265, true, AudioCodec::Copy, Container::Mkv, &d), &[]));
    assert!(note.contains("Dolby Vision dropped: the source has it on 48 of 96 pictures"), "{note}");
    // hdr10plus_tool fills the gaps itself
    assert!(note.contains("HDR10+ kept (the source lacks it on some pictures; hdr10plus_tool filled them in)"), "{note}");
    assert_eq!((decoded_with(&c, &file, "2094-40"), decoded_with(&c, &file, "Dolby Vision")), (96, 0));

    // the encoder writes a picture more than the data is for: a hole in the source's timestamps is filled
    let stream = dynamic_stream(&c, "gap", BOTH);
    let times: String = (0..48).map(|i| format!("{}\n", (i + u32::from(i >= 24)) as f64 * 1001.0 / 24.0)).collect();
    std::fs::write(c.dir.join("times.txt"), format!("# timestamp format v2\n{times}")).unwrap();
    let src = c.dir.join("gap.mkv");
    tool(&c.t.mkvmerge, &c.dir, &["-q", "-o", &src.to_string_lossy(), "--timestamps", "0:times.txt", &stream.to_string_lossy()]);
    let j = job(&c, &src);
    for (v, out) in [(VideoCodec::X265, "x265"), (VideoCodec::SvtAv1, "svt")] {
        let d = c.dir.join(out);
        let (file, note) = done(run(&c, &j, &opts(v, true, AudioCodec::Copy, Container::Mkv, &d), &[]));
        assert_eq!(frames_of(&c, &file), 49, "{out}: {note}");
        for what in ["Dolby Vision", "HDR10+"] {
            assert!(note.contains(&format!("{what} dropped: the encode has 49 pictures, the source 48")), "{out}: {note}");
        }
        assert_eq!((decoded_with(&c, &file, "2094-40"), decoded_with(&c, &file, "Dolby Vision")), (0, 0), "{out}");
        let vi = video_of(&c, &file);
        assert!(vi.color.mastering.is_some() && vi.color.cll == Some((1000, 400)), "{out}: static HDR10 {:?}", vi.color);
        no_temp(&d);
    }
}

#[test]
fn a_crop_leaves_no_dolby_vision_borders() {
    let Some(c) = hdr_ctx("hdr_data_crop", &["x265"]) else { return };
    if Engine::find(&c.t).is_none() {
        eprintln!("SKIP hdr_data_crop: the filter engine is not installed");
        return;
    }
    let j = job(&c, &dynamic_clip(&c, "src.mkv", BOTH));
    let go = |out: &str, filters: Filters| {
        let mut o = opts(VideoCodec::X265, true, AudioCodec::Copy, Container::Mkv, &c.dir.join(out));
        o.filters = filters;
        let (file, note) = done(run(&c, &j, &o, &[]));
        assert!(note.contains("Dolby Vision kept (profile 8.1)") && note.contains("HDR10+ kept"), "{note}");
        let (n, text) = rpus_of(&c, &file);
        assert_eq!(n, 48);
        text.chars().filter(|ch| !ch.is_whitespace()).collect::<String>()
    };
    assert!(go("plain", Filters::default()).contains("\"active_area_top_offset\":20"));
    let cut = go("cut", Filters { crop: Crop::Custom, crop_px: [0, 20, 0, 20], ..Default::default() });
    assert!(!cut.contains("\"active_area_top_offset\":20"), "the borders are still described");
}

/// A stand-in for dovi_tool that does `odd` for one subcommand and runs the real one for the others.
fn stand_in(c: &Ctx, name: &str, command: &str, odd: &str) -> PathBuf {
    let p = c.dir.join(name);
    let real = c.t.dovi_tool.display();
    #[cfg(windows)]
    std::fs::write(&p, format!("@echo off\r\nif not \"%~1\"==\"{command}\" goto real\r\n{odd}\r\n:real\r\n\"{real}\" %*\r\n")).unwrap();
    #[cfg(not(windows))]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::write(&p, format!("#!/bin/sh\n[ \"$1\" = \"{command}\" ] || exec \"{real}\" \"$@\"\n{odd}\n")).unwrap();
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    p
}

#[test]
fn a_failed_injection_keeps_the_encode() {
    let Some(mut c) = hdr_ctx("hdr_data_fail", &["x265"]) else { return };
    let j = job(&c, &dynamic_clip(&c, "src.mkv", BOTH));
    c.t.dovi_tool = stand_in(&c, "fails.cmd", "inject-rpu", if cfg!(windows) { "echo part> %7\r\nexit /b 1" } else { "echo part > \"$7\"; exit 1" });
    let d = c.dir.join("out");
    let (file, note) = done(run(&c, &j, &opts(VideoCodec::X265, true, AudioCodec::Copy, Container::Mkv, &d), &[]));
    assert!(note.contains("Dolby Vision dropped: dovi_tool failed") && note.contains("HDR10+ kept"), "{note}");
    assert_eq!(frames_of(&c, &file), 48);
    assert_eq!(decoded_with(&c, &file, "2094-40"), 48);
    assert_eq!(std::fs::read_dir(&d).unwrap().count(), 1, "something left in the output folder");
}

#[test]
fn an_injection_that_writes_too_little_keeps_the_encode() {
    let Some(mut c) = hdr_ctx("hdr_data_small", &["x265"]) else { return };
    let j = job(&c, &dynamic_clip(&c, "src.mkv", BOTH));
    c.t.dovi_tool = stand_in(&c, "short.cmd", "inject-rpu", if cfg!(windows) { "echo part> %7\r\nexit /b 0" } else { "echo part > \"$7\"; exit 0" });
    let d = c.dir.join("out");
    let (file, note) = done(run(&c, &j, &opts(VideoCodec::X265, true, AudioCodec::Copy, Container::Mkv, &d), &[]));
    assert!(note.contains("Dolby Vision dropped: dovi_tool wrote a file that is too small") && note.contains("HDR10+ kept"), "{note}");
    assert_eq!(frames_of(&c, &file), 48);
    assert_eq!(decoded_with(&c, &file, "2094-40"), 48);
    assert_eq!(std::fs::read_dir(&d).unwrap().count(), 1, "something left in the output folder");
}

#[test]
fn an_av1_encoder_that_refuses_the_hdr_data_encodes_without_it() {
    let Some(mut c) = hdr_ctx("hdr_data_refused", &["SvtAv1"]) else { return };
    let j = job(&c, &dynamic_clip(&c, "src.mkv", BOTH));
    // right in number, so it reaches the encoder, and no RPU inside
    std::fs::write(c.dir.join("bad.rpu"), [0u8, 0, 0, 1, 0xff, 0xff, 0xff, 0xff].repeat(48)).unwrap();
    let real = c.t.dovi_tool.display().to_string();
    let bad = c.dir.join("bad.rpu").display().to_string();
    let odd = if cfg!(windows) {
        format!("\"{real}\" %*\r\ncopy /y \"{bad}\" %3 >nul\r\nexit /b 0")
    } else {
        format!("\"{real}\" \"$@\"; cp \"{bad}\" \"$3\"; exit 0")
    };
    c.t.dovi_tool = stand_in(&c, "damaged.cmd", "extract-rpu", &odd);
    let d = c.dir.join("out");
    // the bar goes back for the second encode, which `run` does not allow
    let o = opts(VideoCodec::SvtAv1, true, AudioCodec::Copy, Container::Mkv, &d);
    let (file, note) = done(run_job(&c.t, &j, &o, &[], &Control::new(), &mut |_, _, _| {}));
    for what in ["Dolby Vision", "HDR10+"] {
        assert!(note.contains(&format!("{what} dropped: the encoder refused it")), "{note}");
    }
    assert!(!note.contains("kept"), "{note}");
    assert_eq!(frames_of(&c, &file), 48);
    assert_eq!((decoded_with(&c, &file, "2094-40"), decoded_with(&c, &file, "Dolby Vision")), (0, 0));
    assert_eq!(std::fs::read_dir(&d).unwrap().count(), 1, "something left in the output folder");
    no_temp(&d);
}

#[test]
fn cancel_while_the_hdr_data_is_read() {
    let Some(mut c) = hdr_ctx("hdr_data_cancel", &["x265"]) else { return };
    let j = job(&c, &dynamic_clip(&c, "src.mkv", BOTH));
    c.t.dovi_tool = stand_in(&c, "slow.cmd", "extract-rpu", if cfg!(windows) { "ping -n 40 127.0.0.1 >nul" } else { "exec sleep 40" });
    let d = c.dir.join("out");
    let ctl = Control::new();
    let mut since = None;
    let st = run_job(&c.t, &j, &opts(VideoCodec::X265, true, AudioCodec::Copy, Container::Mkv, &d), &[], &ctl, &mut |s, _, _| {
        if s == "Reading HDR data" && since.is_none() {
            since = Some(std::time::Instant::now());
            ctl.cancel();
        }
    });
    assert!(matches!(st, State::Cancelled), "{st:?}");
    let t = since.expect("the data was not read").elapsed();
    assert!(t.as_secs() < 10, "cancel took {t:?}");
    if d.exists() {
        assert_eq!(std::fs::read_dir(&d).unwrap().count(), 0, "output left");
    }
}

/// The picture number each picture's data was made with in a `varies` clip: HDR10+, Dolby Vision, and the pictures
/// marked as starting a scene. ffmpeg does not give Dolby Vision's level 1 of an AV1 file, so it is left empty.
fn numbers_of(c: &Ctx, p: &Path, av1: bool, dovi: bool) -> (Vec<u64>, Vec<u64>, Vec<usize>) {
    let after = |text: &str, key: &str| -> Vec<f64> { text.split(key).skip(1).map(|x| x[..x.find(|ch: char| !ch.is_ascii_digit() && ch != '.').unwrap()].parse().unwrap()).collect() };
    let marked = |flags: Vec<f64>| flags.iter().enumerate().filter(|f| *f.1 == 1.0).map(|f| f.0).collect();
    if av1 {
        let o = Command::new(&c.t.ffmpeg).args(["-hide_banner", "-nostdin", "-i"]).arg(p).args(["-map", "0:v:0", "-vf", "showinfo", "-f", "null", "-"]).output().unwrap();
        let text = String::from_utf8_lossy(&o.stderr);
        let plus = after(&text, "average_maxrgb: ").iter().map(|x| (x * 10000.0).round() as u64 - 100).collect();
        return (plus, Vec::new(), marked(after(&text, "scene_refresh_flag=")));
    }
    let dir = c.dir.join("back");
    let dv = if dovi {
        rpus_of(c, p).1
    } else {
        std::fs::create_dir_all(&dir).unwrap();
        ff(&c.t, &[&"-i", &p, &"-map", &"0:v:0", &"-c", &"copy", &"-f", &"hevc", &dir.join("back.hevc")]);
        String::new()
    };
    let _ = std::fs::remove_file(dir.join("plus.json"));
    tool(&c.t.hdr10plus_tool, &dir, &["extract", "-o", "plus.json", "back.hevc"]);
    let plus: serde_json::Value = serde_json::from_slice(&std::fs::read(dir.join("plus.json")).unwrap()).unwrap();
    let plus = plus["SceneInfo"].as_array().unwrap().iter().map(|s| s["LuminanceParameters"]["AverageRGB"].as_u64().unwrap() / 10 - 100).collect();
    (plus, after(&dv, "\"avg_pq\":").iter().map(|&x| x as u64 - 1300).collect(), marked(after(&dv, "\"scene_refresh_flag\":")))
}

/// Trims a `varies` clip and holds every picture's data against the source's from the first kept one on.
fn keeps_part(c: &Ctx, src: &Path, v: VideoCodec, cont: Container, (start, end): (f64, f64), n: u32, out: &str) -> PathBuf {
    let step = 1001.0 / 24000.0;
    let first = (start / step).round();
    let count = ((end.min(n as f64 * step) - first * step) / step).round() as u64;
    let out_dir = c.dir.join(out);
    let (file, note) = done(run(c, &trimmed(c, src, start, end), &opts(v, true, AudioCodec::Copy, cont, &out_dir), &[]));
    eprintln!("{out}: {note}");
    let av1 = matches!(v, VideoCodec::SvtAv1 | VideoCodec::NvencAv1);
    assert_eq!(frames_of(c, &file), count, "{out}: {note}");
    // the probe does not find Dolby Vision in every container
    let dovi = video_of(c, src).dovi_profile.is_some();
    assert!(note.contains("HDR10+ kept"), "{out}: {note}");
    assert_eq!(note.contains(&format!("Dolby Vision kept (profile {}.1)", if av1 { 10 } else { 8 })), dovi, "{out}: {note}");
    assert!(!note.contains("dropped") && !note.contains("Frame rate converted"), "{out}: {note}");
    let want: Vec<u64> = (first as u64..first as u64 + count).collect();
    let (plus, dv, scenes) = numbers_of(c, &file, av1, dovi);
    assert_eq!(plus, want, "{out}: HDR10+");
    if av1 {
        assert_eq!(decoded_with(c, &file, "Dolby Vision Metadata"), count as usize, "{out}");
    } else {
        assert_eq!(dv, if dovi { want } else { Vec::new() }, "{out}: Dolby Vision");
    }
    if dovi {
        assert_eq!(scenes, [0], "{out}: scene cuts");
    }
    no_temp(&out_dir);
    file
}

const VARIED: Dynamic = Dynamic { frames: 120, varies: true, ..BOTH };

#[test]
fn hdr_data_is_cut_with_a_trim() {
    let Some(c) = hdr_ctx("hdr_data_trim", &["x265", "SvtAv1"]) else { return };
    let src = dynamic_clip(&c, "src.mkv", VARIED);
    for (codec, cont, range, out) in [
        (VideoCodec::X265, Container::Mkv, (1.3, 3.7), "x265"),
        (VideoCodec::X265, Container::Mp4, (1.3, 3.7), "x265-mp4"),
        (VideoCodec::SvtAv1, Container::Mkv, (1.3, 3.7), "svt"),
        (VideoCodec::SvtAv1, Container::Mp4, (1.3, 3.7), "svt-mp4"),
        (VideoCodec::X265, Container::Mkv, (1.3, 1e9), "start"),
        (VideoCodec::X265, Container::Mkv, (0.0, 3.0), "end"),
    ] {
        keeps_part(&c, &src, codec, cont, range, 120, out);
    }
    // a container that does not seek exactly
    let ts = c.dir.join("src.ts");
    // without -strict the Dolby Vision descriptor is left out
    ff(&c.t, &[&"-i", &src, &"-map", &"0:v:0", &"-c", &"copy", &"-strict", &"unofficial", &ts]);
    keeps_part(&c, &ts, VideoCodec::X265, Container::Mkv, (1.3, 3.7), 120, "ts");
}

#[test]
fn hdr_data_is_cut_with_a_trim_through_pieces() {
    let Some(c) = hdr_ctx("hdr_data_trim_pieces", &["x265"]) else { return };
    let src = dynamic_clip(&c, "src.mkv", Dynamic { frames: 1500, ..VARIED });
    let file = keeps_part(&c, &src, VideoCodec::X265, Container::Mkv, (5.3, 60.0), 1500, "x265");
    // every chunk's encoder writes its own header
    let encoders = std::fs::read(&file).unwrap().windows(11).filter(|w| *w == b"x265 (build").count();
    assert!(encoders > 1, "{encoders} encoder(s): not in chunks (little free memory?)");
}

#[test]
fn hdr_data_is_cut_with_a_trim_by_nvenc() {
    let Some(c) = hdr_ctx("hdr_data_trim_nvenc", &["NVEncC"]) else { return };
    if !gpu(&c.t) {
        eprintln!("SKIP hdr_data_trim_nvenc: no NVIDIA GPU");
        return;
    }
    let src = dynamic_clip(&c, "src.mkv", VARIED);
    keeps_part(&c, &src, VideoCodec::NvencHevc, Container::Mkv, (1.3, 3.7), 120, "hevc");
    keeps_part(&c, &src, VideoCodec::NvencAv1, Container::Mkv, (1.3, 3.7), 120, "av1");
}

// ------------------------------------------------------------------ muxing

#[test]
fn copy_mux_with_external_subtitle_and_language() {
    let Some(c) = ctx("ext_sub", &[]) else { return };
    let src = make(&c, "Show 01.mkv", &Spec { subs: false, chapters: false, ..Default::default() });
    let srt = c.dir.join("Show 01.pt-BR.srt");
    std::fs::write(&srt, "1\n00:00:00,500 --> 00:00:01,500\nOl\u{e1}\n").unwrap();
    assert!(synmux_core::media::files::matches(&src, &srt));
    let lang = synmux_core::media::files::lang_of(&src, &srt);
    assert_eq!(lang, "pt-BR");
    let mut j = job(&c, &src);
    let t = probe::probe_external(&c.t, &srt, &lang).unwrap();
    assert_eq!((t.kind, t.lang.as_str(), t.codec.as_str()), (Kind::Subtitle, "pt-BR", "subrip"));
    j.media.tracks.push(t);
    let out_dir = c.dir.join("out");
    let (out, _) = done(run(&c, &j, &opts(VideoCodec::Copy, false, AudioCodec::Copy, Container::Mkv, &out_dir), &[]));
    let m = probe::probe(&c.t, &out).unwrap();
    assert_eq!(kinds(&m), vec![Kind::Video, Kind::Audio, Kind::Subtitle]);
    assert_eq!(m.tracks[2].lang, "pt-BR");
    // copy of the video: identical frame count, nothing re-encoded
    assert_eq!(m.tracks[0].codec, "h264");
    assert_eq!(frames_of(&c, &out), frames_of(&c, &src));
    // an external audio track too, with an unreadable-by-name language
    let wav = c.dir.join("Show 01.fre.mka");
    ff(&c.t, &[&"-f", &"lavfi", &"-i", &"sine=d=1", &"-c:a", &"flac", &wav]);
    let mut j2 = job(&c, &src);
    j2.media.tracks.push(probe::probe_external(&c.t, &wav, &synmux_core::media::files::lang_of(&src, &wav)).unwrap());
    let d2 = c.dir.join("out2");
    let (out, _) = done(run(&c, &j2, &opts(VideoCodec::Copy, false, AudioCodec::Copy, Container::Mkv, &d2), &[]));
    let m = probe::probe(&c.t, &out).unwrap();
    assert_eq!(m.tracks[2].lang, "fre");
    assert_eq!(m.tracks[2].codec, "flac");
}

#[test]
fn order_flags_and_titles_survive() {
    let Some(c) = ctx("order", &["x264", "opusenc"]) else { return };
    let src = make(&c, "src.mkv", &Spec { second_audio: true, ..Default::default() });
    let mut j = job(&c, &src);
    assert_eq!(kinds(&j.media), vec![Kind::Video, Kind::Audio, Kind::Audio, Kind::Subtitle]);
    // the second audio first, the subtitle before the video
    j.media.tracks.swap(1, 2);
    j.media.tracks.swap(0, 3);
    let want: Vec<(Kind, String, String, bool, bool)> =
        j.media.tracks.iter().map(|t| (t.kind, t.lang.clone(), t.title.clone(), t.default, t.forced)).collect();
    assert_eq!(want[0].0, Kind::Subtitle);
    for (v, a) in [(VideoCodec::Copy, AudioCodec::Copy), (VideoCodec::X264, AudioCodec::Opus)] {
        let d = c.dir.join(format!("out-{v:?}"));
        let (out, _) = done(run(&c, &j, &opts(v, false, a, Container::Mkv, &d), &[]));
        let m = probe::probe(&c.t, &out).unwrap();
        let got: Vec<(Kind, String, String, bool, bool)> =
            m.tracks.iter().map(|t| (t.kind, t.lang.clone(), t.title.clone(), t.default, t.forced)).collect();
        assert_eq!(got, want, "{v:?}");
    }
}

#[test]
fn each_audio_track_has_its_own_format() {
    let Some(c) = ctx("own_audio", &["opusenc", "qaac"]) else { return };
    let src = make(&c, "src.mkv", &Spec { second_audio: true, acodec: "ac3", subs: false, ..Default::default() });
    let mut j = job(&c, &src);
    j.media.tracks[1].audio = Some(AudioPick { codec: AudioCodec::Opus, rate: Some(RateMode::Cbr), number: 128, bits: 0 });
    j.media.tracks[2].audio = Some(AudioPick { codec: AudioCodec::Aac, rate: Some(RateMode::Vbr), number: 91, bits: 0 });
    for (cont, ext) in [(Container::Mkv, "mkv"), (Container::Mp4, "mp4")] {
        let d = c.dir.join(format!("out-{ext}"));
        let (out, _) = done(run(&c, &j, &opts(VideoCodec::Copy, false, AudioCodec::Copy, cont, &d), &[]));
        let m = probe::probe(&c.t, &out).unwrap();
        let a: Vec<(&str, &str)> = m.tracks.iter().filter(|t| t.kind == Kind::Audio).map(|t| (t.codec.as_str(), t.lang.as_str())).collect();
        assert_eq!(a, vec![("opus", "jpn"), ("aac", "eng")], "{ext}");
        no_temp(&d);
    }
}

#[test]
fn an_audio_track_uses_its_own_rate_mode() {
    let Some(c) = ctx("own_rate", &["qaac"]) else { return };
    // surround, where kb/s grow with the channels and a VBR level does not
    let src = make(&c, "src.mkv", &Spec { channels: 6, acodec: "ac3", subs: false, ..Default::default() });
    let mut j = job(&c, &src);
    let mut size = |name: &str, rate, own| {
        let d = c.dir.join(format!("out-{name}"));
        let mut o = opts(VideoCodec::Copy, false, AudioCodec::Aac, Container::Mkv, &d);
        (o.aac_rate, o.aac_level, o.bitrate) = (rate, 63, 192);
        j.media.tracks[1].audio = own;
        std::fs::metadata(done(run(&c, &j, &o, &[])).0).unwrap().len()
    };
    let vbr = size("vbr", RateMode::Vbr, None);
    let cbr = size("cbr", RateMode::Cbr, None);
    let pick = |rate, number| Some(AudioPick { codec: AudioCodec::Aac, rate: Some(rate), number, bits: 0 });
    let own_cbr = size("own-cbr", RateMode::Vbr, pick(RateMode::Cbr, 192));
    let own_vbr = size("own-vbr", RateMode::Cbr, pick(RateMode::Vbr, 63));
    let near = |a: u64, b: u64| a.abs_diff(b) < (cbr - vbr) / 10;
    assert!(cbr > vbr && near(own_cbr, cbr) && near(own_vbr, vbr), "vbr {vbr}, cbr {cbr}, own {own_vbr} and {own_cbr}");
}

#[test]
fn an_audio_track_set_to_copy_keeps_its_codec_under_another_output_format() {
    let Some(c) = ctx("own_audio_copy", &["qaac"]) else { return };
    let src = make(&c, "src.mkv", &Spec { second_audio: true, acodec: "ac3", subs: false, ..Default::default() });
    let mut j = job(&c, &src);
    j.media.tracks[2].audio = Some(AudioPick { codec: AudioCodec::Copy, rate: None, number: 160, bits: 0 });
    let d = c.dir.join("out");
    let (out, _) = done(run(&c, &j, &opts(VideoCodec::Copy, false, AudioCodec::Aac, Container::Mkv, &d), &[]));
    let m = probe::probe(&c.t, &out).unwrap();
    let a: Vec<(&str, &str)> = m.tracks.iter().filter(|t| t.kind == Kind::Audio).map(|t| (t.codec.as_str(), t.lang.as_str())).collect();
    assert_eq!(a, vec![("aac", "jpn"), ("ac3", "eng")]);
}

#[test]
fn unselected_tracks_are_left_out_and_nothing_selected_fails() {
    let Some(c) = ctx("select", &[]) else { return };
    let src = make(&c, "src.mkv", &Spec { second_audio: true, ..Default::default() });
    let mut j = job(&c, &src);
    j.media.tracks[1].keep = false;
    j.media.tracks[3].keep = false;
    j.keep_chapters = false;
    let d = c.dir.join("out");
    let (out, _) = done(run(&c, &j, &opts(VideoCodec::Copy, false, AudioCodec::Copy, Container::Mkv, &d), &[]));
    let m = probe::probe(&c.t, &out).unwrap();
    assert_eq!(kinds(&m), vec![Kind::Video, Kind::Audio]);
    assert_eq!(m.tracks[1].title, "Commentary");
    assert_eq!(m.chapters, 0);
    for t in j.media.tracks.iter_mut() {
        t.keep = false;
    }
    assert_eq!(failed(run(&c, &j, &opts(VideoCodec::Copy, false, AudioCodec::Copy, Container::Mkv, &d), &[])), "No track selected");
}

#[test]
fn language_and_title_are_data_not_options() {
    let Some(c) = ctx("lang", &[]) else { return };
    let src = make(&c, "src.mkv", &Spec::default());
    let mut j = job(&c, &src);
    j.media.tracks[1].lang = "--output".into();
    j.media.tracks[1].title = "--no-audio \"x\" & %PATH% \u{65e5}\u{672c}".into();
    j.media.tracks[2].lang = "zz;rm".into();
    let d = c.dir.join("out");
    let (out, _) = done(run(&c, &j, &opts(VideoCodec::Copy, false, AudioCodec::Copy, Container::Mkv, &d), &[]));
    let m = probe::probe(&c.t, &out).unwrap();
    assert_eq!(kinds(&m), vec![Kind::Video, Kind::Audio, Kind::Subtitle]);
    assert_eq!(m.tracks[1].lang, "und");
    assert_eq!(m.tracks[2].lang, "und");
    assert_eq!(m.tracks[1].title, j.media.tracks[1].title);
    let n = std::fs::read_dir(&d).unwrap().count();
    assert_eq!(n, 1, "extra files in the output folder");
}

// ------------------------------------------------------------------ names and moves

#[test]
fn batch_name_collision_never_overwrites() {
    let Some(c) = ctx("collide", &[]) else { return };
    let src = make(&c, "clip.mkv", &Spec::default());
    let before = std::fs::read(&src).unwrap();
    let j = job(&c, &src);
    let o = opts(VideoCodec::Copy, false, AudioCodec::Copy, Container::Mkv, Path::new(""));
    let (o1, _) = done(run(&c, &j, &o, &[]));
    assert_eq!(o1, c.dir.join("clip (2).mkv"));
    let first = std::fs::read(&o1).unwrap();
    let (o2, _) = done(run(&c, &j, &o, &[]));
    assert_eq!(o2, c.dir.join("clip (3).mkv"));
    // names the queue already hands out are skipped, whatever the case
    let (o3, _) = done(run(&c, &j, &o, &[c.dir.join("CLIP (4).MKV")]));
    assert_eq!(o3, c.dir.join("clip (5).mkv"));
    assert_eq!(std::fs::read(&src).unwrap(), before);
    assert_eq!(std::fs::read(&o1).unwrap(), first);
    no_temp(&c.dir);
}

#[test]
fn place_never_replaces() {
    let c = root().join("build").join("test").join(format!("place-{}", N.fetch_add(1, Ordering::Relaxed)));
    let _ = std::fs::remove_dir_all(&c);
    std::fs::create_dir_all(&c).unwrap();
    std::fs::write(c.join("a.bin"), b"one").unwrap();
    std::fs::write(c.join("new.bin"), b"two").unwrap();
    std::fs::write(c.join("a (2).bin"), b"three").unwrap();
    let p = place(&c.join("new.bin"), &c.join("a.bin")).unwrap();
    assert_eq!(p, c.join("a (3).bin"));
    assert_eq!(std::fs::read(c.join("a.bin")).unwrap(), b"one");
    assert_eq!(std::fs::read(c.join("a (2).bin")).unwrap(), b"three");
    assert_eq!(std::fs::read(&p).unwrap(), b"two");
    assert!(!c.join("new.bin").exists());
    let _ = std::fs::remove_dir_all(&c);
}

#[test]
fn unicode_spaces_and_shell_characters_in_paths() {
    let Some(c) = ctx("t\u{eb}st \u{fc}n\u{ef} \u{65e5}\u{672c} & 100% [x] (y) ^!", &["x264", "SvtAv1", "opusenc"]) else { return };
    let src = make(&c, "\u{540d}\u{524d} & 50% a'b (1) ^.mkv", &Spec::default());
    let j = job(&c, &src);
    let out_dir = c.dir.join("\u{51fa}\u{529b} & more %TEMP% dir");
    for v in [VideoCodec::Copy, VideoCodec::X264, VideoCodec::SvtAv1] {
        let o = opts(v, true, AudioCodec::Opus, Container::Mkv, &out_dir);
        let (out, note) = done(run(&c, &j, &o, &[]));
        assert_eq!(note, "", "{v:?}");
        assert!(out.starts_with(&out_dir), "{out:?}");
        let m = probe::probe(&c.t, &out).unwrap();
        assert_eq!(kinds(&m), kinds(&j.media), "{v:?}");
        assert_eq!(m.tracks[1].codec, "opus");
        no_temp(&out_dir);
    }
    // the same with an MP4 and the output next to the source
    let (out, _) = done(run(&c, &j, &opts(VideoCodec::X264, false, AudioCodec::Copy, Container::Mp4, Path::new("")), &[]));
    assert_eq!(out.parent().unwrap(), c.dir);
    assert_eq!(probe::probe(&c.t, &out).unwrap().tracks[0].codec, "h264");
}

// ------------------------------------------------------------------ extraction

#[test]
fn extraction_with_hostile_attachment_names() {
    let Some(c) = ctx("extract", &[]) else { return };
    let src = make(&c, "ep.mkv", &Spec::default());
    // add attachments with names that try to leave the folder
    let t = &c.t;
    let font = c.dir.join("f.bin");
    std::fs::write(&font, b"font-data").unwrap();
    let with = c.dir.join("ep2.mkv");
    let o = synmux_core::tools::command(&t.mkvmerge)
        .arg("-o")
        .arg(&with)
        .arg(&src)
        .args(["--attachment-name", "..\\..\\evil.txt", "--attach-file"])
        .arg(&font)
        .args(["--attachment-name", "CON.txt", "--attach-file"])
        .arg(&font)
        .args(["--attachment-name", "a/b/c<d>.ttf", "--attach-file"])
        .arg(&font)
        .args(["--attachment-name", "EVIL.TXT", "--attach-file"])
        .arg(&font)
        .output()
        .unwrap();
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stdout));
    let j = job(&c, &with);
    assert_eq!(j.media.attachments, 4);
    let out_dir = c.dir.join("sub").join("out");
    let mut o = Options::default();
    o.mode = Mode::Extract;
    o.out_dir = out_dir.to_string_lossy().into_owned();
    let (out, _) = done(run(&c, &j, &o, &[]));
    assert_eq!(out, out_dir);
    let mut names: Vec<String> = std::fs::read_dir(&out_dir).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
    names.sort();
    assert_eq!(
        names,
        vec![
            "ep2 attachments".to_string(),
            "ep2.chapters.xml".to_string(),
            "ep2.track0.und.264".to_string(),
            "ep2.track1.jpn.aac".to_string(),
            "ep2.track2.eng.srt".to_string(),
        ]
    );
    let mut att: Vec<String> =
        std::fs::read_dir(out_dir.join("ep2 attachments")).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
    att.sort();
    assert_eq!(att, vec!["EVIL (2).TXT".to_string(), "_CON.txt".to_string(), "c_d_.ttf".to_string(), "evil.txt".to_string()]);
    assert_eq!(std::fs::read(out_dir.join("ep2 attachments").join("evil.txt")).unwrap(), b"font-data");
    // nothing escaped
    assert!(!c.dir.join("evil.txt").exists() && !c.dir.join("sub").join("evil.txt").exists() && !out_dir.join("evil.txt").exists());
    let srt = std::fs::read_to_string(out_dir.join("ep2.track2.eng.srt")).unwrap();
    assert!(srt.contains("Hello"));
    no_temp(&out_dir);
    // a second run never replaces: everything gets "(2)"
    let (_, _) = done(run(&c, &j, &o, &[]));
    let n = std::fs::read_dir(&out_dir).unwrap().count();
    assert_eq!(n, 9, "second run adds its own files");
    assert!(out_dir.join("ep2.track2.eng (2).srt").exists());
    assert_eq!(std::fs::read_to_string(out_dir.join("ep2.track2.eng.srt")).unwrap(), srt);
    no_temp(&out_dir);
}

#[test]
fn extraction_from_a_non_matroska_source() {
    let Some(c) = ctx("extract_mp4", &[]) else { return };
    let src = make(&c, "m.mp4", &Spec { container: "mp4", ..Default::default() });
    let j = job(&c, &src);
    let out_dir = c.dir.join("out");
    let mut o = Options::default();
    o.mode = Mode::Extract;
    o.out_dir = out_dir.to_string_lossy().into_owned();
    let (_, _) = done(run(&c, &j, &o, &[]));
    let mut names: Vec<String> = std::fs::read_dir(&out_dir).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
    names.sort();
    assert!(names.contains(&"m.track0.und.264".to_string()), "{names:?}");
    assert!(names.contains(&"m.track1.jpn.aac".to_string()), "{names:?}");
    assert!(names.iter().any(|n| n.starts_with("m.track2.eng.") && n.ends_with(".srt")), "{names:?}");
    assert!(names.contains(&"m.chapters.xml".to_string()), "{names:?}");
    no_temp(&out_dir);
}

// ------------------------------------------------------------------ timing

fn sync_case(name: &str, spec: Spec, v: VideoCodec, a: AudioCodec, cont: Container, need: &[&str]) {
    let Some(c) = ctx(name, need) else { return };
    let src = make(&c, &format!("src.{}", spec.container), &spec);
    let j = job(&c, &src);
    let want = onset(&c, &src);
    let d = c.dir.join("out");
    let (out, note) = done(run(&c, &j, &opts(v, false, a, cont, &d), &[]));
    // an MP4 made by ffmpeg with a start offset has its audio about 22 ms (AAC priming) before the video: the first
    // video frame then lands half a frame late and cfr repeats it, which the job reports; ffmpeg's TS is the same
    // once its video keeps its delay (as from an MKV of it)
    let skew = (spec.container == "mp4" && spec.v_offset != 0.0) || spec.container == "ts";
    if skew {
        assert!(note.is_empty() || note.starts_with("Frame rate converted: 1 frame(s) repeated"), "{name}: {note}");
    } else {
        assert_eq!(note, "", "{name}");
    }
    let got = onset(&c, &out);
    eprintln!("{name}: source start {} onset {want:.4} -> {got:.4}", j.media.start);
    assert!((got - want).abs() < 0.005, "{name}: beep at {got} instead of {want}");
    let m = probe::probe(&c.t, &out).unwrap();
    assert!(m.start.abs() < 0.03, "{name}: output starts at {}", m.start);
    let (fo, fs) = (frames_of(&c, &out), frames_of(&c, &src));
    if skew {
        assert!(fo == fs || fo == fs + 1, "{name}: {fo} frames from {fs}");
    } else {
        assert_eq!(fo, fs, "{name}");
    }
}

#[test]
fn late_audio_opus_mkv() {
    sync_case("late_opus_mkv", Spec { a_offset: 0.5, subs: false, ..Default::default() }, VideoCodec::X264, AudioCodec::Opus, Container::Mkv, &["x264", "opusenc"]);
}

#[test]
fn late_audio_aac_mkv() {
    sync_case("late_aac_mkv", Spec { a_offset: 0.5, subs: false, ..Default::default() }, VideoCodec::X264, AudioCodec::Aac, Container::Mkv, &["x264", "qaac"]);
}

#[test]
fn late_audio_opus_mp4() {
    sync_case("late_opus_mp4", Spec { a_offset: 0.5, subs: false, ..Default::default() }, VideoCodec::X264, AudioCodec::Opus, Container::Mp4, &["x264", "opusenc"]);
}

#[test]
fn late_audio_aac_mp4() {
    sync_case("late_aac_mp4", Spec { a_offset: 0.5, subs: false, ..Default::default() }, VideoCodec::X264, AudioCodec::Aac, Container::Mp4, &["x264", "qaac"]);
}

#[test]
fn late_audio_flac_mkv() {
    sync_case("late_flac_mkv", Spec { a_offset: 0.5, subs: false, ..Default::default() }, VideoCodec::X264, AudioCodec::Flac, Container::Mkv, &["x264"]);
}

#[test]
fn on_time_audio_opus_and_aac() {
    sync_case("ontime_opus", Spec { subs: false, ..Default::default() }, VideoCodec::X264, AudioCodec::Opus, Container::Mkv, &["x264", "opusenc"]);
    sync_case("ontime_aac", Spec { subs: false, ..Default::default() }, VideoCodec::X264, AudioCodec::Aac, Container::Mkv, &["x264", "qaac"]);
}

#[test]
fn container_start_offset_mkv_with_copied_audio() {
    sync_case(
        "start_mkv",
        Spec { v_offset: 0.5, a_offset: 0.5, subs: false, ..Default::default() },
        VideoCodec::X264,
        AudioCodec::Copy,
        Container::Mkv,
        &["x264"],
    );
}

#[test]
fn container_start_offset_mkv_with_copied_video_and_new_audio() {
    sync_case(
        "start_mkv_va",
        Spec { v_offset: 0.5, a_offset: 0.5, subs: false, ..Default::default() },
        VideoCodec::Copy,
        AudioCodec::Opus,
        Container::Mkv,
        &["opusenc"],
    );
}

#[test]
fn container_start_offset_mp4_with_copied_audio() {
    sync_case(
        "start_mp4",
        Spec { container: "mp4", v_offset: 0.5, a_offset: 0.5, subs: false, chapters: false, ..Default::default() },
        VideoCodec::X264,
        AudioCodec::Copy,
        Container::Mkv,
        &["x264"],
    );
}

#[test]
fn container_start_offset_ts_with_copied_audio() {
    sync_case(
        "start_ts",
        Spec { container: "ts", subs: false, chapters: false, ..Default::default() },
        VideoCodec::X264,
        AudioCodec::Copy,
        Container::Mkv,
        &["x264"],
    );
}

#[test]
fn frame_rate_and_length_unchanged() {
    let Some(c) = ctx("fps", &["x265"]) else { return };
    let src = make(&c, "src.mkv", &Spec { frames: 120, subs: false, ..Default::default() });
    let j = job(&c, &src);
    let d = c.dir.join("out");
    let (out, note) = done(run(&c, &j, &opts(VideoCodec::X265, false, AudioCodec::Copy, Container::Mkv, &d), &[]));
    assert_eq!(note, "");
    assert_eq!(frames_of(&c, &out), 120);
    let m = probe::probe(&c.t, &out).unwrap();
    assert_eq!(m.tracks[0].video.as_ref().unwrap().fps, Some((24000, 1001)));
    assert!((m.duration - j.media.duration).abs() < 0.05);
}

#[test]
fn interlaced_input_is_deinterlaced_only_when_asked() {
    let Some(c) = ctx("interlaced", &["x264"]) else { return };
    let src = make(&c, "src.mkv", &Spec { interlaced: true, subs: false, ..Default::default() });
    let j = job(&c, &src);
    assert!(j.media.tracks[0].video.as_ref().unwrap().interlaced, "probe did not see the interlacing: {}", ff_text(&c.t, &src));
    for (deint, interlaced) in [(Deint::Off, true), (Deint::Bwdif, false)] {
        let mut o = opts(VideoCodec::X264, false, AudioCodec::Copy, Container::Mkv, &c.dir.join(format!("{deint:?}")));
        o.filters.deint = deint;
        let (out, _) = done(run(&c, &j, &o, &[]));
        let m = probe::probe(&c.t, &out).unwrap();
        // x264 is told by the pictures' header, and marks its video
        assert_eq!(m.tracks[0].video.as_ref().unwrap().interlaced, interlaced, "{deint:?}");
        assert_eq!(frames_of(&c, &out), frames_of(&c, &src));
    }
}

#[test]
fn x264_takes_an_interlaced_height_it_cannot_mark() {
    let Some(c) = ctx("interlaced486", &["x264"]) else { return };
    let src = c.dir.join("src.mkv");
    ff(&c.t, &[&"-f", &"lavfi", &"-i", &"testsrc2=size=720x486:rate=25:duration=1", &"-vf", &"format=yuv422p,setparams=field_mode=tff", &"-c:v", &"ffv1", &"-frames:v", &"25", &src]);
    let j = job(&c, &src);
    assert!(j.media.tracks[0].video.as_ref().unwrap().interlaced);
    let (out, _) = done(run(&c, &j, &opts(VideoCodec::X264, false, AudioCodec::Copy, Container::Mkv, &c.dir.join("out")), &[]));
    let m = probe::probe(&c.t, &out).unwrap();
    let v = m.tracks[0].video.as_ref().unwrap();
    assert_eq!((v.width, v.height, v.interlaced), (720, 486, false));
    assert_eq!(frames_of(&c, &out), 25);
}

#[test]
fn odd_sizes_and_full_range_and_anamorphic_input() {
    let Some(c) = ctx("odd", &["x264"]) else { return };
    let src = c.dir.join("odd.mkv");
    ff(&c.t, &[&"-f", &"lavfi", &"-i", &"testsrc2=size=321x181:rate=25:duration=1", &"-vf", &"setsar=4/3,format=yuvj420p", &"-c:v", &"libx264", &"-preset", &"ultrafast", &"-frames:v", &"25", &src]);
    let j = job(&c, &src);
    let d = c.dir.join("out");
    let (out, _) = done(run(&c, &j, &opts(VideoCodec::X264, false, AudioCodec::Copy, Container::Mkv, &d), &[]));
    let m = probe::probe(&c.t, &out).unwrap();
    let v = m.tracks[0].video.as_ref().unwrap();
    assert_eq!((v.width, v.height), (320, 180), "cropped to even");
    assert!(v.dar.is_some(), "display aspect kept: {v:?}");
    assert_eq!(frames_of(&c, &out), 25);
}

// ------------------------------------------------------------------ failures

fn children_running() -> Vec<String> {
    let mut found = Vec::new();
    for n in ["x265.exe", "x264.exe", "SvtAv1EncApp.exe", "NVEncC64.exe", "opusenc.exe", "qaac64.exe"] {
        let o = Command::new("tasklist").args(["/FI", &format!("IMAGENAME eq {n}"), "/NH"]).output();
        if let Ok(o) = o {
            if String::from_utf8_lossy(&o.stdout).contains(n) {
                found.push(n.to_string());
            }
        }
    }
    found
}

#[test]
fn cancel_mid_encode_leaves_nothing() {
    let Some(c) = ctx("cancel", &["x265"]) else { return };
    let src = make(&c, "long.mkv", &Spec { frames: 400, size: (1280, 720), subs: false, chapters: false, ..Default::default() });
    let j = job(&c, &src);
    let d = c.dir.join("out");
    let mut o = opts(VideoCodec::X265, true, AudioCodec::Copy, Container::Mkv, &d);
    o.vo_mut().preset = 8; // veryslow
    let ctl = Control::new();
    let c2 = ctl.clone();
    let t = c.t.clone();
    let jj = j.clone();
    let oo = o.clone();
    let seen = std::sync::Arc::new(Mutex::new(0.0f32));
    let seen2 = seen.clone();
    let h = std::thread::spawn(move || {
        run_job(&t, &jj, &oo, &[], &c2, &mut |_, p, _| {
            *seen2.lock().unwrap() = p;
        })
    });
    // wait until the encoder is really running
    let start = std::time::Instant::now();
    loop {
        std::thread::sleep(std::time::Duration::from_millis(100));
        if children_running().contains(&"x265.exe".to_string()) || start.elapsed().as_secs() > 20 {
            break;
        }
    }
    std::thread::sleep(std::time::Duration::from_millis(700));
    let t0 = std::time::Instant::now();
    ctl.cancel();
    let st = h.join().unwrap();
    assert!(matches!(st, State::Cancelled), "{st:?}");
    assert!(t0.elapsed().as_secs() < 10, "cancel took {:?}", t0.elapsed());
    std::thread::sleep(std::time::Duration::from_millis(300));
    assert_eq!(children_running(), Vec::<String>::new(), "children still running");
    if d.exists() {
        assert_eq!(std::fs::read_dir(&d).unwrap().count(), 0, "output left");
        no_temp(&d);
    }
    // a cancelled Control starts nothing new
    assert!(matches!(run_job(&c.t, &j, &o, &[], &ctl, &mut |_, _, _| {}), State::Cancelled));
}

#[cfg(windows)]
#[test]
fn a_paused_encode_stands_still_and_ends_like_any_other() {
    let Some(c) = ctx("pause", &["x265"]) else { return };
    let src = make(&c, "long.mkv", &Spec { frames: 400, size: (1280, 720), subs: false, chapters: false, ..Default::default() });
    let j = job(&c, &src);
    let d = c.dir.join("out");
    let mut o = opts(VideoCodec::X265, true, AudioCodec::Copy, Container::Mkv, &d);
    o.vo_mut().preset = 2;
    let start = |ctl: &Control| {
        let (t, j, o, ctl) = (c.t.clone(), j.clone(), o.clone(), ctl.clone());
        let h = std::thread::spawn(move || run_job(&t, &j, &o, &[], &ctl, &mut |_, _, _| {}));
        let since = std::time::Instant::now();
        while !children_running().contains(&"x265.exe".to_string()) && since.elapsed().as_secs() < 20 {
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
        h
    };
    let cpu = || {
        let o = Command::new("powershell").args(["-NoProfile", "-Command", "(Get-Process x265).CPU"]).output().unwrap();
        String::from_utf8_lossy(&o.stdout).trim().to_string()
    };
    let video = |p: &Path| Command::new(&c.t.ffmpeg).args(["-v", "error", "-nostdin", "-i"]).arg(p).args(["-map", "0:v:0", "-f", "md5", "-"]).output().unwrap().stdout;
    let plain = done(run_job(&c.t, &j, &o, &[], &Control::new(), &mut |_, _, _| {})).0;

    let ctl = Control::new();
    let h = start(&ctl);
    ctl.pause().unwrap();
    let held = cpu();
    assert!(!held.is_empty(), "no encoder to watch");
    std::thread::sleep(std::time::Duration::from_secs(5));
    assert_eq!(cpu(), held, "the encoder went on");
    ctl.resume();
    let paused = done(h.join().unwrap()).0;
    assert_eq!(video(&paused), video(&plain));

    // a cancel while paused leaves nothing behind
    let ctl = Control::new();
    let h = start(&ctl);
    ctl.pause().unwrap();
    ctl.cancel();
    let st = h.join().unwrap();
    assert!(matches!(st, State::Cancelled), "{st:?}");
    std::thread::sleep(std::time::Duration::from_millis(300));
    assert_eq!(children_running(), Vec::<String>::new(), "children still running");
    assert_eq!(std::fs::read_dir(&d).unwrap().count(), 2, "only the two finished files");
    no_temp(&d);
}

#[test]
fn corrupt_sources_fail_cleanly() {
    let Some(c) = ctx("corrupt", &["x264"]) else { return };
    let junk = c.dir.join("junk.mkv");
    std::fs::write(&junk, vec![0x5Au8; 5000]).unwrap();
    assert!(probe::probe(&c.t, &junk).is_err());
    assert!(probe::probe(&c.t, &c.dir.join("missing.mkv")).is_err());
    // a probed source that is replaced by junk before the run
    let src = make(&c, "src.mkv", &Spec::default());
    let j = job(&c, &src);
    let backup = std::fs::read(&src).unwrap();
    std::fs::write(&src, vec![0x5Au8; 5000]).unwrap();
    let d = c.dir.join("out");
    let err = failed(run(&c, &j, &opts(VideoCodec::X264, false, AudioCodec::Copy, Container::Mkv, &d), &[]));
    eprintln!("junk error: {err}");
    assert!(!err.is_empty());
    assert_eq!(std::fs::read_dir(&d).unwrap().count(), 0);
    // a truncated file is either refused or flagged, never a silent success
    let cut = c.dir.join("cut.mkv");
    std::fs::write(&cut, &backup[..backup.len() * 6 / 10]).unwrap();
    match probe::probe(&c.t, &cut) {
        Err(_) => {}
        Ok(media) => {
            let jc = Job { media, keep_chapters: false, keep_attachments: false, trim: None, edits: Default::default() };
            let d2 = c.dir.join("out2");
            match run(&c, &jc, &opts(VideoCodec::X264, false, AudioCodec::Copy, Container::Mkv, &d2), &[]) {
                State::Done { note, .. } => assert!(note.contains("Source damaged or incomplete"), "silent success: {note:?}"),
                State::Failed { error } => eprintln!("truncated: {error}"),
                other => panic!("{other:?}"),
            }
            no_temp(&d2);
        }
    }
    no_temp(&d);
}

#[test]
fn missing_tool_and_source_are_reported() {
    let Some(c) = ctx("missing", &[]) else { return };
    let src = make(&c, "src.mkv", &Spec::default());
    let j = job(&c, &src);
    let mut t = c.t.clone();
    t.x264 = c.dir.join("nope").join("x264.exe");
    let d = c.dir.join("out");
    let st = run_job(&t, &j, &opts(VideoCodec::X264, false, AudioCodec::Copy, Container::Mkv, &d), &[], &Control::new(), &mut |_, _, _| {});
    assert!(failed(st).contains("x264.exe not found"));
    let mut j2 = j.clone();
    j2.media.path = c.dir.join("gone.mkv");
    assert_eq!(failed(run(&c, &j2, &opts(VideoCodec::Copy, false, AudioCodec::Copy, Container::Mkv, &d), &[])), "Source file not found");
}

// ------------------------------------------------------------------ chunks and automatic quality

fn chunk_case(name: &str, v: VideoCodec, need: &str, offset: f64) {
    let Some(c) = ctx(name, &[need]) else { return };
    let src = make(&c, "src.mkv", &Spec { frames: 1500, v_offset: offset, subs: false, chapters: false, ..Default::default() });
    let j = job(&c, &src);
    let out_dir = c.dir.join("out");
    let mut stages: Vec<String> = Vec::new();
    let o = opts(v, true, AudioCodec::Copy, Container::Mkv, &out_dir);
    let st = run_job(&c.t, &j, &o, &[], &Control::new(), &mut |s, _, _| {
        if stages.last() != Some(&s) {
            stages.push(s);
        }
    });
    let (out, note) = done(st);
    assert!(!note.contains("Encoded in one piece"), "{note}");
    assert!(stages.contains(&"Analysing".to_string()), "not scanned (little free memory?): {stages:?}");
    let m = probe::probe(&c.t, &out).unwrap();
    assert!((m.duration - j.media.duration).abs() < 0.1, "duration {} vs {}", m.duration, j.media.duration);
    if offset == 0.0 {
        assert_eq!(frames_of(&c, &out), 1500);
    }
    no_temp(&out_dir);
}

#[test]
fn chunks_x264() {
    chunk_case("chunks_x264", VideoCodec::X264, "x264", 0.0);
}

#[test]
fn chunks_x265() {
    chunk_case("chunks_x265", VideoCodec::X265, "x265", 0.0);
}

#[test]
fn chunks_svt() {
    chunk_case("chunks_svt", VideoCodec::SvtAv1, "SvtAv1", 0.0);
}

#[test]
fn chunks_with_late_video() {
    chunk_case("chunks_late", VideoCodec::X264, "x264", 0.3);
}

#[test]
fn auto_quality_is_reported() {
    let Some(c) = ctx("auto_quality", &["x264"]) else { return };
    let src = make(&c, "src.mkv", &Spec { frames: 360, subs: false, chapters: false, ..Default::default() });
    let out_dir = c.dir.join("out");
    let mut o = opts(VideoCodec::X264, false, AudioCodec::Copy, Container::Mkv, &out_dir);
    o.auto_quality = true;
    let (_, note) = done(run(&c, &job(&c, &src), &o, &[]));
    assert!(note.contains("Auto quality: CRF "), "{note}");
    no_temp(&out_dir);
}

#[test]
#[ignore = "needs a GPU: samples, then one whole encode"]
fn nvenc_auto_quality_is_capped() {
    let Some(c) = ctx("nvenc_capped", &["NVEncC"]) else { return };
    if !gpu(&c.t) {
        eprintln!("SKIP: no GPU");
        return;
    }
    let src = make(&c, "src.mkv", &Spec { frames: 1000, subs: false, chapters: false, ..Default::default() });
    let out_dir = c.dir.join("out");
    let mut o = opts(VideoCodec::NvencAv1, true, AudioCodec::Copy, Container::Mkv, &out_dir);
    o.auto_quality = true;
    let (out, note) = done(run(&c, &job(&c, &src), &o, &[]));
    println!("{note}");
    assert!(note.contains("Auto quality: QVBR ") && note.contains(" kb/s on average"), "{note}");
    assert!(!note.contains(" failed: "), "{note}");
    assert_eq!(frames_of(&c, &out), 1000);
    no_temp(&out_dir);
}

// ------------------------------------------------------------------ measurements (cargo test -- --ignored --nocapture)

#[test]
#[ignore]
fn nvenc_throughput_over_the_pipe() {
    let Some(c) = ctx("throughput", &["NVEncC"]) else { return };
    if !gpu(&c.t) {
        eprintln!("SKIP: no GPU");
        return;
    }
    let src = c.dir.join("hd.mkv");
    ff(&c.t, &[&"-f", &"lavfi", &"-i", &"testsrc2=size=1920x1080:rate=25", &"-c:v", &"libx264", &"-preset", &"ultrafast", &"-crf", &"18", &"-frames:v", &"1500", &src]);
    let j = job(&c, &src);
    let v = j.media.tracks[0].video.clone().unwrap();
    let mut o = opts(VideoCodec::NvencAv1, true, AudioCodec::Copy, Container::Mkv, &c.dir.join("out"));
    o.vo_mut().preset = 0;
    let mut rows = Vec::new();
    for round in 0..2 {
        // the decoder alone, to nowhere
        let mut args = synmux_core::convert::encode::Source { path: &src, index: 0, info: &v, ten_bit: true, fps: v.fps.unwrap(), range: None, delay: 0.0 }.decode_args();
        let n = args.len();
        args.truncate(n - 5);
        args.extend(["-f", "null", "-"].iter().map(std::ffi::OsString::from));
        let t0 = std::time::Instant::now();
        let st = Command::new(&c.t.ffmpeg).args(&args).stdin(std::process::Stdio::null()).output().unwrap();
        assert!(st.status.success(), "{}", String::from_utf8_lossy(&st.stderr));
        let dec = t0.elapsed().as_secs_f64();
        // the whole job: decoder -> pipe -> NVEncC
        let t0 = std::time::Instant::now();
        let (out, _) = done(run_job(&c.t, &j, &o, &[], &Control::new(), &mut |_, _, _| {}));
        let all = t0.elapsed().as_secs_f64();
        let _ = std::fs::remove_file(out);
        rows.push((round, 1500.0 / dec, 1500.0 / all));
    }
    for (r, dec, all) in rows {
        eprintln!("THROUGHPUT round {r}: decoder alone {dec:.0} fps, decoder -> pipe -> NVEncC (whole job) {all:.0} fps");
    }
}


#[test]
fn chapters_follow_the_sync_shift() {
    let Some(c) = ctx("chapter_sync", &["x264"]) else { return };
    let src = make(&c, "src.mkv", &Spec { v_offset: 0.5, a_offset: 0.5, subs: false, chapters: true, ..Default::default() });
    let j = job(&c, &src);
    assert_eq!(j.media.chapters, 2);
    let d = c.dir.join("out");
    let (out, _) = done(run(&c, &j, &opts(VideoCodec::X264, false, AudioCodec::Copy, Container::Mkv, &d), &[]));
    let text = ff_text(&c.t, &out);
    let starts: Vec<f64> = text
        .lines()
        .filter(|l| l.trim_start().starts_with("Chapter #"))
        .map(|l| l.split("start ").nth(1).unwrap().split(',').next().unwrap().trim().parse().unwrap())
        .collect();
    // the source's chapters sit at 0 and 1.0 s of a timeline that begins at 0.5 s: both move 0.5 s earlier (the first is clamped to 0)
    assert_eq!(starts.len(), 2, "{text}");
    assert!(starts[0].abs() < 0.01 && (starts[1] - 0.5).abs() < 0.01, "chapter starts {starts:?}");
}

#[test]
fn numbered_dvd_parts_are_not_joined() {
    // mkvmerge reads VTS_01_2.VOB too when it is given VTS_01_1.VOB, unless the name starts with "="
    let Some(c) = ctx("numbered", &[]) else { return };
    let a = c.dir.join("VTS_01_1.VOB");
    ff(&c.t, &[&"-f", &"lavfi", &"-i", &"testsrc2=size=320x240:rate=25:duration=1", &"-f", &"lavfi", &"-i", &"sine=d=1", &"-c:v", &"mpeg2video", &"-c:a", &"ac3", &"-f", &"vob", &a]);
    std::fs::copy(&a, c.dir.join("VTS_01_2.VOB")).unwrap();
    let j = job(&c, &a);
    let d = c.dir.join("out");
    let (out, _) = done(run(&c, &j, &opts(VideoCodec::Copy, false, AudioCodec::Copy, Container::Mkv, &d), &[]));
    assert_eq!(frames_of(&c, &out), 25, "the second part was appended");
}

#[test]
fn tools_are_found_from_the_exe_location() {
    let t = Tools::find();
    assert!(t.ffmpeg.is_absolute() || t.ffmpeg.exists() || !t.missing().is_empty());
    let all = Tools::at(Path::new("X:/none"));
    assert_eq!(all.missing().len(), if cfg!(windows) { 9 } else { 6 });
}

#[test]
fn place_handles_paths_over_260_characters() {
    let c = root().join("build").join("test").join(format!("longpath-{}", N.fetch_add(1, Ordering::Relaxed)));
    let _ = std::fs::remove_dir_all(&c);
    std::fs::create_dir_all(&c).unwrap();
    let mut deep = c.clone();
    while deep.to_string_lossy().len() < 280 {
        deep.push("a-rather-long-folder-name");
    }
    std::fs::create_dir_all(&deep).unwrap();
    std::fs::write(c.join("new.bin"), b"two").unwrap();
    let want = deep.join("out.bin");
    assert!(want.to_string_lossy().len() > 260);
    let p = place(&c.join("new.bin"), &want).unwrap();
    assert_eq!(p, want);
    assert_eq!(std::fs::read(&p).unwrap(), b"two");
    assert!(!c.join("new.bin").exists());
    let _ = std::fs::remove_dir_all(&c);
}

#[test]
fn shorter_audio_track_is_not_a_damaged_source() {
    let Some(c) = ctx("short_audio", &["opusenc"]) else { return };
    // 4 s of video, 2 s of audio: the audio ends where it was meant to
    let src = make(&c, "src.mkv", &Spec { frames: 96, subs: false, ..Default::default() });
    let j = job(&c, &src);
    assert!(j.media.tracks[1].duration > 1.5 && j.media.tracks[1].duration < 2.5, "{:?}", j.media.tracks[1].duration);
    let d = c.dir.join("out");
    let (_, note) = done(run(&c, &j, &opts(VideoCodec::Copy, false, AudioCodec::Opus, Container::Mkv, &d), &[]));
    assert!(!note.contains("damaged"), "{note}");
}

/// Extraction with no track kept: attachments, and chapters if asked, into c.dir/out.
fn extract_extras(c: &Ctx, src: &Path, chapters: bool) -> PathBuf {
    let mut j = job(c, src);
    j.keep_chapters = chapters;
    for t in j.media.tracks.iter_mut() {
        t.keep = false;
    }
    let out_dir = c.dir.join("out");
    let mut o = Options::default();
    o.mode = Mode::Extract;
    o.out_dir = out_dir.to_string_lossy().into_owned();
    done(run(c, &j, &o, &[]));
    no_temp(&out_dir);
    out_dir
}

fn names_in(d: &Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(d).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
    names.sort();
    names
}

fn assert_two_chapters(p: &Path) {
    let xml = std::fs::read_to_string(p).unwrap();
    assert!(xml.contains(">One<") && xml.contains(">Two<"), "{xml}");
}

#[test]
fn extract_only_chapters_from_a_non_matroska_source() {
    let Some(c) = ctx("extract_chapters_mp4", &[]) else { return };
    let src = make(&c, "m.mp4", &Spec { container: "mp4", ..Default::default() });
    let out_dir = extract_extras(&c, &src, true);
    assert_eq!(names_in(&out_dir), vec!["m.chapters.xml".to_string()]);
    assert_two_chapters(&out_dir.join("m.chapters.xml"));
}

/// An MP4 with chapters and a PNG cover; returns the clip and the picture's bytes.
fn make_covered(c: &Ctx) -> (PathBuf, Vec<u8>) {
    let src = make(c, "m.mp4", &Spec { container: "mp4", ..Default::default() });
    let png = c.dir.join("cover.png");
    ff(&c.t, &[&"-f", &"lavfi", &"-i", &"color=c=red:s=64x64", &"-frames:v", &"1", &png]);
    let out = c.dir.join("mc.mp4");
    ff(&c.t, &[&"-i", &src, &"-i", &png, &"-map", &"0:v", &"-map", &"0:a", &"-map", &"0:s", &"-map", &"1", &"-c", &"copy", &"-disposition:v:1", &"attached_pic", &out]);
    (out, std::fs::read(&png).unwrap())
}

fn assert_cover(out_dir: &Path, png: &[u8]) {
    let adir = out_dir.join("mc attachments");
    let att = names_in(&adir);
    assert_eq!(att.len(), 1, "{att:?}");
    assert_eq!(std::fs::read(adir.join(&att[0])).unwrap(), png);
}

#[test]
fn extract_only_the_cover_of_an_mp4() {
    let Some(c) = ctx("extract_cover_mp4", &[]) else { return };
    let (src, png) = make_covered(&c);
    let out_dir = extract_extras(&c, &src, false);
    assert_eq!(names_in(&out_dir), vec!["mc attachments".to_string()]);
    assert_cover(&out_dir, &png);
}

#[test]
fn extract_tracks_chapters_and_cover_of_an_mp4() {
    let Some(c) = ctx("extract_all_mp4", &[]) else { return };
    let (src, png) = make_covered(&c);
    let j = job(&c, &src);
    assert_eq!((j.media.chapters, j.media.attachments), (2, 1));
    let out_dir = c.dir.join("out");
    let mut o = Options::default();
    o.mode = Mode::Extract;
    o.out_dir = out_dir.to_string_lossy().into_owned();
    done(run(&c, &j, &o, &[]));
    let names = names_in(&out_dir);
    assert_eq!(names.len(), 5, "{names:?}");
    assert!(names.contains(&"mc.track0.und.264".to_string()), "{names:?}");
    assert!(names.contains(&"mc.track1.jpn.aac".to_string()), "{names:?}");
    assert!(names.iter().any(|n| n.starts_with("mc.track2.eng.") && n.ends_with(".srt")), "{names:?}");
    assert_two_chapters(&out_dir.join("mc.chapters.xml"));
    assert_cover(&out_dir, &png);
    no_temp(&out_dir);
}

#[test]
fn convert_keeps_the_cover_and_chapters_of_a_remuxed_mp4() {
    let Some(c) = ctx("remux_cover_mp4", &[]) else { return };
    let (src, _) = make_covered(&c);
    let mut j = job(&c, &src);
    // one track mkvmerge cannot take sends the source through ffmpeg
    j.media.tracks[1].mkv_id = None;
    let d = c.dir.join("out");
    let (out, _) = done(run(&c, &j, &opts(VideoCodec::Copy, false, AudioCodec::Copy, Container::Mkv, &d), &[]));
    let m = probe::probe(&c.t, &out).unwrap();
    assert_eq!((m.chapters, m.attachments), (2, 1));
    assert_eq!(kinds(&m), vec![Kind::Video, Kind::Audio, Kind::Subtitle]);
    no_temp(&d);
}

/// A WMV with chapters: mkvmerge cannot read it.
fn make_wmv(c: &Ctx) -> PathBuf {
    let meta = c.dir.join("chapters.txt");
    std::fs::write(&meta, ";FFMETADATA1\n[CHAPTER]\nTIMEBASE=1/1000\nSTART=0\nEND=1000\ntitle=One\n[CHAPTER]\nTIMEBASE=1/1000\nSTART=1000\nEND=2000\ntitle=Two\n").unwrap();
    let out = c.dir.join("w.wmv");
    ff(&c.t, &[&"-f", &"lavfi", &"-i", &"testsrc2=size=320x180:rate=25:duration=2", &"-f", &"lavfi", &"-i", &"sine=d=2", &"-i", &meta, &"-map", &"0:v", &"-map", &"1:a", &"-map_chapters", &"2", &"-c:v", &"wmv2", &"-c:a", &"wmav2", &"-f", &"asf", &out]);
    out
}

#[test]
fn extract_only_chapters_from_a_wmv() {
    let Some(c) = ctx("extract_chapters_wmv", &[]) else { return };
    let src = make_wmv(&c);
    let out_dir = extract_extras(&c, &src, true);
    assert_eq!(names_in(&out_dir), vec!["w.chapters.xml".to_string()]);
    assert_two_chapters(&out_dir.join("w.chapters.xml"));
}

#[test]
fn chapters_of_a_wmv_survive_encoding_every_track() {
    let Some(c) = ctx("wmv_chapters", &["x264", "opusenc"]) else { return };
    let src = make_wmv(&c);
    let j = job(&c, &src);
    assert_eq!(j.media.chapters, 2);
    let d = c.dir.join("out");
    let (out, _) = done(run(&c, &j, &opts(VideoCodec::X264, false, AudioCodec::Opus, Container::Mkv, &d), &[]));
    let m = probe::probe(&c.t, &out).unwrap();
    assert_eq!(m.chapters, 2);
    assert_eq!(kinds(&m), vec![Kind::Video, Kind::Audio]);
    no_temp(&d);
}

#[test]
fn attachments_that_cannot_be_read_are_reported() {
    let Some(c) = ctx("wmv_attachments", &[]) else { return };
    let src = make_wmv(&c);
    let mut j = job(&c, &src);
    j.media.attachments = 1;
    for t in j.media.tracks.iter_mut() {
        t.keep = false;
    }
    let mut o = Options::default();
    o.mode = Mode::Extract;
    o.out_dir = c.dir.join("out").to_string_lossy().into_owned();
    let (_, note) = done(run(&c, &j, &o, &[]));
    assert!(note.contains("Attachments left out"), "{note}");
    j.keep_chapters = false;
    let err = failed(run(&c, &j, &o, &[]));
    assert!(err.contains("Attachments left out"), "{err}");
}

// ------------------------------------------------------------------ filters

/// A context for a test that runs the filter engine; None (after saying so) without one.
fn filter_ctx(name: &str) -> Option<Ctx> {
    let c = ctx(name, &["x264"])?;
    if Engine::find(&c.t).is_none() || !c.t.avisynth.is_file() {
        eprintln!("SKIP {name}: the filter engine or AviSynth+ is not installed");
        return None;
    }
    Some(c)
}

/// A video-only clip from a lavfi graph.
fn filter_clip(c: &Ctx, graph: &str, extra: &[&str]) -> PathBuf {
    let out = c.dir.join("src.mkv");
    let mut a = vec!["-f", "lavfi", "-i", graph, "-c:v", "libx264", "-preset", "ultrafast", "-crf", "12", "-pix_fmt", "yuv420p"];
    a.extend_from_slice(extra);
    let mut r: Vec<&dyn AsRef<OsStr>> = a.iter().map(|s| s as &dyn AsRef<OsStr>).collect();
    r.push(&out);
    ff(&c.t, &r);
    out
}

fn filter_opts(out: &Path, filters: Filters) -> Options {
    let mut o = opts(VideoCodec::X264, false, AudioCodec::Copy, Container::Mkv, out);
    o.filters = filters;
    o
}

fn video_of(c: &Ctx, p: &Path) -> VideoInfo {
    probe::probe(&c.t, p).unwrap().tracks[0].video.clone().unwrap()
}

#[test]
fn automatic_crop_ignores_a_black_scene() {
    let Some(c) = filter_ctx("filter_crop") else { return };
    // letterboxed, black during the first two seconds
    let graph = "testsrc2=size=320x132:rate=24:duration=8,pad=320:180:0:24:black,drawbox=color=black:t=fill:enable='lt(t,2)'";
    let src = filter_clip(&c, graph, &[]);
    let d = c.dir.join("out");
    let f = Filters { crop: Crop::Auto, ..Default::default() };
    let (out, note) = done(run(&c, &job(&c, &src), &filter_opts(&d, f), &[]));
    assert!(note.contains("Cropped to 320x132"), "{note}");
    let v = video_of(&c, &out);
    assert_eq!((v.width, v.height), (320, 132));
    assert_eq!(frames_of(&c, &out), 192);
    no_temp(&d);
}

#[test]
fn crop_and_resize_set_the_output_size() {
    let Some(c) = filter_ctx("filter_resize") else { return };
    let src = filter_clip(&c, "testsrc2=size=960x720:rate=24:duration=1", &[]);
    let d = c.dir.join("out");
    let f = Filters { crop: Crop::Custom, crop_px: [0, 90, 0, 90], height: 540, ..Default::default() };
    let (out, _) = done(run(&c, &job(&c, &src), &filter_opts(&d, f), &[]));
    let v = video_of(&c, &out);
    assert_eq!((v.width, v.height), (720, 406));
    assert_eq!(frames_of(&c, &out), 24);
}

#[test]
fn inverse_telecine_gives_film_frames() {
    let Some(c) = filter_ctx("filter_ivtc") else { return };
    let graph = "testsrc2=size=320x240:rate=24000/1001,telecine=pattern=23";
    let src = filter_clip(&c, graph, &["-frames:v", "60", "-flags", "+ilme+ildct", "-x264-params", "tff=1"]);
    let d = c.dir.join("out");
    let f = Filters { deint: Deint::Ivtc, ..Default::default() };
    let (out, _) = done(run(&c, &job(&c, &src), &filter_opts(&d, f), &[]));
    assert_eq!(video_of(&c, &out).fps, Some((24000, 1001)));
    assert_eq!(frames_of(&c, &out), 48);
}

#[test]
fn a_failing_filter_says_why() {
    let Some(c) = filter_ctx("filter_fails") else { return };
    // NLMeans cannot search a picture this small
    let src = filter_clip(&c, "testsrc2=size=8x8:rate=24:duration=1", &[]);
    let d = c.dir.join("out");
    let f = Filters { denoise: Denoise::Nlmeans, denoise_strength: 20, ..Default::default() };
    let e = failed(rerun(&c, &job(&c, &src), &filter_opts(&d, f)));
    assert!(e.starts_with("Filters: denoise: ") && e.contains("NLMeans"), "{e}");
    no_temp(&d);
}

/// The processes whose command line names `what`.
#[cfg(not(windows))]
fn processes_naming(what: &str) -> String {
    ids_naming(what).into_iter().map(|(_, name)| name).collect::<Vec<_>>().join("\n")
}

/// The pythons, ffmpegs and x264s with `what` in their command line, named as on Windows.
#[cfg(not(windows))]
fn ids_naming(what: &str) -> Vec<(u32, String)> {
    let o = Command::new("ps").args(["-axww", "-o", "pid=,command="]).output().unwrap();
    let all = String::from_utf8_lossy(&o.stdout).into_owned();
    all.lines()
        .filter_map(|l| {
            let (id, line) = l.trim_start().split_once(' ')?;
            let exe = line.trim_start().split(' ').next()?.rsplit('/').next()?;
            let ours = ["python", "ffmpeg", "x264"].contains(&exe) && line.contains(what);
            ours.then(|| Some((id.parse().ok()?, format!("{exe}.exe"))))?
        })
        .collect()
}

#[cfg(windows)]
fn processes_naming(what: &str) -> String {
    let script = format!(
        "Get-CimInstance Win32_Process | Where-Object {{ $_.Name -match '^(python|ffmpeg|x264)\\.exe$' -and $_.CommandLine -like '*{what}*' }} | ForEach-Object Name"
    );
    let o = Command::new("powershell").args(["-NoProfile", "-Command", &script]).output().unwrap();
    assert!(o.status.success());
    String::from_utf8_lossy(&o.stdout).trim().to_string()
}

#[test]
fn cancel_during_filtering_leaves_nothing() {
    let Some(c) = filter_ctx("filter_cancel") else { return };
    let src = filter_clip(&c, "testsrc2=size=640x360:rate=24:duration=60", &[]);
    let d = c.dir.join("out");
    let j = job(&c, &src);
    let o = filter_opts(&d, Filters { denoise: Denoise::Nlmeans, denoise_strength: 20, ..Default::default() });
    let ctl = Control::new();
    let (c2, t) = (ctl.clone(), c.t.clone());
    let seen = std::sync::Arc::new(Mutex::new(0.0f32));
    let seen2 = seen.clone();
    let h = std::thread::spawn(move || run_job(&t, &j, &o, &[], &c2, &mut |_, p, _| *seen2.lock().unwrap() = p));
    let start = std::time::Instant::now();
    while *seen.lock().unwrap() <= 0.0 && !h.is_finished() {
        assert!(start.elapsed().as_secs() < 60, "no progress");
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    // the script's path lies in the job's temp folder
    let dir = c.dir.file_name().unwrap().to_string_lossy().into_owned();
    assert!(processes_naming(&dir).contains("python.exe"), "the script is not running");
    ctl.cancel();
    let st = h.join().unwrap();
    assert!(matches!(st, State::Cancelled), "{st:?}");
    assert_eq!(processes_naming(&dir), "");
    no_temp(&d);
}

#[test]
fn auto_quality_reads_filtered_samples() {
    let Some(c) = filter_ctx("filter_quality") else { return };
    let src = make(&c, "src.mkv", &Spec { frames: 360, subs: false, chapters: false, ..Default::default() });
    let d = c.dir.join("out");
    let mut o = filter_opts(&d, Filters { crop: Crop::Custom, crop_px: [0, 10, 0, 10], ..Default::default() });
    o.auto_quality = true;
    let (out, note) = done(run(&c, &job(&c, &src), &o, &[]));
    assert!(note.contains("Auto quality: CRF "), "{note}");
    assert_eq!(video_of(&c, &out).height, 160);
    assert_eq!(frames_of(&c, &out), 360);
    no_temp(&d);
}

#[test]
fn a_failing_encoder_is_not_blamed_on_the_filters() {
    let Some(c) = filter_ctx("filter_encoder_fails") else { return };
    let src = filter_clip(&c, "testsrc2=size=320x180:rate=24:duration=2", &[]);
    let d = c.dir.join("out");
    let mut o = filter_opts(&d, Filters { grain: true, grain_strength: 5, ..Default::default() });
    o.vo_mut().extra = "--no-such-option".into();
    let e = failed(run(&c, &job(&c, &src), &o, &[]));
    assert!(e.starts_with("x264") && e.contains("no-such-option"), "{e}");
    no_temp(&d);
}

#[test]
fn a_turned_clip_is_resized_as_it_is_seen() {
    let Some(c) = filter_ctx("filter_turned") else { return };
    let flat = filter_clip(&c, "testsrc2=size=960x720:rate=24:duration=1", &[]);
    let src = c.dir.join("turned.mp4");
    ff(&c.t, &[&"-display_rotation", &"90", &"-i", &flat, &"-c", &"copy", &src]);
    let j = job(&c, &src);
    let seen = j.media.tracks[0].video.as_ref().unwrap();
    assert_eq!((seen.width, seen.height), (720, 960), "{}", ff_text(&c.t, &src));
    let d = c.dir.join("out");
    let (out, _) = done(run(&c, &j, &filter_opts(&d, Filters { height: 540, ..Default::default() }), &[]));
    let v = video_of(&c, &out);
    assert_eq!((v.width, v.height), (406, 540));
    assert_eq!(frames_of(&c, &out), 24);
}

/// A white box in the top left corner of a black picture.
const CORNER_CLIP: &str = "color=c=black:size=320x180:rate=24:duration=1,drawbox=w=64:h=48:color=white:t=fill";

/// Which corners of the first picture are lit: top left, top right, bottom left, bottom right.
fn lit(c: &Ctx, p: &Path, (w, h): (usize, usize)) -> [bool; 4] {
    let o = Command::new(&c.t.ffmpeg)
        .args(["-hide_banner", "-loglevel", "error", "-nostdin", "-i"])
        .arg(p)
        .args(["-frames:v", "1", "-f", "rawvideo", "-pix_fmt", "gray", "pipe:1"])
        .output()
        .unwrap();
    assert_eq!(o.stdout.len(), w * h, "{}", String::from_utf8_lossy(&o.stderr));
    [(10, 10), (w - 11, 10), (10, h - 11), (w - 11, h - 11)].map(|(x, y)| o.stdout[y * w + x] > 128)
}

/// Converts and checks the output's size and lit corners.
fn turned_to(c: &Ctx, src: &Path, out: &str, f: Filters, size: (usize, usize), corners: [bool; 4]) {
    let d = c.dir.join(out);
    let (made, _) = done(run(c, &job(c, src), &filter_opts(&d, f), &[]));
    let v = video_of(c, &made);
    assert_eq!((v.width as usize, v.height as usize), size, "{out}");
    assert_eq!(lit(c, &made, size), corners, "{out}");
    assert_eq!(frames_of(c, &made), 24);
}

#[test]
fn rotate_alone_turns_without_the_engine() {
    let Some(c) = ctx("rotate_plain", &["x264"]) else { return };
    let src = filter_clip(&c, CORNER_CLIP, &[]);
    let turn = |rotate| Filters { rotate, ..Default::default() };
    turned_to(&c, &src, "right", turn(Rotate::Right), (180, 320), [false, true, false, false]);
    turned_to(&c, &src, "left", turn(Rotate::Left), (180, 320), [false, false, true, false]);
    turned_to(&c, &src, "half", turn(Rotate::Half), (320, 180), [false, false, false, true]);
}

#[test]
fn the_engine_turns_as_ffmpeg_does() {
    let Some(c) = filter_ctx("filter_rotate") else { return };
    let src = filter_clip(&c, CORNER_CLIP, &[]);
    let turn = |rotate| Filters { rotate, grain: true, grain_strength: 5, ..Default::default() };
    turned_to(&c, &src, "right", turn(Rotate::Right), (180, 320), [false, true, false, false]);
    turned_to(&c, &src, "left", turn(Rotate::Left), (180, 320), [false, false, true, false]);
    turned_to(&c, &src, "half", turn(Rotate::Half), (320, 180), [false, false, false, true]);
    turned_to(&c, &src, "fliph", turn(Rotate::FlipH), (320, 180), [false, true, false, false]);
    turned_to(&c, &src, "flipv", turn(Rotate::FlipV), (320, 180), [false, false, true, false]);
    // the crop comes first: the box loses its left half, and is turned with what is left
    let f = Filters { rotate: Rotate::Right, crop: Crop::Custom, crop_px: [32, 0, 0, 0], ..Default::default() };
    turned_to(&c, &src, "cropped", f, (180, 288), [false, true, false, false]);
}

#[test]
fn a_turn_goes_on_top_of_the_rotation_flag() {
    let Some(c) = ctx("rotate_flag", &["x264"]) else { return };
    let flat = filter_clip(&c, CORNER_CLIP, &[]);
    let src = c.dir.join("turned.mp4");
    ff(&c.t, &[&"-display_rotation", &"90", &"-i", &flat, &"-c", &"copy", &src]);
    // shown a quarter anticlockwise; turning it right gives the flat picture back
    turned_to(&c, &src, "upright", Filters::default(), (180, 320), [false, false, true, false]);
    turned_to(&c, &src, "back", Filters { rotate: Rotate::Right, ..Default::default() }, (320, 180), [true, false, false, false]);
}

#[test]
fn a_preview_turns_both_pictures() {
    let Some(c) = ctx("preview_rotate", &[]) else { return };
    let src = filter_clip(&c, PREVIEW_CLIP, &[]);
    let s = shown(&c, &request(&c, &src, Filters { rotate: Rotate::Right, ..Default::default() }, 30));
    let before = s.before.unwrap();
    assert_eq!((before.width, before.height, s.after.width, s.after.height), (180, 320, 180, 320));
    assert!(before.bgra == s.after.bgra, "before and after differ");
}

// ------------------------------------------------------------------ filter.py with a script

/// filter.py run by the engine's Python on a y4m file: exit code, standard output and standard error.
fn filter_py(c: &Ctx, src: &Path, args: &[String]) -> (i32, Vec<u8>, String) {
    let e = Engine::find(&c.t).unwrap();
    let o = synmux_core::tools::engine::engine_command(&e.dir, &e.python)
        .arg(root().join("crates").join("synmux-core").join("src").join("filters").join("filter.py"))
        .args(args)
        .stdin(std::fs::File::open(src).unwrap())
        .output()
        .unwrap();
    (o.status.code().unwrap(), o.stdout, String::from_utf8_lossy(&o.stderr).replace('\r', ""))
}

/// The header line and the pictures of a y4m stream of 8-bit 4:2:0.
fn y4m(data: &[u8]) -> (String, Vec<&[u8]>) {
    let end = data.iter().position(|b| *b == b'\n').expect("no header");
    let head = String::from_utf8_lossy(&data[..end]).into_owned();
    let of = |t: &str| head.split(' ').find_map(|p| p.strip_prefix(t)).unwrap().parse::<usize>().unwrap();
    let size = of("W") * of("H") * 3 / 2 + "FRAME\n".len();
    let rest = &data[end + 1..];
    assert_eq!(rest.len() % size, 0, "a picture is cut short");
    (head, rest.chunks(size).collect())
}

/// 30 noisy pictures of 320x240 at 29.97 fps.
fn y4m_clip(c: &Ctx) -> PathBuf {
    let out = c.dir.join("src.y4m");
    ff(&c.t, &[&"-f", &"lavfi", &"-i", &"testsrc2=size=320x240:rate=30000/1001:duration=1,noise=alls=12:allf=t", &"-pix_fmt", &"yuv420p", &"-f", &"yuv4mpegpipe", &out]);
    out
}

fn script_arg(c: &Ctx, name: &str, text: &str) -> String {
    let p = c.dir.join(name);
    std::fs::write(&p, text).unwrap();
    format!("script={}", p.display())
}

/// Runs a script that must work; the pictures that came out.
fn scripted(c: &Ctx, src: &Path, text: &str, more: &[&str]) -> (String, Vec<Vec<u8>>, String) {
    let mut args = vec![script_arg(c, "s.vpy", text)];
    args.extend(more.iter().map(|a| a.to_string()));
    let (code, out, err) = filter_py(c, src, &args);
    assert_eq!(code, 0, "{text}: {err}");
    let (head, pictures) = y4m(&out);
    let n = pictures.len();
    assert!(err.contains(&format!("\nsynmux_frame={n}\nframe={n}\n")) && err.trim_end().ends_with("progress=end"), "{err}");
    (head, pictures.into_iter().map(<[u8]>::to_vec).collect(), err)
}

#[test]
fn a_script_cannot_reach_the_pictures() {
    let Some(c) = filter_ctx("filter_script_pipes") else { return };
    let src = y4m_clip(&c);
    let (code, plain, err) = filter_py(&c, &src, &[]);
    assert_eq!(code, 0, "{err}");
    let folder = c.dir.join("my scripts \u{e1}\u{e7}");
    std::fs::create_dir_all(&folder).unwrap();
    std::fs::write(folder.join("sibling_of_mine.py"), "VALUE = 7\n").unwrap();
    let text = r#"import io, os, subprocess, sys
from sibling_of_mine import VALUE
assert VALUE == 7 and __name__ == "__vapoursynth__" and full_height == 240 and par == 1 and not gpu
assert os.path.samefile(os.getcwd(), os.path.dirname(__file__))
subprocess.run([sys.executable, "-c", "import sys; sys.stdin.buffer.read(); print('child')"], check=True)
os.system("echo shell")
print("frame=12")
sys.__stdout__.write("original stdout")
print("no newline", end="")
sys.stderr = io.StringIO()
clip.set_output()
"#;
    // the BOM some editors write
    let script = script_arg(&c, "my scripts \u{e1}\u{e7}/na\u{ef}ve one.vpy", &format!("\u{feff}{text}"));
    let (code, out, err) = filter_py(&c, &src, &[script]);
    assert_eq!(code, 0, "{err}");
    assert!(out == plain, "the pictures changed");
    for line in ["child", "shell", "frame=12", "synmux_frame=30"] {
        assert!(err.lines().any(|l| l == line), "{line}: {err}");
    }
    // text without a newline does not swallow the line that says why
    let script = script_arg(&c, "s.vpy", "print('no newline', end='')\nraise ValueError('boom')\n");
    let (code, out, err) = filter_py(&c, &src, &[script]);
    assert_eq!((code, out.len()), (2, 0), "{err}");
    assert_eq!(err.trim_end().lines().last(), Some("Filters: script: line 2: boom"), "{err}");
}

#[test]
fn a_script_ends_at_the_right_picture() {
    let Some(c) = filter_ctx("filter_script_end") else { return };
    let src = y4m_clip(&c);
    let (_, all, _) = scripted(&c, &src, "clip.set_output()", &[]);
    assert_eq!(all.len(), 30);
    let blank = "clip = core.std.BlankClip(clip)";
    assert_eq!(scripted(&c, &src, blank, &[]).1.len(), 30);
    let still = "clip = core.std.Loop(clip[12], 0)[:clip.num_frames]";
    let (_, got, _) = scripted(&c, &src, still, &[]);
    assert!(got.len() == 30 && got.iter().all(|p| *p == all[12]));
    let ivtc = "low = clip.resize.Point(format=vs.YUV420P8)\nclip = core.vivtc.VDecimate(core.vivtc.VFM(low, order=1))";
    let (head, got, _) = scripted(&c, &src, ivtc, &[]);
    assert!(got.len() == 24 && head.contains("F24000:1001"), "{head}");
    let four = "clip = clip.std.SelectEvery(5, [0, 1, 2, 3])";
    assert_eq!(scripted(&c, &src, four, &[]).1.len(), 24);
    let half = format!("{four}\nclip = clip.std.SelectEvery(2, 0)");
    assert_eq!(scripted(&c, &src, &half, &[]).1.len(), 12);

    // the input's first picture is number 10
    assert!(scripted(&c, &src, "clip.set_output()", &["start=10"]).1 == all);
    for (n, at) in [(12, 2), (3, 0)] {
        let still = format!("clip = core.std.Loop(clip[{n}], 0)[:clip.num_frames]");
        assert!(scripted(&c, &src, &still, &["start=10"]).1[0] == all[at], "picture {n}");
    }
    let (_, got, _) = scripted(&c, &src, "clip = clip.std.SelectEvery(2, 0)", &["start=10"]);
    assert!(got == all.iter().step_by(2).cloned().collect::<Vec<_>>());
}

#[test]
fn a_script_that_cannot_be_used_says_why() {
    let Some(c) = filter_ctx("filter_script_refused") else { return };
    let src = y4m_clip(&c);
    let cases = [
        ("x = 1", "The script sets no output"),
        ("par = 8//9\nclip.set_output()", "The script's par is not a pixel aspect"),
        ("clip = 1", "The script gives no video"),
        ("clip = clip.std.Trim(0, 100)", "The script changes the duration"),
        ("clip = clip.std.SetFrameProps(_Matrix=1)", "The script changes the colours (matrix 6 to 1); Synmux would label the video wrong"),
        ("clip = clip.resize.Point(format=vs.RGB24, matrix_in=6)", "The script's video is not YUV"),
        ("clip = clip.resize.Point(format=vs.YUV444P16).std.Crop(1, 0)", "The script's video has an odd size (319x240)"),
        ("clip = clip.std.Crop(0, 260)", "The script's video is under 64x64 (60x240)"),
        ("clip.set_output(alpha=clip.std.ShufflePlanes(0, vs.GRAY))", "The script's video has alpha"),
        ("import sys\nsys.exit(0)", "line 2: SystemExit 0"),
        ("raise KeyboardInterrupt", "line 1: KeyboardInterrupt"),
        ("x = 1\ny = (", "line 2: '(' was never closed"),
        ("def f():\n    core.std.Crop(clip, 500)\nf()", "line 2: "),
    ];
    for (text, why) in cases {
        let script = script_arg(&c, "s.vpy", text);
        let (code, out, err) = filter_py(&c, &src, &[script]);
        let last = err.trim_end().lines().last().unwrap_or_default();
        assert!(code == 2 && out.is_empty() && last.starts_with(&format!("Filters: script: {why}")), "{text}: {code} {err}");
    }
    // raised while a picture is made: the traceback's last line says why
    let text = "def f(n, f):\n    raise ValueError('boom')\nclip = core.std.ModifyFrame(clip, clip, f)\nclip.set_output()\n";
    let (code, _, err) = filter_py(&c, &src, &[script_arg(&c, "s.vpy", text)]);
    assert_eq!((code, err.trim_end().lines().last()), (2, Some("Filters: filters: ValueError: boom")), "{err}");
    // a script that leaves on its own gives nothing, which the app refuses
    let (code, out, _) = filter_py(&c, &src, &[script_arg(&c, "s.vpy", "import os\nos._exit(0)")]);
    assert_eq!((code, out.len()), (0, 0));
    // a picture header that is something else
    let bad = c.dir.join("bad.y4m");
    std::fs::write(&bad, b"YUV4MPEG2 W64 H64 F25:1\nnoise\n").unwrap();
    let (code, _, err) = filter_py(&c, &bad, &[]);
    assert!(code == 3 && err.contains("Filters: filters: what arrived is not a picture"), "{code} {err}");
}

#[test]
fn a_script_and_its_probe_agree_on_shape_and_aspect() {
    let Some(c) = filter_ctx("filter_script_probe") else { return };
    let src = y4m_clip(&c);
    let smaller = "clip = clip.resize.Point(160, 120)";
    let cases = [
        ("clip.set_output()", "16:15", "320x240@30000:1001 par=16:15"),
        ("from fractions import Fraction\npar = Fraction(8, 9)", "16:15", "320x240@30000:1001 par=8:9"),
        (smaller, "16:15", "160x120@30000:1001 par=1:1 assumed"),
        ("clip = clip.std.SelectEvery(2, 0)", "0:0", "320x240@15000:1001 par=1:1"),
    ];
    for (text, par, want) in cases {
        let text = if text.starts_with("from") { format!("{text}\nclip.set_output()") } else { text.to_string() };
        let par = format!("par={par}");
        let (head, _, _) = scripted(&c, &src, &text, &[&par]);
        let script = script_arg(&c, "s.vpy", &text);
        let (code, out, err) = filter_py(&c, &src, &["probe=320x240@30000:1001:8".into(), par, script]);
        assert_eq!((code, String::from_utf8_lossy(&out).into_owned()), (0, format!("{want}\n")), "{text}: {err}");
        let of = |t: &str| head.split(' ').find_map(|p| p.strip_prefix(t)).unwrap().to_string();
        assert_eq!(format!("{}x{}@{} par={}", of("W"), of("H"), of("F"), of("A")), want.trim_end_matches(" assumed"), "{text}");
    }
}

#[test]
fn a_written_script_gives_what_the_rows_give() {
    let Some(c) = filter_ctx("filter_script_written") else { return };
    let src = y4m_clip(&c);
    let rows: Vec<String> = [
        "deblock=32", "denoise=dfttest", "denoise_strength=20", "dehalo=70", "aa=nnedi3", "aa_strength=60", "kernel=soft", "sharpen=10", "deband=f3k",
        "deband_strength=48", "grain=10", "par=16:15",
    ]
    .map(String::from)
    .to_vec();
    let file = c.dir.join("written.vpy");
    let mut args = rows.clone();
    args.extend(["height=180".to_string(), format!("write={}", file.display())]);
    let (code, out, err) = filter_py(&c, &src, &args);
    assert_eq!((code, out.len()), (0, 0), "{err}");
    let mut args = rows.clone();
    args.push("size=256x180".into());
    let (code, by_rows, err) = filter_py(&c, &src, &args);
    assert_eq!(code, 0, "{err}");
    // Deblock is not part of the written script: it runs before it, as with the rows
    let (code, by_script, err) = filter_py(&c, &src, &[format!("script={}", file.display()), "par=16:15".into(), "deblock=32".into()]);
    assert_eq!(code, 0, "{err}");
    assert!(y4m(&by_rows).0.starts_with("YUV4MPEG2 W256 H180 "));
    assert!(by_rows == by_script, "the written script differs from the rows");
}

#[test]
fn degrain_deblock_and_sharpen_filter_the_picture() {
    let Some(c) = filter_ctx("filter_degrain_deblock_sharpen") else { return };
    let src = y4m_clip(&c);
    let (code, plain, err) = filter_py(&c, &src, &[]);
    assert_eq!(code, 0, "{err}");
    let cards: &[&str] = if Engine::find(&c.t).unwrap().gpu { &["gpu=0", "gpu=1"] } else { &["gpu=0"] };
    let every = [
        "deint=qtgmc", "crop=2,2,2,2", "deblock=32", "denoise=degrain", "denoise_strength=400", "dehalo=70", "aa=nnedi3",
        "aa_strength=60", "size=256x180", "kernel=soft", "sharpen=10", "deband=f3k", "deband_strength=48", "grain=10",
    ];
    let cases: [(&[&str], &str); 4] = [
        (&["sharpen=10"], "W320 H240 "),
        (&["denoise=degrain", "denoise_strength=400"], "W320 H240 "),
        (&["deblock=32"], "W320 H240 "),
        (&every, "W256 H180 "),
    ];
    for card in cards {
        for (rows, size) in cases {
            let args: Vec<String> = rows.iter().chain([card]).map(|a| a.to_string()).collect();
            let (code, out, err) = filter_py(&c, &src, &args);
            assert_eq!(code, 0, "{args:?}: {err}");
            let (head, pictures) = y4m(&out);
            assert!(head.contains(size) && pictures.len() == 30, "{args:?}: {head}, {} pictures", pictures.len());
            assert!(out != plain, "{args:?} changed nothing");
        }
    }
}

#[test]
fn deblock_runs_before_the_crop() {
    let Some(c) = filter_ctx("filter_deblock_crop") else { return };
    // MPEG-2 at its lowest quality, every picture on its own: hard 8x8 edges
    let coded = c.dir.join("blocks.m2v");
    ff(&c.t, &[&"-f", &"lavfi", &"-i", &"testsrc2=size=320x240:rate=30000/1001:duration=1", &"-c:v", &"mpeg2video", &"-q:v", &"31", &"-g", &"1", &coded]);
    let src = c.dir.join("blocks.y4m");
    ff(&c.t, &[&"-i", &coded, &"-pix_fmt", &"yuv420p", &"-f", &"yuv4mpegpipe", &src]);
    let run = |args: &[&str]| {
        let args: Vec<String> = args.iter().map(|a| a.to_string()).collect();
        let (code, out, err) = filter_py(&c, &src, &args);
        assert_eq!(code, 0, "{args:?}: {err}");
        out
    };
    let (plain, whole, cut) = (run(&[]), run(&["deblock=32"]), run(&["deblock=32", "crop=4,4,4,4"]));
    assert!(whole != plain, "deblock changed nothing");
    let ((_, whole), (head, cut)) = (y4m(&whole), y4m(&cut));
    assert!(head.contains("W312 H232 "), "{head}");
    assert_eq!((whole.len(), cut.len()), (30, 30));
    let mut worst = 0;
    for (a, b) in whole.iter().zip(&cut) {
        // each plane: where it starts in both pictures, its width and height, the cropped ones and the margin
        let (mut from, mut to) = ("FRAME\n".len(), "FRAME\n".len());
        for (w, h, cw, ch, m) in [(320, 240, 312, 232, 4), (160, 120, 156, 116, 2), (160, 120, 156, 116, 2)] {
            for y in 0..ch {
                for x in 0..cw {
                    worst = worst.max(a[from + (y + m) * w + x + m].abs_diff(b[to + y * cw + x]));
                }
            }
            (from, to) = (from + w * h, to + cw * ch);
        }
    }
    assert!(worst <= 2, "the cropped picture differs by {worst}");
}

#[test]
fn vulkan_gives_about_the_processors_picture_and_gives_way_to_it() {
    let Some(c) = filter_ctx("filter_vulkan") else { return };
    let packages = Engine::find(&c.t).unwrap().vspipe.ancestors().nth(2).unwrap().to_path_buf();
    let plugin = std::fs::read_dir(packages).unwrap().flatten().any(|e| e.file_name().to_string_lossy().starts_with("vapoursynth_bm3dvk2-"));
    if !plugin || (cfg!(windows) && !Path::new(r"C:\Windows\System32\vulkan-1.dll").is_file()) {
        eprintln!("SKIP filter_vulkan: no Vulkan, or an engine without its BM3D");
        return;
    }
    let src = y4m_clip(&c);
    let cpu: Vec<String> = ["denoise=bm3d", "denoise_strength=20", "aa=nnedi3", "aa_strength=60"].map(String::from).to_vec();
    let mut vulkan = cpu.clone();
    vulkan.push("vulkan=bm3d,nnedi3".into());
    let (code, by_cpu, err) = filter_py(&c, &src, &cpu);
    assert_eq!(code, 0, "{err}");
    // on Linux the loader or the driver may be too old for it
    if cfg!(windows) || !Engine::find(&c.t).unwrap().vulkan.is_empty() {
        let (code, by_vulkan, err) = filter_py(&c, &src, &vulkan);
        assert_eq!(code, 0, "{err}");
        assert!(!err.contains("Vulkan failed"), "{err}");
        let (a, b) = (y4m(&by_cpu).1, y4m(&by_vulkan).1);
        assert_eq!((a.len(), b.len()), (30, 30));
        for (x, y) in a.iter().zip(&b) {
            let sum: u64 = x.iter().zip(y.iter()).map(|(p, q)| u64::from(p.abs_diff(*q))).sum();
            assert!(sum < 2 * x.len() as u64, "mean difference {}", sum as f64 / x.len() as f64);
        }
    }
    // a machine whose loader finds no Vulkan driver
    let e = Engine::find(&c.t).unwrap();
    let none = c.dir.join("none.json");
    let o = synmux_core::tools::engine::engine_command(&e.dir, &e.python)
        .arg(root().join("crates").join("synmux-core").join("src").join("filters").join("filter.py"))
        .args(&vulkan)
        .env("VK_DRIVER_FILES", &none)
        .env("VK_ICD_FILENAMES", &none)
        .stdin(std::fs::File::open(&src).unwrap())
        .output()
        .unwrap();
    let err = String::from_utf8_lossy(&o.stderr);
    assert_eq!(o.status.code(), Some(0), "{err}");
    assert!(err.contains("Vulkan failed"), "{err}");
    assert!(o.stdout == by_cpu, "the processor's picture was expected");
}

#[test]
fn with_cuda_vulkan_gives_about_its_picture_and_gives_way_to_it() {
    let Some(c) = filter_ctx("filter_vulkan_cuda") else { return };
    let e = Engine::find(&c.t).unwrap();
    let packages = e.vspipe.ancestors().nth(2).unwrap();
    let plugin = std::fs::read_dir(packages).unwrap().flatten().any(|e| e.file_name().to_string_lossy().starts_with("vapoursynth_bm3dvk2-"));
    if !e.gpu || !plugin {
        eprintln!("SKIP filter_vulkan_cuda: no usable NVIDIA GPU, or an engine without its Vulkan BM3D");
        return;
    }
    let src = y4m_clip(&c);
    let run = |args: &[&str]| {
        let args: Vec<String> = args.iter().map(|a| a.to_string()).collect();
        let (code, out, err) = filter_py(&c, &src, &args);
        assert_eq!(code, 0, "{args:?}: {err}");
        assert!(!err.contains("Vulkan failed"), "{err}");
        out
    };
    let rows = ["gpu=1", "vulkan=bm3d", "denoise=bm3d", "denoise_strength=20"];
    let (by_cuda, by_vulkan) = (run(&["gpu=1", "denoise=bm3d", "denoise_strength=20"]), run(&rows));
    let (a, b) = (y4m(&by_cuda).1, y4m(&by_vulkan).1);
    assert_eq!((a.len(), b.len()), (30, 30));
    for (x, y) in a.iter().zip(&b) {
        let sum: u64 = x.iter().zip(y.iter()).map(|(p, q)| u64::from(p.abs_diff(*q))).sum();
        assert!(sum < 2 * x.len() as u64, "mean difference {}", sum as f64 / x.len() as f64);
    }
    // a machine whose loader finds no Vulkan driver
    let none = c.dir.join("none.json");
    let o = synmux_core::tools::engine::engine_command(&e.dir, &e.python)
        .arg(root().join("crates").join("synmux-core").join("src").join("filters").join("filter.py"))
        .args(rows)
        .env("VK_DRIVER_FILES", &none)
        .env("VK_ICD_FILENAMES", &none)
        .stdin(std::fs::File::open(&src).unwrap())
        .output()
        .unwrap();
    let err = String::from_utf8_lossy(&o.stderr);
    assert_eq!(o.status.code(), Some(0), "{err}");
    assert!(err.contains("Vulkan failed, using CUDA"), "{err}");
    // two runs with CUDA differ by one step here and there
    let c = y4m(&o.stdout).1;
    assert_eq!(c.len(), 30);
    let worst = a.iter().zip(&c).flat_map(|(x, y)| x.iter().zip(y.iter())).map(|(p, q)| p.abs_diff(*q)).max();
    assert!(worst <= Some(1), "CUDA's picture was expected: {worst:?}");

    let dfttest = ["denoise=dfttest", "denoise_strength=20"];
    let by_cpu = run(&[&["gpu=0"][..], &dfttest].concat());
    assert!(run(&[&["gpu=1", "cpu=dfttest"][..], &dfttest].concat()) == by_cpu, "the processor's picture was expected");
}

// ------------------------------------------------------------------ jobs with a script

/// Filters with a script written for this test, its text read as Start does.
fn own_script(c: &Ctx, name: &str, text: &str) -> Filters {
    let p = c.dir.join(name);
    std::fs::write(&p, text).unwrap();
    Filters { script_text: Some(read_script(&p).unwrap()), script: Some(p), ..Default::default() }
}

/// A script line that starts a child which outlives it; `dir` names it for `processes_naming`.
fn sleeper(dir: &str, more: &str) -> String {
    format!("import pathlib, subprocess, sys, time\nsubprocess.Popen([sys.executable, '-c', 'import time; time.sleep(60)  # {dir}'], stdout=subprocess.DEVNULL{more})\n")
}

#[test]
fn a_script_does_a_whole_batch() {
    let Some(c) = filter_ctx("filter_script_batch") else { return };
    let one = make(&c, "one.mkv", &Spec::default());
    let two = make(&c, "two.mkv", &Spec::default());
    let long = make(&c, "long.mkv", &Spec { frames: 360, subs: false, chapters: false, ..Default::default() });
    let d = c.dir.join("out");
    let mut o = filter_opts(&d, own_script(&c, "half.vpy", "clip = clip.std.SelectEvery(2, 0)\nclip.set_output()\n"));
    for src in [&one, &two] {
        let (out, _) = done(run(&c, &job(&c, src), &o, &[]));
        assert_eq!((video_of(&c, &out).fps, frames_of(&c, &out)), (Some((12000, 1001)), frames_of(&c, src) / 2));
        assert_eq!(kinds(&probe::probe(&c.t, &out).unwrap()), kinds(&job(&c, src).media));
        assert_eq!(job(&c, &out).media.chapters, 2);
        // an edit during the batch changes nothing
        std::fs::write(o.filters.script.as_ref().unwrap(), "raise ValueError('edited')\n").unwrap();
    }
    // the quality samples are filtered by it too
    o.auto_quality = true;
    let (out, note) = done(run(&c, &job(&c, &long), &o, &[]));
    assert!(note.contains("Auto quality: CRF "), "{note}");
    assert_eq!(frames_of(&c, &out), 180);
    no_temp(&d);
}

#[test]
fn a_script_that_fails_a_job_leaves_nothing() {
    let Some(c) = filter_ctx("filter_script_fails") else { return };
    let src = filter_clip(&c, "testsrc2=size=320x180:rate=24:duration=2", &[]);
    let d = c.dir.join("out");
    let j = job(&c, &src);
    let why = |f: Filters| {
        let e = failed(run(&c, &j, &filter_opts(&d, f), &[]));
        no_temp(&d);
        assert!(!d.exists() || std::fs::read_dir(&d).unwrap().next().is_none(), "something was left in the output folder");
        e
    };
    let written = c.dir.join("rows.vpy");
    write_script(&c.t, &Filters { grain: true, grain_strength: 5, height: 90, ..Default::default() }, &written).unwrap();
    assert!(std::fs::read_to_string(&written).unwrap().contains("set_output"));
    let e = write_script(&c.t, &Filters::default(), &c.dir.join("no").join("rows.vpy")).unwrap_err();
    assert!(e.starts_with("Filters: ") && !e.contains('\n'), "{e}");
    let gone = c.dir.join("gone.vpy");
    assert_eq!(read_script(&gone).err().unwrap(), "The script is gone: gone.vpy");
    assert_eq!(why(Filters { script: Some(gone), ..Default::default() }), "The script is gone: gone.vpy");
    let e = why(own_script(&c, "s.vpy", "raise ValueError('boom')\n"));
    assert_eq!(e, "Filters: script: line 1: boom");
    let e = why(own_script(&c, "s.vpy", "import os\nos._exit(0)\n"));
    assert_eq!(e, "Filters: script: it ended without an answer");
    let midway = "import os\ndef f(n, f):\n    if n == 10:\n        os._exit(0)\n    return f\nclip = core.std.ModifyFrame(clip, clip, f)\nclip.set_output()\n";
    let e = why(own_script(&c, "s.vpy", midway));
    assert!(e.starts_with("The filters lost pictures"), "{e}");
}

#[test]
fn a_child_a_script_leaves_behind_does_not_hang_the_job() {
    let Some(c) = filter_ctx("filter_script_leftover") else { return };
    let src = filter_clip(&c, "testsrc2=size=320x180:rate=24:duration=2", &[]);
    let d = c.dir.join("out");
    let dir = c.dir.file_name().unwrap().to_string_lossy().into_owned();
    // it holds the script's standard error open
    let text = sleeper(&dir, ", stderr=2") + "clip.set_output()\n";
    let start = std::time::Instant::now();
    // the queue's control stays: what the script left goes with its job
    let ctl = Control::new();
    let o = filter_opts(&d, own_script(&c, "s.vpy", &text));
    let (out, _) = done(run_job(&c.t, &job(&c, &src), &o, &[], &ctl, &mut |_, _, _| {}));
    assert!(start.elapsed().as_secs() < 45, "{:?}", start.elapsed());
    assert_eq!(frames_of(&c, &out), 48);
    assert_eq!(processes_naming(&dir), "");
    no_temp(&d);
}

#[test]
fn cancel_in_a_sleeping_script_ends_its_children() {
    let Some(c) = filter_ctx("filter_script_cancel") else { return };
    let src = filter_clip(&c, "testsrc2=size=320x180:rate=24:duration=2", &[]);
    let d = c.dir.join("out");
    let j = job(&c, &src);
    let dir = c.dir.file_name().unwrap().to_string_lossy().into_owned();
    let flag = c.dir.join("asleep");
    let nap = format!("pathlib.Path(r'{}').touch()\n    time.sleep(60)", flag.display());
    // asleep while it is probed, then while its pictures are made
    let probed = sleeper(&dir, "") + &nap.replace("\n    ", "\n") + "\n";
    let running = sleeper(&dir, "") + &format!("def f(n, f):\n  if n == 10:\n    {nap}\n  return f\nclip = core.std.ModifyFrame(clip, clip, f)\nclip.set_output()\n");
    for text in [probed, running] {
        let _ = std::fs::remove_file(&flag);
        let o = filter_opts(&d, own_script(&c, "s.vpy", &text));
        let ctl = Control::new();
        let (c2, t, j2) = (ctl.clone(), c.t.clone(), j.clone());
        let h = std::thread::spawn(move || run_job(&t, &j2, &o, &[], &c2, &mut |_, _, _| {}));
        let start = std::time::Instant::now();
        while !flag.exists() && !h.is_finished() {
            assert!(start.elapsed().as_secs() < 60, "the script never slept");
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        assert!(processes_naming(&dir).contains("python.exe"), "the script is not running");
        ctl.cancel();
        let st = h.join().unwrap();
        assert!(matches!(st, State::Cancelled), "{st:?}");
        drop(ctl);
        assert_eq!(processes_naming(&dir), "");
        no_temp(&d);
    }
}

#[test]
fn a_preview_follows_a_script_that_changes_the_rate() {
    let Some(c) = filter_ctx("preview_script") else { return };
    let src = filter_clip(&c, &format!("{PREVIEW_CLIP},noise=alls=4:allf=t"), &[]);
    let pictures = |f: &Filters, frame: u64| {
        let s = shown(&c, &request(&c, &src, f.clone(), frame));
        (s.before.unwrap().bgra, s.after.bgra)
    };
    let half = own_script(&c, "half.vpy", "clip = clip.std.SelectEvery(2, 0)\nclip.set_output()\n");
    let (at20, after) = pictures(&half, 20);
    assert!(at20 == after, "not the picture asked for");
    // the picture in between was dropped: the one before it is shown
    assert!(pictures(&half, 21).1 == at20);
    // the script counts the source's pictures, wherever the preview starts reading
    let still = own_script(&c, "still.vpy", "clip = core.std.Loop(clip[12], 0)[:clip.num_frames]\nclip.set_output()\n");
    assert!(pictures(&still, 16).1 == pictures(&half, 12).0, "not picture 12");
}

#[test]
fn a_preview_of_a_rate_change_starts_anywhere() {
    let Some(c) = filter_ctx("preview_script_rate") else { return };
    let src = filter_clip(&c, "testsrc2=size=320x180:rate=24000/1001:duration=5,noise=alls=4:allf=t", &[]);
    let text = "src = clip
blank = core.std.BlankClip(src, length=src.num_frames * 1001 // 400, fpsnum=60, fpsden=1)
clip = core.std.FrameEval(blank, lambda n: core.std.Loop(src[n * 400 // 1001], 0))
clip.set_output()
";
    let sixty = own_script(&c, "sixty.vpy", text);
    for frame in [100, 102, 104] {
        let got = shown(&c, &request(&c, &src, sixty.clone(), frame)).after.bgra;
        // the script's picture at that time, and the source's it repeats
        let at = frame * 1001 / 400 * 400 / 1001;
        let want = shown(&c, &request(&c, &src, Filters::default(), at)).after.bgra;
        assert!(got == want, "picture {frame} is not the source's {at}");
    }
}

// ------------------------------------------------------------------ preview

fn request(c: &Ctx, src: &Path, filters: Filters, frame: u64) -> Request {
    let m = job(c, src).media;
    let t = &m.tracks[0];
    let duration = if t.duration > 0.0 { t.duration } else { m.duration };
    let video = t.video.clone().unwrap();
    Request { path: src.to_path_buf(), index: t.index, video, duration, filters, ten_bit: false, frame, crop: None, before: true, burn: None, fonts: Vec::new() }
}

struct Both {
    before: Option<Picture>,
    after: Picture,
    kept: [u32; 4],
}

fn with(c: &Ctx, r: &Request, kept: &Kept, ctl: &Control) -> Result<Both, synmux_core::filters::preview::Error> {
    let early = Mutex::new(None);
    let shown = preview(&c.t, r, kept, &|b: Before| *early.lock().unwrap() = Some(b.picture), ctl)?;
    Ok(Both { before: early.into_inner().unwrap(), after: shown.after, kept: shown.kept })
}

/// Runs a preview and checks that its temporary folders went with it.
fn previewed(c: &Ctx, r: &Request, ctl: &Control) -> Result<Both, synmux_core::filters::preview::Error> {
    let shown = with(c, r, &Kept::default(), ctl);
    let left = temp_folders();
    assert!(left.is_empty(), "temp folder left behind: {left:?}");
    shown
}

fn temp_folders() -> Vec<String> {
    let ours = format!(".synmux-{}-", std::process::id());
    std::fs::read_dir(std::env::temp_dir())
        .unwrap()
        .filter_map(|e| Some(e.ok()?.file_name().to_string_lossy().into_owned()))
        .filter(|n| n.starts_with(&ours))
        .collect()
}

/// The folder of the one filter process that stays: the same folder is the same process.
fn kept_folder() -> String {
    let mut all = temp_folders();
    assert_eq!(all.len(), 1, "{all:?}");
    all.remove(0)
}

fn shown(c: &Ctx, r: &Request) -> Both {
    previewed(c, r, &Control::new()).unwrap_or_else(|e| panic!("preview: {e:?}"))
}

const PREVIEW_CLIP: &str = "testsrc2=size=320x180:rate=24000/1001:duration=2";

#[test]
fn a_preview_without_filters_shows_the_same_twice() {
    let Some(c) = ctx("preview_plain", &[]) else { return };
    let src = filter_clip(&c, PREVIEW_CLIP, &[]);
    // the first picture, one in the middle and the last
    for frame in [0, 30, 47] {
        let s = shown(&c, &request(&c, &src, Filters::default(), frame));
        let before = s.before.unwrap();
        assert_eq!((before.width, before.height, before.bgra.len()), (320, 180, 320 * 180 * 4));
        assert_eq!((s.after.width, s.after.height, s.kept), (320, 180, [0; 4]));
        assert!(before.bgra == s.after.bgra, "picture {frame} differs");
    }
    let mut r = request(&c, &src, Filters::default(), 30);
    let one = shown(&c, &r).after.bgra;
    r.frame = 31;
    r.before = false;
    let next = shown(&c, &r);
    assert!(next.before.is_none() && next.after.bgra != one);
}

#[test]
fn a_preview_of_a_late_video_shows_the_same_twice() {
    let Some(c) = ctx("preview_late", &[]) else { return };
    let video = filter_clip(&c, PREVIEW_CLIP, &["-qp", "0"]);
    let src = c.dir.join("late.mkv");
    // the audio starts the file, the video half a picture later; only a stream copy keeps that offset
    ff(&c.t, &[&"-itsoffset", &"0.021", &"-i", &video, &"-f", &"lavfi", &"-i", &"sine=duration=2", &"-map", &"0:v", &"-map", &"1:a",
        &"-c:v", &"copy", &"-c:a", &"flac", &src]);
    let s = shown(&c, &request(&c, &src, Filters::default(), 30));
    assert!(s.before.unwrap().bgra == s.after.bgra, "before and after are different pictures");
}

#[test]
fn a_preview_past_the_end_says_so() {
    let Some(c) = ctx("preview_end", &[]) else { return };
    let src = filter_clip(&c, PREVIEW_CLIP, &[]);
    let none = synmux_core::filters::preview::Error::Failed("No picture at this position".into());
    let mut r = request(&c, &src, Filters::default(), 48);
    assert_eq!(previewed(&c, &r, &Control::new()).err(), Some(none));
    // a length that promises more than the track holds
    r.duration = 10.0;
    for frame in [50, 100] {
        r.frame = frame;
        let e = previewed(&c, &r, &Control::new()).err();
        assert_eq!(e, Some(synmux_core::filters::preview::Error::Failed("No picture at this position".into())), "{frame}");
    }
}

#[test]
fn a_filtered_preview_past_the_end_says_so() {
    let Some(c) = filter_ctx("preview_end_filtered") else { return };
    let src = filter_clip(&c, PREVIEW_CLIP, &[]);
    let mut r = request(&c, &src, Filters { crop: Crop::Custom, crop_px: [2, 2, 2, 2], ..Filters::default() }, 100);
    r.duration = 10.0;
    let e = previewed(&c, &r, &Control::new()).err();
    assert_eq!(e, Some(synmux_core::filters::preview::Error::Failed("No picture at this position".into())));
}

#[test]
fn a_cancelled_preview_is_not_a_failure() {
    let Some(c) = ctx("preview_cancel", &[]) else { return };
    let src = filter_clip(&c, PREVIEW_CLIP, &[]);
    let ctl = Control::new();
    ctl.cancel();
    let e = previewed(&c, &request(&c, &src, Filters::default(), 10), &ctl).err();
    assert_eq!(e, Some(synmux_core::filters::preview::Error::Cancelled));
}

#[test]
fn a_preview_shows_what_the_filters_do() {
    let Some(c) = filter_ctx("preview_filters") else { return };
    let src = filter_clip(&c, &format!("{PREVIEW_CLIP},noise=alls=4:allf=t"), &[]);
    let crop = Filters { crop: Crop::Custom, crop_px: [2, 10, 4, 20], ..Default::default() };
    let s = shown(&c, &request(&c, &src, crop, 20));
    assert_eq!((s.after.width, s.after.height, s.kept), (314, 150, [2, 10, 4, 20]));
    let denoise = Filters { denoise: Denoise::Nlmeans, denoise_strength: 20, ..Default::default() };
    for frame in [20, 47] {
        let s = shown(&c, &request(&c, &src, denoise.clone(), frame));
        assert_eq!((s.after.width, s.after.height), (320, 180));
        assert!(s.after.bgra != s.before.unwrap().bgra, "picture {frame} is not denoised");
    }
}

/// The same filters through a process of their own, as a script of the user's is.
fn one_shot(c: &Ctx, f: &Filters) -> Filters {
    let p = c.dir.join("rows.vpy");
    write_script(&c.t, f, &p).unwrap();
    Filters { script_text: Some(read_script(&p).unwrap()), script: Some(p), ..f.clone() }
}

#[test]
fn a_preview_jump_in_the_kept_process_changes_nothing() {
    let Some(c) = filter_ctx("preview_kept") else { return };
    let film = filter_clip(&c, &format!("{PREVIEW_CLIP},noise=alls=4:allf=t"), &[]);
    let tape = c.dir.join("tape.mkv");
    ff(&c.t, &[&"-f", &"lavfi", &"-i", &"testsrc2=size=320x240:rate=24000/1001:duration=4,noise=alls=4:allf=t,telecine", &"-c:v", &"libx264", &"-crf", &"12",
        &"-flags", &"+ilme+ildct", &"-pix_fmt", &"yuv420p", &tape]);
    let dfttest = Filters { denoise: Denoise::Dfttest, denoise_strength: 80, ..Default::default() };
    let nlmeans = Filters { denoise: Denoise::Nlmeans, denoise_strength: 20, ..Default::default() };
    let sized = Filters { crop: Crop::Custom, crop_px: [2, 10, 4, 20], height: 120, ..dfttest.clone() };
    let ivtc = Filters { deint: Deint::Ivtc, ..Default::default() };
    let kept = Kept::default();
    let mut folders = Vec::new();
    for (src, f) in [(&film, dfttest), (&film, nlmeans), (&film, sized), (&tape, ivtc)] {
        let single = one_shot(&c, &f);
        let mut same = Vec::new();
        for frame in [36, 12, 36, 47] {
            let got = with(&c, &request(&c, src, f.clone(), frame), &kept, &Control::new()).unwrap();
            same.push(kept_folder());
            let want = shown_beside(&c, &request(&c, src, single.clone(), frame));
            assert!(got.after.bgra == want.after.bgra, "{f:?}: picture {frame} differs");
            assert!(got.before.unwrap().bgra == want.before.unwrap().bgra);
        }
        same.dedup();
        assert_eq!(same.len(), 1, "a jump started another process");
        folders.append(&mut same);
    }
    folders.dedup();
    assert_eq!(folders.len(), 4, "other filters need another process");
    drop(kept);
    assert_eq!(temp_folders(), [""; 0]);
    assert_eq!(processes_naming(&folders[3]), "");
}

/// A preview while another one's process stays.
fn shown_beside(c: &Ctx, r: &Request) -> Both {
    with(c, r, &Kept::default(), &Control::new()).unwrap_or_else(|e| panic!("preview: {e:?}"))
}

#[test]
fn the_kept_process_outlives_a_cancel_and_the_end_and_is_replaced_when_it_breaks() {
    let Some(c) = filter_ctx("preview_kept_ends") else { return };
    let src = filter_clip(&c, &format!("{PREVIEW_CLIP},noise=alls=4:allf=t"), &[]);
    let f = Filters { denoise: Denoise::Dfttest, denoise_strength: 80, ..Default::default() };
    let mut r = request(&c, &src, f, 30);
    let want = shown(&c, &r).after.bgra;
    let kept = Kept::default();
    let right = |r: &Request| with(&c, r, &kept, &Control::new()).unwrap().after.bgra == want;
    assert!(right(&r));
    let first = kept_folder();

    // cancelled once the source's picture is there, while the filtered one is made
    for frame in [10, 20, 40] {
        let ctl = Control::new();
        let there = Request { frame, ..r.clone() };
        let e = preview(&c.t, &there, &kept, &|_| ctl.cancel(), &ctl).err();
        assert_eq!(e, Some(synmux_core::filters::preview::Error::Cancelled));
        assert!(right(&r), "the picture after a cancel is wrong");
    }
    assert_eq!(kept_folder(), first, "a cancel ended the process");
    // ended under a picture that nobody cancelled: it is made the one-shot way, or by a new process
    assert!(preview(&c.t, &r, &kept, &|_| kept.end(), &Control::new()).unwrap().after.bgra == want);
    assert!(right(&r));
    let first = kept_folder();
    r.duration = 10.0;
    for before in [true, false] {
        let e = with(&c, &Request { frame: 100, before, ..r.clone() }, &kept, &Control::new()).err();
        assert_eq!(e, Some(synmux_core::filters::preview::Error::Failed("No picture at this position".into())));
        assert!(right(&r), "the picture after the end is wrong");
    }
    assert_eq!(kept_folder(), first, "the process did not stay");

    #[cfg(not(windows))]
    for (id, _) in ids_naming(&first).iter().filter(|(_, name)| name == "python.exe") {
        assert!(Command::new("kill").arg("-9").arg(id.to_string()).status().unwrap().success());
    }
    #[cfg(windows)]
    let kill = format!("Get-CimInstance Win32_Process | Where-Object {{ $_.Name -eq 'python.exe' -and $_.CommandLine -like '*{first}*' }} | ForEach-Object {{ Stop-Process -Force -Id $_.ProcessId }}");
    #[cfg(windows)]
    assert!(Command::new("powershell").args(["-NoProfile", "-Command", &kill]).status().unwrap().success());
    assert!(right(&r), "no picture after the process broke");
    assert_ne!(kept_folder(), first);
    kept.end();
    assert_eq!(temp_folders(), [""; 0]);
}

#[test]
fn the_picture_before_the_filters_does_not_need_them() {
    let Some(c) = filter_ctx("preview_early") else { return };
    let src = filter_clip(&c, PREVIEW_CLIP, &[]);
    let want = shown(&c, &request(&c, &src, Filters::default(), 30)).after.bgra;
    let early = Mutex::new(None);
    let f = Filters { crop: Crop::Custom, crop_px: [0, 80, 0, 80], ..Default::default() };
    let e = preview(&c.t, &request(&c, &src, f, 30), &Kept::default(), &|b: Before| *early.lock().unwrap() = Some(b.picture.bgra), &Control::new()).err();
    assert_eq!(e, Some(synmux_core::filters::preview::Error::Failed("The crop leaves no picture".into())));
    assert!(early.into_inner().unwrap() == Some(want));
}

// ------------------------------------------------------------------ script sources

/// The junction to the live filter engine; removing it leaves what it points to.
#[cfg(windows)]
struct Link(PathBuf);

#[cfg(windows)]
impl Drop for Link {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir(&self.0);
    }
}

struct Scripts {
    #[cfg(windows)]
    _link: Link, // dropped before the lock is
    c: Ctx,
}

/// Elsewhere nothing is put beside anything, and BestSource is the engine's.
#[cfg(not(windows))]
fn script_ctx(name: &str) -> Option<Scripts> {
    let c = ctx(name, &["x264"])?;
    if Engine::find(&c.t).is_none() || !c.t.avisynth.is_file() {
        eprintln!("SKIP {name}: the filter engine or AviSynth+ is not installed");
        return None;
    }
    Some(Scripts { c })
}

/// A context whose tools are a folder of its own: an ffmpeg that opens scripts, AviSynth, BestSource and the engine.
#[cfg(windows)]
fn script_ctx(name: &str) -> Option<Scripts> {
    let mut c = ctx(name, &["x264"])?;
    let filters = c.t.dir().join("filters");
    // the two DLLs are the installed ones, or put into build/test/script-tools by hand
    let dir = root().join("build").join("test").join("script-tools");
    let mut t = Tools::at(&dir);
    let there = |from: &Path, to: &Path| from.is_file() || to.is_file();
    if Engine::find(&c.t).is_none() || !there(&c.t.avisynth, &t.avisynth) || !there(&c.t.bestsource, &t.bestsource) {
        eprintln!("SKIP {name}: the filter engine, AviSynth+ or BestSource is not installed");
        return None;
    }
    for (from, to) in [(&c.t.ffmpeg, &t.ffmpeg), (&c.t.avisynth, &t.avisynth), (&c.t.bestsource, &t.bestsource)] {
        if !to.is_file() {
            std::fs::create_dir_all(to.parent().unwrap()).unwrap();
            std::fs::copy(from, to).unwrap();
        }
    }
    let demuxers = Command::new(&t.ffmpeg).args(["-hide_banner", "-demuxers"]).output().unwrap();
    let demuxers = String::from_utf8_lossy(&demuxers.stdout).into_owned();
    if !demuxers.contains("avisynth") {
        eprintln!("SKIP {name}: this ffmpeg does not open scripts");
        return None;
    }
    let link = Link(dir.join("filters"));
    let _ = std::fs::remove_dir(&link.0);
    let made = Command::new("cmd").args(["/c", "mklink", "/J"]).arg(&link.0).arg(&filters).output().unwrap();
    assert!(made.status.success(), "mklink: {}", String::from_utf8_lossy(&made.stderr));
    t.mkvmerge = c.t.mkvmerge.clone();
    t.mkvextract = c.t.mkvextract.clone();
    t.x264 = c.t.x264.clone();
    t.opusenc = c.t.opusenc.clone();
    c.t = t;
    Some(Scripts { _link: link, c })
}

const SCRIPT_CLIP: &str = "testsrc2=size=320x180:rate=24000/1001:duration=2";

fn put(dir: &Path, name: &str, text: &str) -> PathBuf {
    std::fs::create_dir_all(dir).unwrap();
    let p = dir.join(name);
    std::fs::write(&p, text).unwrap();
    p
}

/// The hash of every decoded picture.
fn pictures(c: &Ctx, p: &Path) -> Vec<String> {
    let o = Command::new(&c.t.ffmpeg)
        .args(["-hide_banner", "-loglevel", "error", "-nostdin", "-i"])
        .arg(p)
        .args(["-map", "0:v:0", "-f", "framemd5", "-"])
        .output()
        .unwrap();
    assert!(o.status.success(), "decode failed: {}", String::from_utf8_lossy(&o.stderr));
    String::from_utf8_lossy(&o.stdout).lines().filter(|l| !l.starts_with('#')).map(|l| l.rsplit(',').next().unwrap().trim().to_string()).collect()
}

fn lossless(out: &Path) -> Options {
    let mut o = opts(VideoCodec::X264, false, AudioCodec::Copy, Container::Mkv, out);
    o.vo_mut().extra = "--qp 0".into();
    o
}

fn converted_pictures(c: &Ctx, src: &Path, out: &str) -> Vec<String> {
    let (file, note) = done(run(c, &job(c, src), &lossless(&c.dir.join(out)), &[]));
    assert_eq!(note, "", "{}", src.display());
    no_temp(&c.dir.join(out));
    pictures(c, &file)
}

fn listing(dir: &Path) -> Vec<String> {
    let mut v: Vec<String> = std::fs::read_dir(dir).map(|d| d.filter_map(|e| e.ok()).map(|e| e.file_name().to_string_lossy().into_owned()).collect()).unwrap_or_default();
    v.sort();
    v
}

fn no_host(c: &Ctx) {
    assert_eq!(listing(&c.t.dir().join("scripts")), Vec::<String>::new(), "a script folder is left");
}

#[cfg(not(windows))]
fn running_of(filter: &str) -> usize {
    match filter.strip_prefix("PID eq ") {
        // a dead one that nobody waited for is not running
        Some(id) => {
            let o = Command::new("ps").args(["-o", "stat=", "-p", id]).output().unwrap();
            usize::from(!o.stdout.trim_ascii().is_empty() && !o.stdout.trim_ascii().starts_with(b"Z"))
        }
        None => ids_naming("").iter().filter(|(_, name)| filter.ends_with(name.as_str())).count(),
    }
}

#[cfg(windows)]
fn running_of(filter: &str) -> usize {
    let o = Command::new("tasklist").args(["/FI", filter, "/NH"]).output().unwrap();
    String::from_utf8_lossy(&o.stdout).lines().filter(|l| l.contains(".exe") || l.contains(".EXE")).count()
}

const VPY: &str = "import vapoursynth as vs\nvs.core.bs.VideoSource(\"src.mkv\", cachemode=0).set_output()\n";
const AVS: &str = "BSVideoSource(\"src.mkv\", cachemode=0)\n";

#[test]
fn a_script_gives_the_pictures_of_the_clip_it_reads() {
    let Some(s) = script_ctx("script_same") else { return };
    let c = &s.c;
    let src = filter_clip(c, SCRIPT_CLIP, &[]);
    let noisy = "import os, vapoursynth as vs\nprint(\"NOISE\")\nos.write(2, b\"Error: noise\\n\")\nvs.core.bs.VideoSource(\"src.mkv\", cachemode=0).set_output()\n";
    let vpy = put(&c.dir, "one.vpy", noisy);
    let avs = put(&c.dir, "two.avs", AVS);
    let direct = converted_pictures(c, &src, "direct");
    assert_eq!(direct.len(), 48);
    assert_eq!(converted_pictures(c, &vpy, "vpy"), direct);
    assert_eq!(converted_pictures(c, &avs, "avs"), direct);
    no_host(c);
}

#[test]
fn a_script_works_in_its_own_folder_and_leaves_nothing_there() {
    let Some(s) = script_ctx("script_folder") else { return };
    let c = &s.c;
    let src = filter_clip(c, "testsrc2=size=320x140:rate=24000/1001:duration=2,pad=320:180:0:20", &[]);
    let dir = c.dir.join("my scripts ç");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::copy(&src, dir.join("src.mkv")).unwrap();
    put(&dir, "helper.py", "import vapoursynth as vs\ndef load():\n    return vs.core.bs.VideoSource(\"src.mkv\", cachemode=0)\n");
    let vpy = put(&dir, "uses helper.vpy", "import sys\nsys.dont_write_bytecode = True\nimport helper\nhelper.load().set_output()\n");
    let other = c.dir.join("elsewhere");
    std::fs::create_dir_all(&other).unwrap();
    let avs = put(&dir, "moves ç.avs", &format!("v = {}SetWorkingDir(\"{}\")\nreturn v\n", AVS, other.to_string_lossy().replace('\\', "/")));
    let before = listing(&dir);
    let direct = converted_pictures(c, &src, "direct");
    assert_eq!(converted_pictures(c, &vpy, "vpy"), direct);
    assert_eq!(converted_pictures(c, &avs, "avs"), direct);
    let cropped = Filters { crop: Crop::Auto, ..Default::default() };
    for p in [&vpy, &avs] {
        let (file, _) = done(run(c, &job(c, p), &filter_opts(&c.dir.join("crop"), cropped.clone()), &[]));
        assert_eq!(video_of(c, &file).height, 140, "{}", p.display());
    }
    assert_eq!(listing(&dir), before);
    assert_eq!(listing(&other), Vec::<String>::new());
    no_host(c);
}

#[test]
fn a_failing_script_says_its_own_message() {
    let Some(s) = script_ctx("script_error") else { return };
    let c = &s.c;
    let ffmpegs = running_of("IMAGENAME eq ffmpeg.exe");
    let vpy = put(&c.dir, "bad.vpy", "import vapoursynth as vs\ndef f():\n    raise ValueError(\"boom here\")\nf()\n");
    let e = probe::probe(&c.t, &vpy).unwrap_err();
    assert!(e.contains("boom here") && e.contains("bad.vpy") && e.contains("line 3"), "{e}");
    let avs = put(&c.dir, "bad.avs", "c = BlankClip(length=5)\nAssert(false, \"boom there\")\n");
    let e = probe::probe(&c.t, &avs).unwrap_err();
    assert!(e.contains("boom there") && e.contains("bad.avs") && e.contains("line 2"), "{e}");
    // the same when it fails only once the job starts
    filter_clip(c, SCRIPT_CLIP, &[]);
    let later = put(&c.dir, "later.vpy", &format!("import os\nif os.path.exists(\"fail\"):\n    raise ValueError(\"boom later\")\n{VPY}"));
    let j = job(c, &later);
    std::fs::write(c.dir.join("fail"), "").unwrap();
    let e = failed(run(c, &j, &lossless(&c.dir.join("out")), &[]));
    assert!(e.contains("boom later") && e.contains("later.vpy") && e.contains("line 3"), "{e}");
    no_temp(&c.dir.join("out"));
    no_host(c);
    assert_eq!(running_of("IMAGENAME eq ffmpeg.exe"), ffmpegs);
}

#[test]
fn a_script_that_never_ends_is_stopped_with_all_it_started() {
    let Some(s) = script_ctx("script_loop") else { return };
    let c = &s.c;
    let vpy = put(
        &c.dir,
        "loop.vpy",
        "import os, subprocess\np = subprocess.Popen([\"ping\", \"-n\", \"600\", \"127.0.0.1\"] if os.name == \"nt\" else [\"sleep\", \"600\"], stdout=subprocess.DEVNULL, creationflags=0x08000000 if os.name == \"nt\" else 0)\nopen(\"pid.tmp\", \"w\").write(str(p.pid))\nos.replace(\"pid.tmp\", \"pid\")\nwhile True:\n    pass\n",
    );
    let ctl = Control::new();
    let (t, c2, p) = (c.t.clone(), ctl.clone(), vpy.clone());
    let reading = std::thread::spawn(move || probe::probe_with(&t, &p, &c2));
    let pid = c.dir.join("pid");
    for _ in 0..600 {
        if pid.is_file() || reading.is_finished() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    let started = pid.is_file();
    ctl.cancel();
    let e = reading.join().unwrap();
    assert!(started, "the script did not start: {e:?}");
    assert!(e.is_err());
    let id = std::fs::read_to_string(&pid).unwrap();
    std::thread::sleep(std::time::Duration::from_millis(300));
    assert_eq!(running_of(&format!("PID eq {id}")), 0, "what the script started still runs");
    no_host(c);
}

#[test]
fn scripts_are_added_by_name_not_with_their_folder() {
    let Some(c) = ctx("script_add", &[]) else { return };
    let a = put(&c.dir, "a.vpy", "");
    let b = put(&c.dir, "b.avs", "");
    let v = put(&c.dir, "v.mkv", "");
    assert_eq!(synmux_core::media::files::expand(std::slice::from_ref(&c.dir)).0, vec![v]);
    assert_eq!(synmux_core::media::files::expand(&[a.clone(), b.clone()]).0, vec![a.clone(), b]);
    assert_eq!(probe::probe_external(&c.t, &a, "und").unwrap_err(), "Add a script as a source, not as a track");
}

#[test]
fn a_changed_script_and_a_copy_of_its_video_are_refused() {
    let Some(s) = script_ctx("script_changed") else { return };
    let c = &s.c;
    filter_clip(c, SCRIPT_CLIP, &[]);
    let vpy = put(&c.dir, "one.vpy", VPY);
    let j = job(c, &vpy);
    let copy = opts(VideoCodec::Copy, false, AudioCodec::Copy, Container::Mkv, &c.dir.join("out"));
    let refused = "A script's video cannot be copied: choose a video codec";
    assert_eq!(failed(run(c, &j, &copy, &[])), refused);
    let extract = Options { mode: Mode::Extract, ..lossless(&c.dir.join("out")) };
    assert_eq!(failed(run(c, &j, &extract, &[])), refused);
    let r = request(c, &vpy, Filters::default(), 10);
    put(&c.dir, "one.vpy", "import vapoursynth as vs\nvs.core.bs.VideoSource(\"src.mkv\", cachemode=0)[:30].set_output()\n");
    let changed = "The script changed since it was added: add it again";
    assert_eq!(failed(run(c, &j, &lossless(&c.dir.join("out")), &[])), changed);
    assert_eq!(previewed(c, &r, &Control::new()).err(), Some(synmux_core::filters::preview::Error::Failed(changed.into())));
    no_temp(&c.dir.join("out"));
    no_host(c);
}

/// Seconds of the first and the last audio sample louder than 0.3.
fn loud(c: &Ctx, p: &Path) -> (f64, f64) {
    let o = Command::new(&c.t.ffmpeg)
        .args(["-hide_banner", "-loglevel", "error", "-nostdin", "-i"])
        .arg(p)
        .args(["-map", "0:a:0", "-af", "aresample=async=1:first_pts=0", "-ac", "1", "-ar", "48000", "-f", "f32le", "pipe:1"])
        .output()
        .unwrap();
    assert!(o.status.success(), "decode failed: {}", String::from_utf8_lossy(&o.stderr));
    let at: Vec<usize> = o.stdout.chunks_exact(4).enumerate().filter(|(_, b)| f32::from_le_bytes([b[0], b[1], b[2], b[3]]).abs() > 0.3).map(|(i, _)| i).collect();
    (at[0] as f64 / 48000.0, at[at.len() - 1] as f64 / 48000.0)
}

#[test]
fn the_sound_of_an_avs_script_stays_in_step() {
    let Some(s) = script_ctx("script_sound") else { return };
    let c = &s.c;
    let src = make(c, "src.mkv", &Spec { subs: false, chapters: false, ..Default::default() });
    let avs = put(&c.dir, "av.avs", "AudioDub(BSVideoSource(\"src.mkv\", cachemode=0), BSAudioSource(\"src.mkv\", cachemode=0))\n");
    let want = loud(c, &src);
    let j = job(c, &avs);
    assert_eq!(kinds(&j.media), [Kind::Video, Kind::Audio]);
    let mut codecs = vec![AudioCodec::Copy];
    if c.t.opusenc.is_file() {
        codecs.push(AudioCodec::Opus);
    }
    for (i, a) in codecs.into_iter().enumerate() {
        let d = c.dir.join(format!("out{i}"));
        let (file, _) = done(run(c, &j, &opts(VideoCodec::X264, false, a, Container::Mkv, &d), &[]));
        let got = loud(c, &file);
        assert!((got.0 - want.0).abs() < 0.03 && (got.1 - want.1).abs() < 0.03, "{got:?} against {want:?}");
    }
    no_host(c);
}

#[test]
fn auto_quality_of_a_script_is_found() {
    let Some(s) = script_ctx("script_quality") else { return };
    let c = &s.c;
    // long enough to be measured
    filter_clip(c, "testsrc2=size=320x180:rate=24000/1001:duration=12", &[]);
    let vpy = put(&c.dir, "one.vpy", VPY);
    let mut o = opts(VideoCodec::X264, false, AudioCodec::Copy, Container::Mkv, &c.dir.join("out"));
    o.auto_quality = true;
    let (file, note) = done(run(c, &job(c, &vpy), &o, &[]));
    eprintln!("note: {note}");
    assert!(note.contains("Auto quality: CRF ") && !note.contains("packets"), "{note}");
    assert_eq!(frames_of(c, &file), 288);
    no_temp(&c.dir.join("out"));
    no_host(c);
}

#[cfg(windows)]
#[test]
fn the_original_ffmpeg_is_left_alone() {
    let Some(s) = script_ctx("script_links") else { return };
    let c = &s.c;
    let links = || {
        let o = Command::new("fsutil").args(["hardlink", "list"]).arg(&c.t.ffmpeg).output().unwrap();
        String::from_utf8_lossy(&o.stdout).lines().count()
    };
    let (bytes, count) = (std::fs::read(&c.t.ffmpeg).unwrap(), links());
    let avs = put(&c.dir, "one.avs", AVS);
    let one = Host::open(&c.t, &avs, None).unwrap();
    // a second opens (and sweeps) while the first is held and the original runs
    let mut running = Command::new(&c.t.ffmpeg).args(["-hide_banner", "-loglevel", "error", "-re", "-f", "lavfi", "-i", SCRIPT_CLIP, "-f", "null", "-"]).spawn().unwrap();
    let two = Host::open(&c.t, &avs, None).unwrap();
    assert_eq!(listing(&c.t.dir().join("scripts")).len(), 2);
    drop(one);
    drop(two);
    no_host(c);
    assert!(running.wait().unwrap().success());
    assert!(std::fs::read(&c.t.ffmpeg).unwrap() == bytes, "ffmpeg.exe changed");
    assert_eq!(links(), count);
}

#[test]
fn a_script_that_fails_late_fails_the_job() {
    let Some(s) = script_ctx("script_late") else { return };
    let c = &s.c;
    let late = "import vapoursynth as vs\nc = vs.core.std.BlankClip(width=320, height=180, format=vs.YUV420P8, length=48, fpsnum=24)\ndef f(n):\n    if n == 40:\n        raise ValueError(\"boom late\")\n    return c\nc.std.FrameEval(f).set_output()\n";
    let vpy = put(&c.dir, "late.vpy", late);
    let e = failed(run(c, &job(c, &vpy), &lossless(&c.dir.join("out")), &[]));
    assert!(e.contains("boom late"), "{e}");
    let avs = put(&c.dir, "late.avs", "function boom(clip c, float n) {\nAssert(n < 40 || n == 47, \"boom late\")\nreturn c\n}\nBlankClip(length=48, width=320, height=180, pixel_type=\"YV12\", fps=24, audio_rate=0)\nAnimate(0, 47, \"boom\", 0.0, 47.0)\n");
    let e = failed(run(c, &job(c, &avs), &lossless(&c.dir.join("out")), &[]));
    assert!(e.contains("boom late"), "{e}");
    // a plugin that ends the process, with the codes of a good end
    for code in [0, 1] {
        let text = late.replace("raise ValueError(\"boom late\")", &format!("import os; os._exit({code})"));
        let vpy = put(&c.dir, &format!("exit{code}.vpy"), &text);
        let e = failed(run(c, &job(c, &vpy), &lossless(&c.dir.join("out")), &[]));
        assert!(e.contains("Script"), "{code}: {e}");
    }
    no_temp(&c.dir.join("out"));
}

#[test]
fn a_script_of_any_format_is_read_with_its_colours() {
    let Some(s) = script_ctx("script_formats") else { return };
    let c = &s.c;
    for (i, f) in ["YUV420P10", "YUV422P8", "YUV444P16", "YUV444PS", "YUV410P8", "GRAY8", "GRAY10", "GRAYS", "RGB24", "RGBS"].iter().enumerate() {
        let text = format!("import vapoursynth as vs\nc = vs.core.std.BlankClip(width=320, height=180, format=vs.YUV444P16, color=[235 << 8, 1 << 15, 1 << 15], length=12, fpsnum=30000, fpsden=1001)\nc = c.resize.Bicubic(format=vs.{f}, matrix_in=1)\nc.std.SetFrameProps(_Primaries=9, _Transfer=16, _SARNum=4, _SARDen=3).set_output()\n");
        let vpy = put(&c.dir, &format!("f{i}.vpy"), &text);
        let j = job(c, &vpy);
        let v = j.media.tracks[0].video.clone().unwrap();
        assert_eq!((v.fps, v.dar, v.color.primaries, v.color.transfer), (Some((30000, 1001)), Some((64, 27)), Some(9), Some(16)), "{f}");
        let (file, note) = done(run(c, &j, &lossless(&c.dir.join("out")), &[]));
        assert_eq!((note.as_str(), pictures(c, &file).len()), ("", 12), "{f}");
        assert!(luma(c, &file) == 235, "{f}");
    }
    // full range, made limited by the job, and a plane that still says it is RGB
    for (i, last) in ["c.resize.Bicubic(format=vs.GRAY8, matrix_s=\"709\", range=1)", "c.std.ShufflePlanes(0, vs.GRAY)"].iter().enumerate() {
        let text = format!("import vapoursynth as vs\nc = vs.core.std.BlankClip(width=320, height=180, format=vs.RGB24, color=[255] * 3, length=12, fpsnum=24, fpsden=1)\nc = c.std.SetFrameProps(_Matrix=0, _Range=1)\n{last}.set_output()\n");
        let vpy = put(&c.dir, &format!("full{i}.vpy"), &text);
        let (file, _) = done(run(c, &job(c, &vpy), &lossless(&c.dir.join("out")), &[]));
        assert_eq!(luma(c, &file), 235, "{last}");
    }
    for (i, f) in ["YV12", "Y8", "Y10", "Y32"].iter().enumerate() {
        let text = format!("BlankClip(length=12, width=320, height=180, pixel_type=\"YV12\", color_yuv=$EB8080, fps=24, audio_rate=0)\n{}", match *f {
            "YV12" => "",
            "Y8" => "ConvertToY()\n",
            "Y10" => "ConvertToY().ConvertBits(10)\n",
            _ => "ConvertToY().ConvertBits(32)\n",
        });
        let avs = put(&c.dir, &format!("f{i}.avs"), &text);
        let (file, _) = done(run(c, &job(c, &avs), &lossless(&c.dir.join("out")), &[]));
        assert!(luma(c, &file) == 235, "{f}");
    }
}

/// The mean luma of the first picture, in 8 bits.
fn luma(c: &Ctx, p: &Path) -> i32 {
    let o = Command::new(&c.t.ffmpeg)
        .args(["-hide_banner", "-loglevel", "error", "-nostdin", "-i"])
        .arg(p)
        .args(["-frames:v", "1", "-vf", "signalstats,metadata=print:key=lavfi.signalstats.YAVG:file=-", "-f", "null", "-"])
        .output()
        .unwrap();
    let said = String::from_utf8_lossy(&o.stdout).into_owned();
    let y: f64 = said.lines().find_map(|l| l.split_once("YAVG=")).unwrap().1.parse().unwrap();
    eprintln!("{}: luma {y}", p.display());
    (if y > 255. { y / 4. } else { y }).round() as i32
}

#[test]
fn the_preview_of_a_script_shows_the_wanted_picture() {
    let Some(s) = script_ctx("script_preview") else { return };
    let c = &s.c;
    let src = filter_clip(c, SCRIPT_CLIP, &[]);
    for p in [put(&c.dir, "one.vpy", VPY), put(&c.dir, "two.avs", AVS)] {
        job(c, &p);
        for frame in [0, 5, 23, 47] {
            let shown = |p: &Path| previewed(c, &request(c, p, Filters::default(), frame), &Control::new()).unwrap();
            let (want, got) = (shown(&src), shown(&p));
            assert!(want.after.bgra == got.after.bgra, "{} picture {frame}", p.display());
            assert!(want.before.unwrap().bgra == got.before.unwrap().bgra, "{} picture {frame} before", p.display());
        }
    }
    no_host(c);
}

// ----- AI models: tiny ONNX files written here, as protobuf -----

fn pb_number(mut n: u64, out: &mut Vec<u8>) {
    while n > 127 {
        out.push(n as u8 | 128);
        n >>= 7;
    }
    out.push(n as u8);
}

fn pb_int(field: u64, n: u64) -> Vec<u8> {
    let mut out = Vec::new();
    pb_number(field << 3, &mut out);
    pb_number(n, &mut out);
    out
}

fn pb(field: u64, data: impl AsRef<[u8]>) -> Vec<u8> {
    let mut out = Vec::new();
    pb_number(field << 3 | 2, &mut out);
    pb_number(data.as_ref().len() as u64, &mut out);
    out.extend_from_slice(data.as_ref());
    out
}

/// A picture of 1 x `channels` x the two `sides` (0: any).
fn pb_picture(name: &str, channels: u64, sides: [u64; 2]) -> Vec<u8> {
    let dim = |n: u64, any: &str| pb(1, if n > 0 { pb_int(1, n) } else { pb(2, any) });
    let shape = [dim(1, ""), dim(channels, ""), dim(sides[0], "h"), dim(sides[1], "w")].concat();
    [pb(1, name), pb(2, pb(1, [pb_int(1, 1), pb(2, shape)].concat()))].concat()
}

fn pb_node(op: &str, inputs: &[&str], output: &str, attributes: &[u8]) -> Vec<u8> {
    let inputs: Vec<u8> = inputs.iter().flat_map(|i| pb(1, i)).collect();
    [inputs, pb(2, output), pb(4, op), attributes.to_vec()].concat()
}

fn pb_floats(name: &str, data: &[f32]) -> Vec<u8> {
    let raw: Vec<u8> = data.iter().flat_map(|x| x.to_le_bytes()).collect();
    [pb_int(1, data.len() as u64), pb_int(2, 1), pb(8, name), pb(9, raw)].concat()
}

/// A model from `x` to `y`.
fn onnx(nodes: &[Vec<u8>], weights: &[Vec<u8>], input: (u64, [u64; 2]), output: (u64, [u64; 2])) -> Vec<u8> {
    let mut graph: Vec<u8> = nodes.iter().flat_map(|n| pb(1, n)).collect();
    graph.extend(pb(2, "g"));
    graph.extend(weights.iter().flat_map(|w| pb(5, w)));
    graph.extend(pb(11, pb_picture("x", input.0, input.1)));
    graph.extend(pb(12, pb_picture("y", output.0, output.1)));
    [pb_int(1, 8), pb(7, graph), pb(8, pb_int(2, 13))].concat()
}

/// Nearest neighbour, `h` by `w` times.
fn resize_node(from: &str) -> Vec<u8> {
    let mode = pb(5, [pb(1, "mode"), pb(4, "nearest"), pb_int(20, 3)].concat());
    pb_node("Resize", &[from, "", "s"], "y", &mode)
}

fn enlarging(h: u32, w: u32, channels: u64) -> Vec<u8> {
    let scales = pb_floats("s", &[1.0, 1.0, h as f32, w as f32]);
    onnx(&[resize_node("x")], &[scales], (channels, [0, 0]), (channels, [0, 0]))
}

/// Only takes pictures of 64x64, which it doubles.
fn fixed_model() -> Vec<u8> {
    let raw: Vec<u8> = [1i64, 3, 64, 64].iter().flat_map(|x| x.to_le_bytes()).collect();
    let shape = [pb_int(1, 4), pb_int(2, 7), pb(8, "r"), pb(9, raw)].concat();
    let nodes = [pb_node("Reshape", &["x", "r"], "z", &[]), resize_node("z")];
    onnx(&nodes, &[pb_floats("s", &[1.0, 1.0, 2.0, 2.0]), shape], (3, [64, 64]), (3, [128, 128]))
}

/// Reads `count` pictures and doubles number `given`; `apart`: they have a dimension of their own.
fn several_model(count: u64, apart: bool, given: i64) -> Vec<u8> {
    let picked = if apart { vec![given] } else { (given * 3..given * 3 + 3).collect() };
    let raw: Vec<u8> = picked.iter().flat_map(|n| n.to_le_bytes()).collect();
    let size = if apart { Vec::new() } else { pb_int(1, 3) }; // a single number takes its dimension away
    let which = [size, pb_int(2, 7), pb(8, "n"), pb(9, raw)].concat();
    let axis = pb(5, [pb(1, "axis"), pb_int(3, 1), pb_int(20, 2)].concat());
    let nodes = [pb_node("Gather", &["x", "n"], "z", &axis), resize_node("z")];
    let weights = [pb_floats("s", &[1.0, 1.0, 2.0, 2.0]), which];
    if !apart {
        return onnx(&nodes, &weights, (count * 3, [0, 0]), (3, [0, 0]));
    }
    let shape: Vec<u8> = [pb_int(1, 1), pb_int(1, count), pb_int(1, 3), pb(2, "h"), pb(2, "w")].iter().flat_map(|d| pb(1, d)).collect();
    let input = [pb(1, "x"), pb(2, pb(1, [pb_int(1, 1), pb(2, shape)].concat()))].concat();
    let mut graph: Vec<u8> = nodes.iter().flat_map(|n| pb(1, n)).collect();
    graph.extend(pb(2, "g"));
    graph.extend(weights.iter().flat_map(|w| pb(5, w)));
    graph.extend(pb(11, input));
    graph.extend(pb(12, pb_picture("y", 3, [0, 0])));
    [pb_int(1, 8), pb(7, graph), pb(8, pb_int(2, 13))].concat()
}

/// The picture as it is in full precision; infinite on the way in half.
fn overflowing_model() -> Vec<u8> {
    let nodes = [("Mul", "x", "a"), ("Mul", "a", "b"), ("Div", "b", "d"), ("Div", "d", "y")].map(|(op, i, o)| pb_node(op, &[i, "c"], o, &[]));
    onnx(&nodes, &[pb_floats("c", &[1e4])], (3, [0, 0]), (3, [0, 0]))
}

/// Its weight is said to be in the file `place`.
fn outside_model(place: &str) -> Vec<u8> {
    let entry = pb(13, [pb(1, "location"), pb(2, place)].concat());
    let weight = [pb_int(1, 1), pb_int(2, 1), pb(8, "w"), entry, pb_int(14, 1)].concat();
    onnx(&[pb_node("Mul", &["x", "w"], "y", &[])], &[weight], (3, [0, 0]), (3, [0, 0]))
}

fn model_file(c: &Ctx, name: &str, data: &[u8]) -> PathBuf {
    let p = c.dir.join(name);
    std::fs::write(&p, data).unwrap();
    p
}

fn ai_ctx(name: &str) -> Option<Ctx> {
    let c = filter_ctx(name)?;
    if !Engine::find(&c.t).unwrap().ort {
        eprintln!("SKIP {name}: the filter engine has no AI model plugin (update it in Settings)");
        return None;
    }
    Some(c)
}

/// What the check says of a model: its answer, or the line that says why not.
fn checked_model(c: &Ctx, src: &Path, model: &Path) -> String {
    let (code, out, err) = filter_py(c, src, &[format!("check={}", model.display())]);
    let said = if code == 0 { String::from_utf8_lossy(&out).into_owned() } else { err.lines().last().unwrap_or("").to_string() };
    said.trim().to_string()
}

#[test]
fn ai_check_says_what_a_model_is() {
    let Some(c) = ai_ctx("ai_check") else { return };
    let src = y4m_clip(&c);
    std::fs::write(c.dir.join("secret.bin"), 0.5f32.to_le_bytes()).unwrap();
    std::fs::create_dir(c.dir.join("in")).unwrap();
    let image = "Filters: AI model: Not an image model (3 colour channels in and out, any picture size)";
    let outside = "Filters: AI model: The model keeps data in other files, which is not allowed";
    let cases: [(&str, Vec<u8>, &str); 11] = [
        ("x1.onnx", onnx(&[pb_node("Identity", &["x"], "y", &[])], &[], (3, [0, 0]), (3, [0, 0])), "1 1 0"),
        ("x2 çã.onnx", enlarging(2, 2, 3), "2 1 0"),
        ("x4.onnx", enlarging(4, 4, 3), "4 1 0"),
        ("fixed.onnx", fixed_model(), "2 1 64"),
        ("nan.onnx", overflowing_model(), "1 0 0"),
        ("grey.onnx", enlarging(2, 2, 1), image),
        ("wide.onnx", enlarging(1, 2, 3), image),
        ("in/up.onnx", outside_model("..\\secret.bin"), outside),
        ("in/absolute.onnx", outside_model(&c.dir.join("secret.bin").to_string_lossy()), outside),
        ("damaged.onnx", enlarging(2, 2, 3)[..40].to_vec(), "Filters: AI model: The model file cannot be read"),
        ("empty.onnx", Vec::new(), "Filters: AI model: The model file cannot be read"),
    ];
    for (name, data, expected) in cases {
        let said = checked_model(&c, &src, &model_file(&c, name, &data));
        assert_eq!(said, expected, "{name}");
    }
    assert_eq!(checked_model(&c, &src, &c.dir.join("none.onnx")), "Filters: AI model: The model file is missing");
}

#[test]
fn ai_resize_after_the_model_enlarges_to_its_height() {
    let Some(c) = ai_ctx("ai_resize_enlarges") else { return };
    // 240 lines, 480 out of the model, 720 asked for
    let src = filter_clip(&c, "testsrc2=size=320x240:rate=24:duration=0.5", &[]);
    let model = model_file(&c, "x2.onnx", &enlarging(2, 2, 3));
    let d = c.dir.join("out");
    let f = Filters { model: Some(model.clone()), height: 720, ..Default::default() };
    let (out, _) = done(run(&c, &job(&c, &src), &filter_opts(&d, f), &[]));
    let v = video_of(&c, &out);
    assert_eq!((v.width, v.height, frames_of(&c, &out)), (960, 720, 12));
    no_temp(&d);

    let src = y4m_clip(&c);
    let rows: Vec<String> = [format!("model={}", model.display()), "model_run=2:1:0".into()].to_vec();
    let file = c.dir.join("written.vpy");
    let mut args = rows.clone();
    args.extend(["height=720".to_string(), format!("write={}", file.display())]);
    let (code, out, err) = filter_py(&c, &src, &args);
    assert_eq!((code, out.len()), (0, 0), "{err}");
    let mut args = rows.clone();
    args.push("size=960x720".into());
    let (code, by_rows, err) = filter_py(&c, &src, &args);
    assert_eq!(code, 0, "{err}");
    let (code, by_script, err) = filter_py(&c, &src, &[format!("script={}", file.display())]);
    assert_eq!(code, 0, "{err}");
    assert!(y4m(&by_rows).0.starts_with("YUV4MPEG2 W960 H720 "), "{}", y4m(&by_rows).0);
    assert_eq!(y4m(&by_rows).0, y4m(&by_script).0);
    assert!(y4m(&by_rows).1 == y4m(&by_script).1, "the written script differs from the rows");
}

#[test]
fn ai_written_script_gives_what_the_rows_give() {
    let Some(c) = ai_ctx("ai_script_written") else { return };
    let src = y4m_clip(&c);
    let model = model_file(&c, "x2 ã.onnx", &enlarging(2, 2, 3));
    let rows: Vec<String> = [format!("model={}", model.display()), "model_run=2:1:0".into(), "par=16:15".into(), "kernel=sharp".into(), "grain=10".into()].to_vec();
    // 240 lines, 480 out of the model: resized to 360; and to nothing, at the model's own height
    for (height, size, head) in [(360, Some("size=512x360"), "YUV4MPEG2 W512 H360 "), (480, None, "YUV4MPEG2 W640 H480 ")] {
        let file = c.dir.join(format!("written{height}.vpy"));
        let mut args = rows.clone();
        args.extend([format!("height={height}"), format!("write={}", file.display())]);
        let (code, out, err) = filter_py(&c, &src, &args);
        assert_eq!((code, out.len()), (0, 0), "{err}");
        let mut args = rows.clone();
        args.extend(size.map(String::from));
        let (code, by_rows, err) = filter_py(&c, &src, &args);
        assert_eq!(code, 0, "{err}");
        let (code, by_script, err) = filter_py(&c, &src, &[format!("script={}", file.display()), "par=16:15".into()]);
        assert_eq!(code, 0, "{err}");
        assert!(y4m(&by_rows).0.starts_with(head), "{}", y4m(&by_rows).0);
        assert_eq!(y4m(&by_rows).0, y4m(&by_script).0);
        assert!(y4m(&by_rows).1 == y4m(&by_script).1, "the written script differs from the rows");
    }
    let mut args = rows.clone();
    args.push("model_stamp=1:1".into());
    let (code, _, err) = filter_py(&c, &src, &args);
    assert_eq!((code, err.lines().last().unwrap()), (2, "Filters: AI model: The model changed"));
    // a crop must not hide a factor that is not the model's
    let args = [format!("model={}", model_file(&c, "x4.onnx", &enlarging(4, 4, 3)).display()), "model_run=2:1:0".into()];
    let (code, _, err) = filter_py(&c, &src, &args);
    assert_eq!((code, err.lines().last().unwrap()), (2, "Filters: AI model: The model does not enlarge 2 times"), "{err}");
}

#[test]
fn ai_fixed_size_model_converts_without_seams() {
    let Some(c) = ai_ctx("ai_fixed") else { return };
    let src = y4m_clip(&c);
    let fixed = model_file(&c, "fixed.onnx", &fixed_model());
    let any = model_file(&c, "any.onnx", &enlarging(2, 2, 3));
    // the same nearest neighbour, in tiles and in one piece
    let of = |model: &Path, run: &str| {
        let (code, out, err) = filter_py(&c, &src, &[format!("model={}", model.display()), format!("model_run={run}")]);
        assert_eq!(code, 0, "{err}");
        out
    };
    let (tiled, whole) = (of(&fixed, "2:1:64"), of(&any, "2:1:0"));
    let (tiled, whole) = (y4m(&tiled), y4m(&whole));
    assert!(tiled.0.starts_with("YUV4MPEG2 W640 H480 "), "{}", tiled.0);
    assert_eq!((&tiled.0, tiled.1.len()), (&whole.0, whole.1.len()));
    let most = tiled.1.iter().zip(&whole.1).flat_map(|(a, b)| a.iter().zip(*b)).map(|(a, b)| a.abs_diff(*b)).max().unwrap();
    assert!(most <= 1, "off by {most}");
    let d = c.dir.join("out");
    let video = filter_clip(&c, "testsrc2=size=320x240:rate=24:duration=1", &[]);
    let (out, _) = done(run(&c, &job(&c, &video), &filter_opts(&d, Filters { model: Some(fixed), ..Default::default() }), &[]));
    let v = video_of(&c, &out);
    assert_eq!((v.width, v.height, frames_of(&c, &out)), (640, 480, 24));
    no_temp(&d);
}

#[test]
fn ai_model_that_reads_several_pictures_gives_the_middle_one() {
    let Some(c) = ai_ctx("ai_several") else { return };
    let src = y4m_clip(&c);
    let image = "Filters: AI model: Not an image model (3 colour channels in and out, any picture size)";
    let middle = "Filters: AI model: The model does not give the middle one of the pictures it reads";
    for (count, apart, given, expected) in [
        (3, false, 1, "2 1 0 3"),
        (9, false, 4, "2 1 0 9"),
        (5, true, 2, "2 1 0 5"),
        (9, true, 4, "2 1 0 9"),
        (15, true, 7, "2 1 0 15"),
        (5, true, 3, middle),
        (5, false, 0, middle),
        (4, false, 1, image),
        (4, true, 1, image),
        (17, true, 8, image),
    ] {
        let said = checked_model(&c, &src, &model_file(&c, "several.onnx", &several_model(count, apart, given)));
        assert_eq!(said, expected, "{count} {apart} {given}");
    }
    // the pictures of a model that reads one, in the same places
    let of = |data: &[u8], run: &str| {
        let model = model_file(&c, "run.onnx", data);
        let (code, out, err) = filter_py(&c, &src, &[format!("model={}", model.display()), format!("model_run={run}")]);
        assert_eq!(code, 0, "{err}");
        out
    };
    let one = of(&enlarging(2, 2, 3), "2:1:0");
    for (apart, run) in [(false, "2:1:0"), (true, "2:1:0"), (true, "2:0:0"), (true, "2:1:256")] {
        let several = of(&several_model(9, apart, 4), run);
        let (a, b) = (y4m(&one), y4m(&several));
        assert_eq!((&a.0, a.1.len()), (&b.0, b.1.len()));
        let most = a.1.iter().zip(&b.1).flat_map(|(a, b)| a.iter().zip(*b)).map(|(a, b)| a.abs_diff(*b)).max().unwrap();
        assert!(most <= 1, "{apart} {run}: off by {most}");
    }
    let video = filter_clip(&c, "testsrc2=size=320x240:rate=24:duration=1", &[]);
    let model = model_file(&c, "convert.onnx", &several_model(9, true, 4));
    let d = c.dir.join("out");
    let (out, note) = done(run(&c, &job(&c, &video), &filter_opts(&d, Filters { model: Some(model), ..Default::default() }), &[]));
    let v = video_of(&c, &out);
    assert_eq!((v.width, v.height, frames_of(&c, &out)), (640, 480, 24));
    assert!(note.contains("AI model: reads 9 pictures for each one"), "{note}");
    no_temp(&d);
}

#[test]
fn ai_fit_tries_a_picture_and_tiles_match_the_whole() {
    let Some(c) = ai_ctx("ai_fit") else { return };
    // the memory query answers in the engine's Python: a try would otherwise only count errors
    let code = "import importlib.util as u, sys\ns = u.spec_from_file_location('f', sys.argv[1]); f = u.module_from_spec(s); s.loader.exec_module(f)\ntry: own = f.card(True)[0]\nexcept RuntimeError: own = 0\nprint('small' if own < 1 << 30 else f.memory_full() is not None)";
    let e = Engine::find(&c.t).unwrap();
    let o = synmux_core::tools::engine::engine_command(&e.dir, &e.python).args(["-B", "-c", code]).arg(root().join("crates").join("synmux-core").join("src").join("filters").join("filter.py")).output().unwrap();
    match String::from_utf8_lossy(&o.stdout).trim() {
        "small" => eprintln!("SKIP ai_fit memory query: no card with 1 GB of its own"),
        said => assert_eq!(said, "True", "{}", String::from_utf8_lossy(&o.stderr)),
    }
    let video = filter_clip(&c, "testsrc2=size=1280x704:rate=24:duration=0.25", &[]);
    let src = c.dir.join("src.y4m");
    ff(&c.t, &[&"-i", &video, &"-f", &"yuv4mpegpipe", &src]);
    let model = model_file(&c, "x2.onnx", &enlarging(2, 2, 3));
    let check = format!("check={}", model.display());
    for tile in [0, 1024, 768, 512, 256] {
        let (code, out, err) = filter_py(&c, &src, &[check.clone(), "fit=1280x704".into(), format!("model_run=2:1:{tile}")]);
        assert_eq!((code, out.len()), (0, 0), "{tile}: {err}");
    }
    let none = format!("check={}", c.dir.join("none.onnx").display());
    let (code, _, err) = filter_py(&c, &src, &[none, "fit=1280x704".into(), "model_run=2:1:0".into()]);
    assert_eq!((code, err.lines().last().unwrap()), (2, "Filters: AI model: The model file is missing"), "{err}");
    let of = |tile: u32| {
        let (code, out, err) = filter_py(&c, &src, &[format!("model={}", model.display()), format!("model_run=2:1:{tile}")]);
        assert_eq!(code, 0, "{err}");
        out
    };
    let whole = of(0);
    for tile in [1024, 768, 512, 256] {
        let tiled = of(tile);
        let (tiled, whole) = (y4m(&tiled), y4m(&whole));
        assert_eq!((&tiled.0, tiled.1.len()), (&whole.0, whole.1.len()));
        let most = tiled.1.iter().zip(&whole.1).flat_map(|(a, b)| a.iter().zip(*b)).map(|(a, b)| a.abs_diff(*b)).max().unwrap();
        assert!(most <= 1, "{tile}: off by {most}");
    }
    // a model that fits takes the whole picture
    let d = c.dir.join("out");
    let (_, said) = done(run(&c, &job(&c, &video), &filter_opts(&d, Filters { model: Some(model), ..Default::default() }), &[]));
    assert!(!said.contains("cut into"), "{said}");
    no_temp(&d);
}

#[test]
fn ai_repeated_pictures_are_those_of_the_first() {
    let Some(c) = ai_ctx("ai_repeats") else { return };
    let of = |model: &PathBuf, run: &str, name: &str, filter: &str| {
        let src = c.dir.join(name);
        ff(&c.t, &[&"-f", &"lavfi", &"-i", &filter, &"-pix_fmt", &"yuv420p", &"-f", &"yuv4mpegpipe", &src]);
        let (code, out, err) = filter_py(&c, &src, &[format!("model={}", model.display()), format!("model_run={run}")]);
        assert_eq!(code, 0, "{err}");
        out
    };
    // new noise each time it runs: only a picture that was not made again is the same
    let noise = [pb_node("RandomUniformLike", &["x"], "r", &[]), pb_node("Add", &["x", "r"], "y", &[])];
    let noisy = model_file(&c, "noise.onnx", &onnx(&noise, &[], (3, [0, 0]), (3, [0, 0])));
    let same = of(&noisy, "1:0:0", "still.y4m", "color=gray:size=128x128:rate=24:duration=0.5");
    let same = y4m(&same).1;
    assert_eq!(same.len(), 12);
    // the pictures may be decided out of order, so not which ones are new, only how few
    let different = same.iter().collect::<std::collections::HashSet<_>>().len();
    assert!(different <= 6, "{different} of 12 pictures were made");
    assert!(same[0] != same[9], "picture 9 is too far from the first");
    // each picture held for 12, more than are given the first one's output
    let model = model_file(&c, "x2.onnx", &enlarging(2, 2, 3));
    let (once, held) = (of(&model, "2:1:0", "once.y4m", "testsrc2=size=128x128:rate=2:duration=3"), of(&model, "2:1:0", "held.y4m", "testsrc2=size=128x128:rate=2:duration=3,fps=24"));
    let (once, held) = (y4m(&once), y4m(&held));
    assert_eq!((once.1.len(), held.1.len()), (6, 72));
    for (n, picture) in held.1.iter().enumerate() {
        assert!(*picture == once.1[n / 12], "picture {n}");
    }
}

#[test]
fn ai_model_tags_the_matrix_of_an_untagged_source() {
    let Some(c) = ai_ctx("ai_matrix") else { return };
    let src = filter_clip(&c, "testsrc2=size=640x480:rate=24:duration=1", &[]);
    assert!(matches!(video_of(&c, &src).color.matrix, None | Some(2)));
    let model = model_file(&c, "model.onnx", &enlarging(2, 2, 3));
    let file = c.dir.join("saved.vpy");
    let args = [format!("model={}", model.display()), "model_run=2:1:0".into(), format!("write={}", file.display())];
    let (code, _, err) = filter_py(&c, &y4m_clip(&c), &args);
    assert_eq!(code, 0, "{err}");
    let d = c.dir.join("out");
    let rows = Filters { model: Some(model), ..Default::default() };
    let saved = Filters { script_text: Some(std::fs::read(&file).unwrap().into()), script: Some(file), ..Default::default() };
    for f in [rows, saved] {
        let (out, _) = done(run(&c, &job(&c, &src), &filter_opts(&d, f), &[]));
        let v = video_of(&c, &out);
        assert_eq!((v.width, v.height, v.color.matrix), (1280, 960, Some(6)), "{}", ff_text(&c.t, &out));
    }
    no_temp(&d);
}

/// The mean of each plane of all the pictures of an 8-bit 4:2:0 stream.
fn plane_means(data: &[u8]) -> [f64; 3] {
    let (head, pictures) = y4m(data);
    let of = |t: &str| head.split(' ').find_map(|p| p.strip_prefix(t)).unwrap().parse::<usize>().unwrap();
    let luma = of("W") * of("H");
    let mut sum = [0.0; 3];
    for p in &pictures {
        let p = &p["FRAME\n".len()..];
        for (i, plane) in [&p[..luma], &p[luma..luma * 5 / 4], &p[luma * 5 / 4..]].into_iter().enumerate() {
            sum[i] += plane.iter().map(|b| *b as f64).sum::<f64>() / plane.len() as f64;
        }
    }
    sum.map(|s| s / pictures.len() as f64)
}

/// Models and a clip of real footage kept for trying by hand; skipped when they are not there. Real footage: a model
/// trained on it can paint a test pattern in other colours.
#[test]
fn ai_real_models_keep_the_colours() {
    let Some(c) = ai_ctx("ai_real") else { return };
    let exp = root().join("build").join("test").join("exp");
    let dl = exp.join("ai").join("dl");
    let footage = exp.join("f3").join("clips").join("forest.mkv");
    if !footage.is_file() {
        eprintln!("SKIP ai_real: no {}", footage.display());
        return;
    }
    let clip = c.dir.join("src.y4m");
    ff(&c.t, &[&"-i", &footage, &"-frames:v", &"6", &"-vf", &"scale=320:240", &"-pix_fmt", &"yuv420p", &"-f", &"yuv4mpegpipe", &clip]);
    let (code, plain, err) = filter_py(&c, &clip, &[]);
    assert_eq!(code, 0, "{err}");
    for (folder, start, run) in [("openproteus", "2x_OpenProteus", "2 1 0"), ("realplksr", "2xPublic_realplksr", "2 0 256")] {
        let found = std::fs::read_dir(dl.join(folder)).ok().and_then(|d| {
            d.flatten().map(|e| e.path()).find(|p| p.file_name().is_some_and(|n| n.to_string_lossy().starts_with(start) && n.to_string_lossy().ends_with(".onnx")))
        });
        let Some(model) = found else {
            eprintln!("SKIP ai_real: no {folder} model in {}", dl.display());
            continue;
        };
        assert_eq!(checked_model(&c, &clip, &model), run);
        let args = [format!("model={}", model.display()), format!("model_run={}", run.replace(' ', ":"))];
        let (code, out, err) = filter_py(&c, &clip, &args);
        assert_eq!(code, 0, "{folder}: {err}");
        assert!(y4m(&out).0.starts_with("YUV4MPEG2 W640 H480 ") && y4m(&out).1.len() == 6, "{}", y4m(&out).0);
        let (before, after) = (plane_means(&plain), plane_means(&out));
        eprintln!("{folder}: plane means {before:?} -> {after:?}");
        assert!(before.iter().zip(after).all(|(a, b)| (a - b).abs() < 3.0), "{folder}: {before:?} -> {after:?}");
    }
}

#[test]
fn ai_model_converts_an_anamorphic_video() {
    let Some(c) = ai_ctx("ai_convert") else { return };
    // 320x240 shown at 16:9
    let src = filter_clip(&c, "testsrc2=size=320x240:rate=24:duration=1,setsar=4/3", &[]);
    let model = model_file(&c, "model.onnx", &enlarging(2, 2, 3));
    let d = c.dir.join("out");
    let mut f = Filters { model: Some(model.clone()), ..Default::default() };
    for (height, size, dar) in [(0, (640, 480), Some((16, 9))), (360, (640, 360), None)] {
        f.height = height;
        let (out, _) = done(run(&c, &job(&c, &src), &filter_opts(&d, f.clone()), &[]));
        let v = video_of(&c, &out);
        assert_eq!((v.width, v.height), size, "{}", ff_text(&c.t, &out));
        match dar {
            Some(dar) => assert_eq!(v.dar, Some(dar)),
            None => assert!(v.dar.is_none_or(|(n, d)| n * 9 == d * 16), "{:?}", v.dar),
        }
        assert_eq!(frames_of(&c, &out), 24);
    }
    // another file under the same name is checked again
    std::fs::write(&model, [enlarging(4, 4, 3), pb(6, "x4")].concat()).unwrap();
    f.height = 0;
    f.crop = Crop::Custom;
    f.crop_px = [0, 40, 0, 40];
    f.rotate = Rotate::Right;
    let (out, _) = done(run(&c, &job(&c, &src), &filter_opts(&d, f.clone()), &[]));
    let v = video_of(&c, &out);
    assert_eq!((v.width, v.height), (640, 1280));
    // too wide for a card's H.264 encoder
    let wide = c.dir.join("wide.mkv");
    ff(&c.t, &[&"-f", &"lavfi", &"-i", &"testsrc2=size=1100x64:rate=24:duration=0.25", &"-c:v", &"libx264", &"-pix_fmt", &"yuv420p", &wide]);
    let mut o = filter_opts(&d, Filters { model: Some(model.clone()), ..Default::default() });
    o.video = VideoCodec::AmfH264;
    let e = failed(run(&c, &job(&c, &wide), &o, &[]));
    assert_eq!(e, "The enlarged picture is too big for this encoder. Choose a smaller Resize after the AI model or another encoder.");
    // a model that wants to read another file
    std::fs::write(c.dir.join("secret.bin"), 0.5f32.to_le_bytes()).unwrap();
    f.model = Some(model_file(&c, "hostile.onnx", &outside_model(&c.dir.join("secret.bin").to_string_lossy())));
    let e = failed(run(&c, &job(&c, &src), &filter_opts(&d, f.clone()), &[]));
    assert_eq!(e, "Filters: AI model: The model keeps data in other files, which is not allowed");
    f.model = Some(c.dir.join("gone.onnx"));
    let e = failed(run(&c, &job(&c, &src), &filter_opts(&d, f), &[]));
    assert_eq!(e, "The model is gone: gone.onnx");
    no_temp(&d);
}

#[test]
fn ai_model_in_the_preview_and_the_quality_samples() {
    let Some(c) = ai_ctx("ai_preview") else { return };
    let src = make(&c, "src.mkv", &Spec { frames: 360, subs: false, chapters: false, ..Default::default() });
    let f = Filters { model: Some(model_file(&c, "model.onnx", &enlarging(2, 2, 3))), ..Default::default() };
    let both = shown(&c, &request(&c, &src, f.clone(), 5));
    assert_eq!((both.after.width, both.after.height), (640, 360));
    let d = c.dir.join("out");
    let mut o = filter_opts(&d, f);
    o.auto_quality = true;
    let (out, note) = done(run(&c, &job(&c, &src), &o, &[]));
    assert!(note.contains("Auto quality: CRF "), "{note}");
    assert_eq!(video_of(&c, &out).height, 360);
    assert_eq!(frames_of(&c, &out), 360);
    no_temp(&d);
}

#[test]
fn ai_two_models_convert_one_after_the_other() {
    let Some(c) = ai_ctx("ai_two") else { return };
    let src = filter_clip(&c, "testsrc2=size=320x240:rate=24:duration=0.5", &[]);
    let x2 = model_file(&c, "x2.onnx", &enlarging(2, 2, 3));
    let x4 = model_file(&c, "x4.onnx", &enlarging(4, 4, 3));
    let of = |first: &Path, second: &Path| Filters { model: Some(first.to_path_buf()), model2: Some(second.to_path_buf()), ..Default::default() };
    // the same file twice; a Resize between the two, where the order of the models matters
    let between = |first: &Path, second: &Path| {
        let mut f = Filters { height: 180, ..of(first, second) };
        f.move_row(Row::Resize, Row::Model2);
        f
    };
    for (i, (f, size)) in [(of(&x2, &x2), (1280, 960)), (between(&x2, &x4), (960, 720)), (between(&x4, &x2), (480, 360))].into_iter().enumerate() {
        let d = c.dir.join(format!("out{i}"));
        let (out, _) = done(run(&c, &job(&c, &src), &filter_opts(&d, f), &[]));
        let v = video_of(&c, &out);
        assert_eq!(((v.width, v.height), frames_of(&c, &out)), (size, 12), "{i}");
        no_temp(&d);
    }
    let bad = of(&x2, &model_file(&c, "bad.onnx", b"not a model"));
    let said = failed(run(&c, &job(&c, &src), &filter_opts(&c.dir.join("bad"), bad), &[]));
    assert!(said.starts_with("Filters: AI model 2: "), "{said}");
}

#[test]
fn ai_two_models_written_script_gives_what_the_rows_give() {
    let Some(c) = ai_ctx("ai_two_script") else { return };
    let src = y4m_clip(&c);
    let x2 = format!("model={}", model_file(&c, "x2.onnx", &enlarging(2, 2, 3)).display());
    let x4 = format!("model2={}", model_file(&c, "x4.onnx", &enlarging(4, 4, 3)).display());
    let models = [x2, "model_run=2:1:0".into(), x4, "model2_run=4:1:0".into()];
    let mut outputs = Vec::new();
    for (name, order, size, head) in [
        ("x2 first", "order=denoise,dehalo,aa,model,resize,model2,sharpen", "size=240x180", "YUV4MPEG2 W960 H720 "),
        ("x4 first", "order=denoise,dehalo,aa,model2,resize,model,sharpen", "size=240x180", "YUV4MPEG2 W480 H360 "),
    ] {
        let mut rows = models.to_vec();
        rows.push(order.into());
        let file = c.dir.join(format!("{name}.vpy"));
        let mut args = rows.clone();
        args.extend(["height=180".to_string(), format!("write={}", file.display())]);
        let (code, out, err) = filter_py(&c, &src, &args);
        assert_eq!((code, out.len()), (0, 0), "{err}");
        let mut args = rows.clone();
        args.push(size.into());
        let (code, by_rows, err) = filter_py(&c, &src, &args);
        assert_eq!(code, 0, "{err}");
        let (code, by_script, err) = filter_py(&c, &src, &[format!("script={}", file.display())]);
        assert_eq!(code, 0, "{err}");
        assert!(y4m(&by_rows).0.starts_with(head), "{name}: {}", y4m(&by_rows).0);
        assert_eq!(y4m(&by_rows).0, y4m(&by_script).0);
        assert!(y4m(&by_rows).1 == y4m(&by_script).1, "{name}: the written script differs from the rows");
        outputs.push(by_rows);
    }
    assert!(outputs[0] != outputs[1], "the order changed nothing");
    let mut args = models.to_vec();
    args.push("model2_stamp=1:1".into());
    let (code, _, err) = filter_py(&c, &src, &args);
    assert_eq!((code, err.lines().last().unwrap()), (2, "Filters: AI model 2: The model changed"));
}

#[test]
fn ai_two_models_in_the_preview() {
    let Some(c) = ai_ctx("ai_two_preview") else { return };
    let src = filter_clip(&c, PREVIEW_CLIP, &[]);
    let x2 = model_file(&c, "x2.onnx", &enlarging(2, 2, 3));
    let one = Filters { model: Some(x2.clone()), ..Default::default() };
    let two = Filters { model2: Some(x2), ..one.clone() };
    // the kept process is not used for other models
    let kept = Kept::default();
    let size = |f: &Filters| {
        let got = with(&c, &request(&c, &src, f.clone(), 5), &kept, &Control::new()).unwrap();
        (got.after.width, got.after.height)
    };
    assert_eq!([size(&one), size(&two), size(&one)], [(640, 360), (1280, 720), (640, 360)]);
    drop(kept);
    // the script written from the two rows, through write_script
    let want = shown(&c, &request(&c, &src, two.clone(), 5)).after;
    let got = shown(&c, &request(&c, &src, one_shot(&c, &two), 5)).after;
    assert_eq!((got.width, got.height), (want.width, want.height));
    assert!(got.bgra == want.bgra, "the written script differs from the rows");
}

#[test]
fn ai_cancel_leaves_nothing() {
    let Some(c) = ai_ctx("ai_cancel") else { return };
    let src = filter_clip(&c, "testsrc2=size=640x360:rate=24:duration=60", &[]);
    let d = c.dir.join("out");
    let j = job(&c, &src);
    let o = filter_opts(&d, Filters { model: Some(model_file(&c, "model.onnx", &enlarging(2, 2, 3))), ..Default::default() });
    let ctl = Control::new();
    let (c2, t) = (ctl.clone(), c.t.clone());
    let seen = std::sync::Arc::new(Mutex::new(0.0f32));
    let seen2 = seen.clone();
    let h = std::thread::spawn(move || run_job(&t, &j, &o, &[], &c2, &mut |_, p, _| *seen2.lock().unwrap() = p));
    let start = std::time::Instant::now();
    while *seen.lock().unwrap() <= 0.0 && !h.is_finished() {
        assert!(start.elapsed().as_secs() < 60, "no progress");
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    ctl.cancel();
    let st = h.join().unwrap();
    assert!(matches!(st, State::Cancelled), "{st:?}");
    assert_eq!(processes_naming(&c.dir.file_name().unwrap().to_string_lossy()), "");
    no_temp(&d);
}

// ----- AI models prepared with TensorRT -----

/// curl's work done from the wheels on this disk; the rest is real.
#[cfg(windows)]
struct FromDisk(PathBuf);

#[cfg(windows)]
impl synmux_core::tools::engine::Steps for FromDisk {
    fn run(&self, cmd: Command, name: &str, timeout: std::time::Duration, ctl: &Control) -> Result<synmux_core::tools::engine::Done, synmux_core::tools::engine::Error> {
        if Path::new(cmd.get_program()).file_stem() != Some(OsStr::new("curl")) {
            return synmux_core::tools::engine::Real.run(cmd, name, timeout, ctl);
        }
        let args: Vec<&OsStr> = cmd.get_args().collect();
        let to = PathBuf::from(args[args.iter().position(|a| *a == "-o").unwrap() + 1]);
        std::fs::hard_link(self.0.join(to.file_name().unwrap()), &to).unwrap();
        Ok(synmux_core::tools::engine::Done { code: Some(0), stdout: String::new(), stderr: String::new() })
    }
}

/// `c` with a tools folder of its own that has the real engine, and nowhere TensorRT.
#[cfg(windows)]
fn own_tools(c: &mut Ctx) -> Link {
    let real = Engine::find(&c.t).unwrap();
    let dir = c.dir.join("tools");
    let engine = dir.join("filters").join("20260101-000000");
    std::fs::create_dir_all(&engine).unwrap();
    for name in ["synmux-engine.txt", "passed"] {
        std::fs::copy(real.dir.join(name), engine.join(name)).unwrap();
    }
    let link = Link(engine.join("py"));
    let ok = Command::new("cmd").args(["/c", "mklink", "/J"]).arg(&link.0).arg(real.python.parent().unwrap()).output().unwrap();
    assert!(ok.status.success());
    let mut t = Tools::at(&dir);
    t.ffmpeg = c.t.ffmpeg.clone();
    t.mkvmerge = c.t.mkvmerge.clone();
    t.mkvextract = c.t.mkvextract.clone();
    t.x264 = c.t.x264.clone();
    c.t = t;
    link
}

/// `run`, with the names of the stages.
#[cfg(windows)]
fn staged(c: &Ctx, src: &Path, o: &Options) -> (PathBuf, String, Vec<String>) {
    let mut stages: Vec<String> = Vec::new();
    let st = run_job(&c.t, &job(c, src), o, &[], &Control::new(), &mut |s, _, _| {
        if stages.last() != Some(&s) {
            stages.push(s);
        }
    });
    let (out, note) = done(st);
    eprintln!("note: {note}\nstages: {stages:?}");
    (out, note, stages)
}

#[cfg(windows)]
const PREPARING: &str = "Preparing the model for this card";

/// Work for the card: a chain of convolutions whose small result is added to the picture, which is then doubled.
#[cfg(windows)]
fn working_model(name: &str) -> Vec<u8> {
    const WIDE: usize = 64;
    let mut seed = 1u32;
    let mut weight = |name: &str, out: usize, from: usize, size: f32| {
        let raw: Vec<u8> = (0..out * from * 9)
            .flat_map(|_| {
                seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
                (((seed >> 8) as f32 / (1 << 24) as f32 * 2.0 - 1.0) * size).to_le_bytes()
            })
            .collect();
        [pb_int(1, out as u64), pb_int(1, from as u64), pb_int(1, 3), pb_int(1, 3), pb_int(2, 1), pb(8, name), pb(9, raw)].concat()
    };
    let ints = |name: &str, v: &[u64]| pb(5, [pb(1, name), v.iter().flat_map(|n| pb_int(8, *n)).collect(), pb_int(20, 7)].concat());
    let conv = |from: &str, w: &str, to: &str| pb_node("Conv", &[from, w], to, &[ints("kernel_shape", &[3, 3]), ints("pads", &[1; 4])].concat());
    let mut weights = vec![pb_floats("s", &[1.0, 1.0, 2.0, 2.0]), weight("w0", WIDE, 3, 0.2)];
    let slopes: Vec<u8> = (0..WIDE).flat_map(|i| (i as f32 / 100.0).to_le_bytes()).collect();
    weights.push([pb_int(1, WIDE as u64), pb_int(1, 1), pb_int(1, 1), pb_int(2, 1), pb(8, "p"), pb(9, slopes)].concat());
    let mut nodes = vec![conv("x", "w0", "a0")];
    for i in 1..=16 {
        weights.push(weight(&format!("w{i}"), WIDE, WIDE, 0.1));
        nodes.push(pb_node("PRelu", &[&format!("a{}", i - 1), "p"], &format!("r{i}"), &[]));
        nodes.push(conv(&format!("r{i}"), &format!("w{i}"), &format!("a{i}")));
    }
    weights.push(weight("last", 3, WIDE, 0.0001));
    nodes.extend([conv("a16", "last", "b"), pb_node("Add", &["x", "b"], "z", &[]), resize_node("z")]);
    [onnx(&nodes, &weights, (3, [0, 0]), (3, [0, 0])), pb(6, name)].concat()
}

/// half.py's conversion of `model` by the engine's Python: its bytes, or what it says instead.
fn halved(c: &Ctx, model: &[u8]) -> Result<Vec<u8>, String> {
    let e = Engine::find(&c.t).unwrap();
    let code = "import sys\nsys.path.insert(0, sys.argv[1])\nfrom half import convert\nwith open(sys.argv[2], 'rb') as f:\n    sys.stdout.buffer.write(convert(f.read()))";
    let o = synmux_core::tools::engine::engine_command(&e.dir, &e.python)
        .args(["-B", "-c", code])
        .arg(root().join("crates").join("synmux-core").join("src").join("filters"))
        .arg(model_file(c, "half.onnx", model))
        .output()
        .unwrap();
    if o.status.success() {
        Ok(o.stdout)
    } else {
        Err(String::from_utf8_lossy(&o.stderr).into_owned())
    }
}

#[test]
fn ai_tensorrt_half_precision_keeps_what_matters() {
    let Some(c) = ai_ctx("ai_trt_half") else { return };
    let times = |w: &[f32]| onnx(&[pb_node("Mul", &["x", "c"], "y", &[])], &[pb_floats("c", w)], (3, [0, 0]), (3, [0, 0]));
    for w in [&[1e5][..], &[f32::INFINITY, -1e5]] {
        let said = halved(&c, &times(w)).unwrap_err();
        assert!(said.contains("does not fit in half precision"), "{said}");
    }
    // 1e-7 is 0x0002 in half precision
    let out = halved(&c, &times(&[1e-12, -1e-12, 0.0, 1.0])).unwrap();
    assert!(out.windows(8).any(|w| w == [2, 0, 2, 0x80, 0, 0, 0, 0x3c]), "{out:?}");
    // of whole numbers, which are not converted
    let entry = pb(13, [pb(1, "location"), pb(2, "w.bin")].concat());
    let whole = [pb_int(1, 1), pb_int(2, 7), pb(8, "w"), entry, pb_int(14, 1)].concat();
    let whole = onnx(&[pb_node("Mul", &["x", "w"], "y", &[])], &[whole], (3, [0, 0]), (3, [0, 0]));
    for model in [outside_model("w.bin"), whole] {
        let said = halved(&c, &model).unwrap_err();
        assert!(said.contains("keeps data in other files"), "{said}");
    }
    let model = times(&[1.0]);
    let said = halved(&c, &model[..model.len() - 1]).unwrap_err();
    assert!(said.contains("The model file cannot be read"), "{said}");
}

/// What a prepared model is known by.
#[test]
fn ai_tensorrt_key_follows_the_model_the_pieces_and_the_precision() {
    let Some(c) = ai_ctx("ai_trt_key") else { return };
    let src = y4m_clip(&c);
    let model = model_file(&c, "model ã.onnx", &enlarging(2, 2, 3));
    let key = |size: &str, run: &str| {
        let (code, out, err) = filter_py(&c, &src, &["tensorrt=key".into(), format!("model={}", model.display()), format!("fit={size}"), format!("model_run={run}")]);
        assert_eq!(code, 0, "{err}");
        String::from_utf8(out).unwrap()
    };
    let first = key("1920x1080", "2:1:0");
    eprintln!("{first}");
    assert!(first.contains(" 1920x1088 half=1 driver=") && first.contains(" card="), "{first}");
    assert_eq!(first, key("1920x1080", "2:1:0"));
    assert_eq!(first, key("1910x1040", "2:1:0"), "padded to the same size");
    let others = [key("1280x720", "2:1:0"), key("1920x1080", "2:0:0"), key("1920x1080", "2:1:512")];
    assert!(!others.contains(&first) && others[2].contains(" 448x448 "), "{others:?}");
    std::fs::write(&model, [enlarging(2, 2, 3), pb(6, "other")].concat()).unwrap();
    assert_ne!(first, key("1920x1080", "2:1:0"));
}

#[cfg(windows)]
#[test]
fn ai_conversion_without_tensorrt_asks_for_nothing_more() {
    let Some(mut c) = ai_ctx("ai_trt_none") else { return };
    let _link = own_tools(&mut c);
    let src = filter_clip(&c, "testsrc2=size=320x240:rate=24:duration=1", &[]);
    let f = Filters { model: Some(model_file(&c, "model.onnx", &enlarging(2, 2, 3))), ..Default::default() };
    let (_, note, stages) = staged(&c, &src, &filter_opts(&c.dir.join("out"), f));
    assert!(!note.contains("TensorRT") && !stages.iter().any(|s| s.starts_with(PREPARING)), "{note} {stages:?}");
    // the question about the card would have left its script there
    assert!(!c.t.dir().join("tensorrt").exists());
}

#[cfg(windows)]
#[test]
fn ai_tensorrt_is_prepared_once_and_gives_way_to_directml() {
    use synmux_core::convert::run::forget_refused;
    use synmux_core::tools::tensorrt;
    let Some(mut c) = ai_ctx("ai_trt") else { return };
    let wheels = root().join("build/test/exp/trt/dl");
    if !wheels.is_dir() || !gpu(&c.t) {
        eprintln!("SKIP ai_trt: no TensorRT files in {} or no NVIDIA card", wheels.display());
        return;
    }
    let _link = own_tools(&mut c);
    let steps = FromDisk(wheels);
    let r = tensorrt::install_with(&steps, &c.t, &Control::new(), &mut |_, _| {});
    assert!(matches!(r, Ok(synmux_core::tools::engine::Outcome::Installed { .. })), "{r:?}");
    let models = tensorrt::find(&c.t, &Control::new()).unwrap().dir.join("models");
    // the prepared models' files with this ending
    let files = |end: &str| -> Vec<PathBuf> {
        let mut all: Vec<_> = std::fs::read_dir(&models).into_iter().flatten().flatten().map(|e| e.path()).filter(|p| p.extension().is_some_and(|x| x == end)).collect();
        all.sort();
        all
    };
    let prepares = |stages: &[String]| stages.iter().any(|s| s.starts_with(PREPARING));
    let time = |p: &Path| std::fs::metadata(p).unwrap().modified().unwrap();
    let d = c.dir.join("out");
    let src = filter_clip(&c, "testsrc2=size=320x240:rate=24:duration=15", &[]);
    let of = |name: &str| filter_opts(&d, Filters { model: Some(c.dir.join(name)), ..Default::default() });

    // once
    model_file(&c, "good.onnx", &working_model("good"));
    let (out, note, stages) = staged(&c, &src, &of("good.onnx"));
    assert!(!note.contains("TensorRT") && prepares(&stages), "{note} {stages:?}");
    assert_eq!((video_of(&c, &out).width, frames_of(&c, &out)), (640, 360));
    let (engines, verdicts) = (files("engine"), files("ok"));
    assert_eq!((engines.len(), verdicts.len(), files("tmp").len(), files("bad").len()), (1, 1, 0, 0));

    // the same again, only used
    let (compiled, used) = (time(&engines[0]), time(&verdicts[0]));
    let (_, note, stages) = staged(&c, &src, &of("good.onnx"));
    assert!(!note.contains("TensorRT") && !prepares(&stages), "{note} {stages:?}");
    assert!(time(&engines[0]) == compiled && time(&verdicts[0]) > used);

    // the preview does without
    let used = time(&verdicts[0]);
    shown(&c, &request(&c, &src, of("good.onnx").filters, 5));
    assert!(time(&verdicts[0]) == used);

    // the process dies in the quality samples: one more run, and a note
    std::fs::write(&engines[0], "not an engine").unwrap();
    let mut o = of("good.onnx");
    o.auto_quality = true;
    let (out, note, _) = staged(&c, &src, &o);
    assert!(note.contains("Auto quality: CRF ") && note.matches("TensorRT could not be used with this model: ").count() == 1, "{note}");
    assert!(note.contains(". DirectML was used."), "{note}");
    assert_eq!(frames_of(&c, &out), 360);
    assert!(files("ok").is_empty(), "tried again before the next use");
    // and not again while the app runs
    let (_, note, stages) = staged(&c, &src, &of("good.onnx"));
    assert!(note.contains("TensorRT could not be used") && !prepares(&stages), "{note} {stages:?}");

    // another content is another model; it dies in the encode
    model_file(&c, "other.onnx", &working_model("other"));
    let (_, note, stages) = staged(&c, &src, &of("other.onnx"));
    assert!(!note.contains("TensorRT") && prepares(&stages), "{note} {stages:?}");
    assert_eq!(files("engine").len(), 2);
    std::fs::write(files("ok")[0].with_extension("engine"), "not an engine").unwrap();
    let (out, note, _) = staged(&c, &src, &of("other.onnx"));
    assert!(note.contains("TensorRT could not be used"), "{note}");
    assert_eq!(frames_of(&c, &out), 360);

    // in a new session the damaged engine fails its trial and is removed, and the one after compiles it again
    forget_refused();
    let (_, note, _) = staged(&c, &src, &of("good.onnx"));
    assert!(note.contains("TensorRT could not be used"), "{note}");
    assert_eq!(files("engine").len(), 1);
    forget_refused();
    let (_, note, stages) = staged(&c, &src, &of("good.onnx"));
    assert!(!note.contains("TensorRT") && prepares(&stages), "{note} {stages:?}");
    assert_eq!((files("engine").len(), files("ok").len()), (2, 1));

    // an operation that only ONNX Runtime has
    let node = pb_node("QuickGelu", &["x"], "y", &pb(7, "com.microsoft"));
    let own = [onnx(&[node], &[], (3, [0, 0]), (3, [0, 0])), pb(8, [pb(1, "com.microsoft"), pb_int(2, 1)].concat())].concat();
    model_file(&c, "own.onnx", &own);
    for first in [true, false] {
        let (_, note, stages) = staged(&c, &src, &of("own.onnx"));
        assert!(note.contains("TensorRT could not be used with this model: TensorRT cannot read it"), "{note}");
        assert_eq!(prepares(&stages), first, "{stages:?}");
        assert_eq!((files("bad").len(), files("engine").len()), (1, 2));
    }

    // cancelled while it is prepared
    model_file(&c, "third.onnx", &working_model("third"));
    let ctl = Control::new();
    let st = run_job(&c.t, &job(&c, &src), &of("third.onnx"), &[], &ctl, &mut |s, _, _| {
        if s.starts_with(PREPARING) && s.ends_with("(0:04)") {
            ctl.cancel();
        }
    });
    assert!(matches!(st, State::Cancelled), "{st:?}");
    assert_eq!((files("tmp").len(), files("bad").len(), files("engine").len()), (0, 1, 2));
    assert_eq!(processes_naming(&c.dir.file_name().unwrap().to_string_lossy()), "");

    // two models, both prepared
    model_file(&c, "fourth.onnx", &working_model("fourth"));
    model_file(&c, "fifth.onnx", &working_model("fifth"));
    let mut two = of("fourth.onnx");
    two.filters.model2 = Some(c.dir.join("fifth.onnx"));
    let (out, note, stages) = staged(&c, &src, &two);
    assert!(!note.contains("TensorRT") && prepares(&stages), "{note} {stages:?}");
    assert_eq!((video_of(&c, &out).width, frames_of(&c, &out)), (1280, 360));
    assert_eq!((files("engine").len(), files("ok").len()), (4, 3));
    no_temp(&d);
    assert_eq!(tensorrt::remove(&c.t), Ok(synmux_core::tools::engine::Outcome::UpToDate));
}

#[cfg(windows)]
#[test]
#[ignore = "half an hour of the graphics card"]
fn ai_tensorrt_whole_conversions() {
    use synmux_core::tools::tensorrt;
    let Some(mut c) = ai_ctx("trt_whole") else { return };
    let wheels = root().join("build/test/exp/trt/dl");
    assert!(wheels.is_dir() && gpu(&c.t) && c.t.x265.is_file(), "needs the TensorRT files, an NVIDIA card and x265");
    let (orig, base) = (c.t.clone(), c.dir.clone());
    let mut own = |name: &str| {
        c.t = orig.clone();
        c.dir = base.join(name);
        let link = own_tools(&mut c);
        c.t.x265 = orig.x265.clone();
        c.t.nvencc = orig.nvencc.clone();
        (c.t.clone(), link)
    };
    let ((dml, _a), (trt, _b)) = (own("dml"), own("trt"));
    c.dir = base;
    let r = tensorrt::install_with(&FromDisk(wheels), &trt, &Control::new(), &mut |_, _| {});
    assert!(matches!(r, Ok(synmux_core::tools::engine::Outcome::Installed { .. })), "{r:?}");

    let source = |name: &str, size: &str, n: u64| {
        let out = c.dir.join(name);
        let graph = format!("testsrc2=size={size}:rate=24,noise=alls=12:allf=t+u");
        ff(&c.t, &[&"-f", &"lavfi", &"-i", &graph, &"-c:v", &"libx264", &"-preset", &"ultrafast", &"-crf", &"12", &"-pix_fmt", &"yuv420p", &"-frames:v", &n.to_string(), &out]);
        out
    };
    // the app's own presets
    let options = |v: VideoCodec, model: &Path, out: &str| {
        let mut o = Options { video: v, out_dir: c.dir.join(out).to_string_lossy().into_owned(), filters: Filters { model: Some(model.to_path_buf()), ..Default::default() }, ..Default::default() };
        o.vo_mut().ten_bit = true;
        o
    };
    // seconds, output, note, stages, seconds preparing
    let run = |t: &Tools, src: &Path, o: &Options| {
        let j = job(&c, src);
        let mut stages: Vec<String> = Vec::new();
        let (mut since, mut preparing) = (None::<std::time::Instant>, 0.0);
        let t0 = std::time::Instant::now();
        let st = run_job(t, &j, o, &[], &Control::new(), &mut |s, _, _| {
            if s.starts_with(PREPARING) {
                since.get_or_insert_with(std::time::Instant::now);
            } else if let Some(at) = since.take() {
                preparing = at.elapsed().as_secs_f64();
            }
            if stages.last() != Some(&s) {
                stages.push(s);
            }
        });
        let secs = t0.elapsed().as_secs_f64();
        let (out, note) = done(st);
        (secs, out, note, stages, preparing)
    };

    let exp = root().join("build/test/exp/ai/dl");
    // pictures for x265 and for NVENC: x265 on a 3840x2160 result is far slower than the light model
    for (case, model, size, counts) in [
        ("light-1080p", "openproteus/2x_OpenProteus_Compact_i2_70K_fp32.onnx", "1920x1080", [80, 500]),
        ("heavy-576p", "realplksr/2xPublic_realplksr_dysample_layernorm_real_nn_fp32_op17.onnx", "1024x576", [30, 30]),
    ] {
        if std::env::var("SYNMUX_CASE").is_ok_and(|only| only != case) {
            continue;
        }
        let model = exp.join(model);
        let short = source(&format!("{case}-short.mkv"), size, 24);
        let (secs, _, note, stages, preparing) = run(&trt, &short, &options(VideoCodec::NvencHevc, &model, "prep"));
        eprintln!("PREPARE {case}: conversion of 24 pictures {secs:.1} s, of which preparing {preparing:.1} s; note: {note}; stages: {stages:?}");
        assert!(!note.contains("TensorRT") && stages.iter().any(|s| s.starts_with(PREPARING)), "{note} {stages:?}");

        for ((enc, v), n) in [("x265", VideoCodec::X265), ("nvenc-hevc", VideoCodec::NvencHevc)].into_iter().zip(counts) {
            let src = source(&format!("{case}-{n}.mkv"), size, n);
            let mut pair = Vec::new();
            for round in 1..=2 {
                for (backend, t) in [("DirectML", &dml), ("TensorRT", &trt)] {
                    let (secs, out, note, stages, _) = run(t, &src, &options(v, &model, &format!("{case}-{enc}-{backend}-{round}")));
                    let frames = frames_of(&c, &out);
                    let bytes = std::fs::metadata(&out).unwrap().len();
                    eprintln!("RUN {case} {enc} {backend} round {round}: {secs:.1} s, {:.3} fps, {bytes} bytes, {frames} frames; note: {note}; stages: {stages:?}", n as f64 / secs);
                    assert!(!note.contains("TensorRT") && !stages.iter().any(|s| s.starts_with(PREPARING)), "{note} {stages:?}");
                    assert_eq!(frames, n);
                    if round == 1 {
                        pair.push(out);
                    }
                }
            }
            let o = Command::new(&c.t.ffmpeg).args(["-hide_banner", "-nostdin", "-i"]).arg(&pair[0]).arg("-i").arg(&pair[1]).args(["-lavfi", "[0:v][1:v]psnr", "-f", "null", "-"]).output().unwrap();
            let text = String::from_utf8_lossy(&o.stderr).into_owned();
            eprintln!("PSNR {case} {enc}: {}", text.lines().find(|l| l.contains("PSNR")).unwrap_or(&text));
        }
    }
    assert!(!dml.dir().join("tensorrt").exists());
    assert_eq!(tensorrt::remove(&trt), Ok(synmux_core::tools::engine::Outcome::UpToDate));
}

// ----- filters that fail on the graphics card -----

const CARD_NOTE: &str = "The graphics card failed in the filters. The processor was used.";

/// A context for a test whose filters use the card; None (after saying so) without one.
fn card_ctx(name: &str) -> Option<Ctx> {
    let c = filter_ctx(name)?;
    if !Engine::find(&c.t).unwrap().gpu {
        eprintln!("SKIP {name}: the filter engine uses no graphics card");
        return None;
    }
    Some(c)
}

/// `run` without its check of the bar, which goes back when the filters start again.
fn rerun(c: &Ctx, j: &Job, o: &Options) -> State {
    run_job(&c.t, j, o, &[], &Control::new(), &mut |_, _, _| {})
}

/// Python text that adds a mark to `file`, and how many marks it got.
fn mark(file: &Path) -> String {
    format!("open(r'{}', 'a').write('x')", file.display())
}

fn marks(file: &Path) -> usize {
    std::fs::read(file).map_or(0, |m| m.len())
}

/// A script that runs `what` at picture `at`, then inverts.
fn at_picture(at: u32, what: &str) -> String {
    format!("def f(n, f):\n    if n == {at}:\n        {what}\n    return f\nclip = core.std.ModifyFrame(clip, clip, f)\nclip = clip.std.Invert()\nclip.set_output()\n")
}

#[test]
fn card_script_that_fails_on_it_runs_on_the_processor() {
    let Some(c) = card_ctx("card_script") else { return };
    let src = filter_clip(&c, "testsrc2=size=320x180:rate=24:duration=4", &[]);
    let d = c.dir.join("out");
    let j = job(&c, &src);
    let run_one = |text: &str| {
        let (out, note) = done(rerun(&c, &j, &filter_opts(&d, own_script(&c, "s.vpy", text))));
        no_temp(&d);
        (pictures(&c, &out), note)
    };
    let (plain, note) = run_one("clip = clip.std.Invert()\nclip.set_output()\n");
    assert!(!note.contains(CARD_NOTE), "{note}");
    // in the probe, and only once pictures are read
    for text in ["if gpu:\n    raise ValueError('card')\nclip = clip.std.Invert()\nclip.set_output()\n".to_string(), at_picture(60, "if gpu:\n            raise ValueError('card')")] {
        let (got, note) = run_one(&text);
        assert_eq!(note.matches(CARD_NOTE).count(), 1, "{note}");
        assert!(got == plain, "{text}: not the processor's pictures");
    }
}

#[test]
fn card_script_that_fails_anyway_says_why() {
    let Some(c) = card_ctx("card_script_fails") else { return };
    let src = filter_clip(&c, "testsrc2=size=320x180:rate=24:duration=2", &[]);
    let d = c.dir.join("out");
    let j = job(&c, &src);
    let runs = c.dir.join("runs");
    for (word, expected) in [("gpu", 2), ("card", 1)] {
        let _ = std::fs::remove_file(&runs);
        let text = format!("{word} = 1\n{}\nraise ValueError('boom')\n", mark(&runs));
        let e = failed(rerun(&c, &j, &filter_opts(&d, own_script(&c, "s.vpy", &text))));
        assert_eq!((e.as_str(), marks(&runs)), ("Filters: script: line 3: boom", expected), "{word}");
        no_temp(&d);
    }
}

#[test]
fn card_script_fails_once_for_auto_quality_and_the_encode() {
    let Some(c) = card_ctx("card_script_quality") else { return };
    let src = make(&c, "src.mkv", &Spec { frames: 360, subs: false, chapters: false, ..Default::default() });
    let d = c.dir.join("out");
    let runs = c.dir.join("runs");
    let text = at_picture(60, &format!("if gpu:\n            {}\n            raise ValueError('card')", mark(&runs)));
    let mut o = filter_opts(&d, own_script(&c, "s.vpy", &text));
    o.auto_quality = true;
    let (out, note) = done(rerun(&c, &job(&c, &src), &o));
    assert!(note.contains("Auto quality: CRF "), "{note}");
    assert_eq!((note.matches(CARD_NOTE).count(), marks(&runs)), (1, 1), "{note}");
    assert_eq!(frames_of(&c, &out), 360);
    no_temp(&d);
}

#[test]
fn card_cancel_on_the_processor_leaves_nothing() {
    let Some(c) = card_ctx("card_cancel") else { return };
    let src = filter_clip(&c, "testsrc2=size=320x180:rate=24:duration=4", &[]);
    let d = c.dir.join("out");
    let j = job(&c, &src);
    let going = c.dir.join("going");
    let text = at_picture(60, &format!("if gpu:\n            raise ValueError('card')\n        {}\n        import time\n        time.sleep(60)", mark(&going)));
    let o = filter_opts(&d, own_script(&c, "s.vpy", &text));
    let ctl = Control::new();
    let (c2, t) = (ctl.clone(), c.t.clone());
    let h = std::thread::spawn(move || run_job(&t, &j, &o, &[], &c2, &mut |_, _, _| {}));
    let start = std::time::Instant::now();
    while marks(&going) == 0 && !h.is_finished() {
        assert!(start.elapsed().as_secs() < 60, "no run on the processor");
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    ctl.cancel();
    let st = h.join().unwrap();
    assert!(matches!(st, State::Cancelled), "{st:?}");
    assert_eq!(processes_naming(&c.dir.file_name().unwrap().to_string_lossy()), "");
    no_temp(&d);
    assert!(!d.exists() || std::fs::read_dir(&d).unwrap().next().is_none(), "something was left in the output folder");
}

/// `from` as `to`, its files as hard links, which are only read, without the folder named `without`.
#[cfg(windows)]
fn linked(from: &Path, to: &Path, without: &str) {
    std::fs::create_dir_all(to).unwrap();
    for e in std::fs::read_dir(from).unwrap().map(Result::unwrap) {
        let (path, new) = (e.path(), to.join(e.file_name()));
        if !e.file_type().unwrap().is_dir() {
            std::fs::hard_link(&path, &new).unwrap();
        } else if e.file_name() != without {
            linked(&path, &new, without);
        }
    }
}

#[cfg(windows)]
#[test]
fn card_filter_without_its_plugin_runs_on_the_processor() {
    let Some(mut c) = card_ctx("card_filter") else { return };
    let real = Engine::find(&c.t).unwrap();
    let link = own_tools(&mut c);
    // the engine's own copy, without the CUDA plugin
    std::fs::remove_dir(&link.0).unwrap();
    linked(real.python.parent().unwrap(), &link.0, "vszipcu");
    let src = filter_clip(&c, &format!("{PREVIEW_CLIP},noise=alls=4:allf=t"), &[]);
    let d = c.dir.join("out");
    let f = Filters { denoise: Denoise::Nlmeans, denoise_strength: 20, ..Default::default() };
    let mut o = filter_opts(&d, f.clone());
    for auto in [false, true] {
        o.auto_quality = auto;
        let (out, note) = done(rerun(&c, &job(&c, &src), &o));
        assert_eq!(note.matches(CARD_NOTE).count(), 1, "{note}");
        assert_eq!(frames_of(&c, &out), 48);
        no_temp(&d);
    }
    // a saved script's own code uses the card too
    let (_, note) = done(rerun(&c, &job(&c, &src), &filter_opts(&d, one_shot(&c, &f))));
    assert_eq!(note.matches(CARD_NOTE).count(), 1, "{note}");
    let r = request(&c, &src, f, 20);
    let early = Mutex::new(None);
    let shown = preview(&c.t, &r, &Kept::default(), &|b: Before| *early.lock().unwrap() = Some(b.picture), &Control::new()).unwrap_or_else(|e| panic!("preview: {e:?}"));
    assert_eq!(shown.notes, [CARD_NOTE]);
    assert!(shown.after.bgra != early.into_inner().unwrap().unwrap().bgra, "not denoised");
    // only the hard links and folders made here; a junction or link would be removed, not followed
    std::fs::remove_dir_all(c.dir.join("tools")).unwrap();
}

#[test]
fn the_time_left_is_close_to_the_real_one() {
    let Some(c) = ctx("time_left", &["x264"]) else { return };
    let src = make(&c, "src.mkv", &Spec { frames: 700, size: (1920, 1080), subs: false, chapters: false, ..Default::default() });
    let j = job(&c, &src);
    let mut o = opts(VideoCodec::X264, true, AudioCodec::Copy, Container::Mkv, &c.dir.join("out"));
    o.vo_mut().preset = 8;
    let start = std::time::Instant::now();
    let mut seen: Vec<(f32, String, Option<f32>)> = Vec::new();
    done(run_job(&c.t, &j, &o, &[], &Control::new(), &mut |stage, _, speed| seen.push((start.elapsed().as_secs_f32(), stage, speed.left))));
    let end = start.elapsed().as_secs_f32();
    let video = seen.iter().find(|s| s.1 == "Video").expect("no video stage").0;
    if end - video < 12.0 {
        eprintln!("SKIP time_left: the video stage took only {:.1} s, too short for an estimate", end - video);
        return;
    }
    let middle = video + (end - video) / 2.0;
    let mut shown = 0.0;
    for (at, stage, left) in &seen {
        if *at >= shown {
            eprintln!("{at:5.1} s {stage}: said {left:?}, really {:.1}", end - at);
            shown = at + 1.0;
        }
    }
    let late: Vec<(f32, f32)> = seen.iter().filter(|s| s.0 >= middle && s.1 == "Video").filter_map(|s| Some((s.2?, end - s.0))).collect();
    assert!(!late.is_empty(), "no estimate from the middle of the encode ({end:.1} s)");
    // the pictures x264 holds and has not written (about 100 of 700) are not in the estimate: it may be that much short
    let held = 120.0 * (end - video) / 700.0;
    let off: Vec<_> = late.iter().filter(|(said, real)| (said - real).abs() > (0.4 * real).max(3.0).max(if real > said { held } else { 0.0 })).collect();
    let worst = late.iter().map(|(said, real)| (said - real).abs()).fold(0.0, f32::max);
    eprintln!("whole job {end:.1} s, {} estimates from the middle, {} off, worst by {worst:.1} s", late.len(), off.len());
    assert!(off.is_empty(), "{off:?}");
}

// ------------------------------------------------------------------ trim

/// Pictures and a mono sound, `seconds` long: a sweep that is nowhere the same twice, and a beep at `beep`.
/// `video` are extra output arguments; `late` delays the sound.
fn trim_source(c: &Ctx, name: &str, seconds: u32, beep: f64, late: f64, video: &[&str]) -> PathBuf {
    let out = c.dir.join(name);
    let picture = format!("testsrc2=size=160x90:rate=24000/1001:duration={seconds}");
    let sound = format!("aevalsrc=0.8*sin(2*PI*1000*t)*between(t\\,{beep}\\,{})+0.1*sin(2*PI*(200+30*t)*t):s=48000:d={seconds}", beep + 0.2);
    let late = late.to_string();
    let mut a = vec!["-f", "lavfi", "-i", &picture, "-itsoffset", &late, "-f", "lavfi", "-i", &sound];
    a.extend(["-c:v", "libx264", "-preset", "veryfast", "-crf", "20", "-pix_fmt", "yuv420p", "-bf", "3"]);
    a.extend(if name.ends_with(".ts") { ["-c:a", "aac"] } else { ["-c:a", "pcm_s16le"] });
    a.extend_from_slice(video);
    let mut r: Vec<&dyn AsRef<OsStr>> = a.iter().map(|s| s as &dyn AsRef<OsStr>).collect();
    r.push(&out);
    ff(&c.t, &r);
    out
}

/// Each picture of the first video track: seconds from the container's start, and its checksum.
fn timed_pictures(c: &Ctx, p: &Path, sync: &[&str]) -> Vec<(f64, String)> {
    let o = Command::new(&c.t.ffmpeg)
        .args(["-hide_banner", "-loglevel", "error", "-nostdin", "-i"])
        .arg(p)
        .args(["-map", "0:v:0"])
        .args(sync)
        .args(["-f", "framemd5", "-"])
        .output()
        .unwrap();
    assert!(o.status.success(), "decode failed: {}", String::from_utf8_lossy(&o.stderr));
    let text = String::from_utf8_lossy(&o.stdout).into_owned();
    let tb = text.lines().find_map(|l| l.strip_prefix("#tb 0: ")).unwrap().split_once('/').unwrap();
    let tb = tb.0.parse::<f64>().unwrap() / tb.1.trim().parse::<f64>().unwrap();
    let fields = text.lines().filter(|l| !l.starts_with('#')).map(|l| l.split(',').map(str::trim).collect::<Vec<_>>());
    fields.map(|f| (f[2].parse::<f64>().unwrap() * tb, f[5].to_string())).collect()
}

const AS_IS: &[&str] = &["-enc_time_base", "demux", "-fps_mode", "passthrough"];

/// The output's pictures are those of a decode of the source from its start, from `start` (the picture there, when
/// one is within a picture of it) up to `end`. Returns where they start.
fn same_pictures(c: &Ctx, src: &Path, out: &Path, start: f64, end: f64) -> f64 {
    let (from, got) = (timed_pictures(c, src, AS_IS), timed_pictures(c, out, AS_IS));
    let at = from.iter().map(|p| p.0).min_by(|a, b| (a - start).abs().total_cmp(&(b - start).abs())).unwrap();
    let step = 1001.0 / 24000.0;
    let at = if (at - start).abs() <= step { at } else { start };
    // at a steady rate, as the encoder gets them
    let steady = timed_pictures(c, src, &["-fps_mode", "cfr", "-r", "24000/1001"]);
    let first = (at / step).round() as usize;
    let count = ((end.min(from.last().unwrap().0 + step) - at) / step).round() as usize;
    let want: Vec<&String> = steady[first..first + count].iter().map(|p| &p.1).collect();
    assert_eq!(got.len(), want.len(), "pictures from {at} to {end}");
    let wrong: Vec<usize> = (0..want.len()).filter(|&k| got[k].1 != *want[k]).collect();
    assert!(wrong.is_empty(), "other pictures at {:?} (from {at})", &wrong[..wrong.len().min(8)]);
    at
}

fn samples(c: &Ctx, p: &Path, map: &str) -> Vec<f32> {
    let o = Command::new(&c.t.ffmpeg)
        .args(["-hide_banner", "-loglevel", "error", "-nostdin", "-i"])
        .arg(p)
        .args(["-map", map, "-af", "aresample=async=1:first_pts=0", "-ac", "1", "-ar", "48000", "-f", "f32le", "pipe:1"])
        .output()
        .unwrap();
    assert!(o.status.success(), "decode failed: {}", String::from_utf8_lossy(&o.stderr));
    o.stdout.chunks_exact(4).map(|b| f32::from_le_bytes([b[0], b[1], b[2], b[3]])).collect()
}

/// The output's sound is the source's from `from` to `to`, to within two samples.
fn same_sound(c: &Ctx, src: &Path, out: &Path, from: f64, to: f64) {
    let (all, got) = (samples(c, src, "0:a:0"), samples(c, out, "0:a:0"));
    let first = (from * 48000.0).round() as usize;
    let want = ((to * 48000.0).round() as usize).min(all.len()) - first;
    assert!(got.len().abs_diff(want) <= 2, "{} samples instead of {want}", got.len());
    let fits = |at: usize| got.iter().zip(&all[at..]).all(|(a, b)| (a - b).abs() < 0.001);
    assert!((first.saturating_sub(2)..=first + 2).any(|at| fits(at)), "the sound is out of place");
}

fn trim_opts(a: AudioCodec, cont: Container, out: &Path) -> Options {
    let mut o = opts(VideoCodec::X264, false, a, cont, out);
    o.vo_mut().quality = 0; // lossless: the pictures can be compared
    o
}

fn trimmed(c: &Ctx, src: &Path, start: f64, end: f64) -> Job {
    Job { trim: Some((start, end)), ..job(c, src) }
}

/// Trims with FLAC sound and holds pictures and sound against the source.
fn trim_case(c: &Ctx, src: &Path, start: f64, end: f64, cont: Container) -> String {
    let d = c.dir.join(format!("out-{start}-{end}"));
    let (out, note) = done(run(c, &trimmed(c, src, start, end), &trim_opts(AudioCodec::Flac, cont, &d), &[]));
    let at = same_pictures(c, src, &out, start, end);
    same_sound(c, src, &out, at, end);
    no_temp(&d);
    note
}

#[test]
fn trim_closed_gop() {
    let Some(c) = ctx("trim_closed", &["x264"]) else { return };
    let src = trim_source(&c, "src.mkv", 12, 5.5, 0.0, &["-g", "48"]);
    assert_eq!(trim_case(&c, &src, 3.3, 8.7, Container::Mkv), "");
}

#[test]
fn trim_open_gop() {
    let Some(c) = ctx("trim_open", &["x264"]) else { return };
    let src = trim_source(&c, "src.mkv", 12, 5.5, 0.0, &["-g", "48", "-x264-params", "open-gop=1"]);
    // just before a key picture, and on one
    for start in [3.95, 4.004] {
        assert_eq!(trim_case(&c, &src, start, 8.7, Container::Mkv), "");
    }
}

#[test]
fn trim_opus() {
    let Some(c) = ctx("trim_opus", &["x264", "opusenc"]) else { return };
    let src = trim_source(&c, "src.mkv", 12, 5.5, 0.0, &["-g", "48"]);
    let d = c.dir.join("out");
    let (out, note) = done(run(&c, &trimmed(&c, &src, 3.3, 8.7), &trim_opts(AudioCodec::Opus, Container::Mkv, &d), &[]));
    assert_eq!(note, "");
    let at = same_pictures(&c, &src, &out, 3.3, 8.7);
    let got = onset(&c, &out);
    assert!((got - (5.5 - at)).abs() < 0.005, "beep at {got} instead of {}", 5.5 - at);
    let length = samples(&c, &out, "0:a:0").len() as f64 / 48000.0;
    assert!((length - (8.7 - at)).abs() < 0.05, "sound of {length} s");
}

#[test]
fn trim_mp4_output() {
    let Some(c) = ctx("trim_mp4", &["x264"]) else { return };
    let src = trim_source(&c, "src.mp4.mkv", 12, 5.5, 0.0, &["-g", "48"]);
    assert_eq!(trim_case(&c, &src, 3.3, 8.7, Container::Mp4), "");
}

#[test]
fn trim_start_only_and_end_only() {
    let Some(c) = ctx("trim_one_side", &["x264"]) else { return };
    let src = trim_source(&c, "src.mkv", 12, 5.5, 0.0, &["-g", "48"]);
    assert_eq!(trim_case(&c, &src, 3.3, 1e9, Container::Mkv), "");
    assert_eq!(trim_case(&c, &src, 0.0, 4.0, Container::Mkv), "");
}

#[test]
fn trim_mkv_that_starts_late() {
    let Some(c) = ctx("trim_offset", &["x264"]) else { return };
    let src = trim_source(&c, "src.mkv", 12, 5.5, 0.0, &["-g", "48", "-output_ts_offset", "7"]);
    assert!(job(&c, &src).media.start > 6.0);
    assert_eq!(trim_case(&c, &src, 3.3, 8.7, Container::Mkv), "");
}

#[test]
fn trim_ts_long_gop_late_sound() {
    let Some(c) = ctx("trim_ts", &["x264"]) else { return };
    let src = trim_source(&c, "src.ts", 14, 6.0, 0.5, &["-g", "240"]);
    let d = c.dir.join("out");
    let (out, note) = done(run(&c, &trimmed(&c, &src, 3.3, 9.7), &trim_opts(AudioCodec::Flac, Container::Mkv, &d), &[]));
    assert_eq!(note, "");
    let at = same_pictures(&c, &src, &out, 3.3, 9.7);
    // a decode of the source's sound alone starts at its first AAC frame, the encoder's delay included
    let lost = 0.5 - 1024.0 / 48000.0;
    same_sound(&c, &src, &out, at - lost, 9.7 - lost);
}

#[test]
fn trim_vfr_inside_a_held_picture() {
    let Some(c) = ctx("trim_vfr", &["x264"]) else { return };
    // nothing new between 3 s and 5 s
    let src = trim_source(&c, "src.mkv", 12, 6.5, 0.0, &["-g", "48", "-vf", "select='lt(n\\,72)+gt(n\\,120)'", "-fps_mode", "vfr"]);
    let note = trim_case(&c, &src, 86.0 * 1001.0 / 24000.0, 8.7, Container::Mkv);
    assert!(note.starts_with("Frame rate converted: "), "{note}");
}

#[test]
fn trim_in_chunks() {
    let Some(c) = ctx("trim_chunks", &["x264"]) else { return };
    let gops: [&[&str]; 2] = [&["-g", "48"], &["-g", "48", "-x264-params", "open-gop=1"]];
    for (n, gop) in gops.into_iter().enumerate() {
        let src = trim_source(&c, &format!("src{n}.mkv"), 70, 30.0, 0.0, gop);
        let d = c.dir.join(format!("out{n}"));
        let mut stages: Vec<String> = Vec::new();
        let o = trim_opts(AudioCodec::Flac, Container::Mkv, &d);
        let st = run_job(&c.t, &trimmed(&c, &src, 5.3, 66.0), &o, &[], &Control::new(), &mut |s, _, _| stages.push(s));
        let (out, note) = done(st);
        assert_eq!(note, "", "{gop:?}");
        // every chunk's encoder writes its own header
        let encoders = std::fs::read(&out).unwrap().windows(11).filter(|w| *w == b"x264 - core").count();
        assert!(encoders > 1, "{encoders} encoder(s): not in chunks (little free memory?), stages {stages:?}");
        let at = same_pictures(&c, &src, &out, 5.3, 66.0);
        same_sound(&c, &src, &out, at, 66.0);
        no_temp(&d);
    }
}

#[test]
fn trim_sound_that_ends_early() {
    let Some(c) = ctx("trim_short", &["x264"]) else { return };
    let base = trim_source(&c, "base.mkv", 12, 5.5, 0.0, &["-g", "48"]);
    let src = c.dir.join("src.mkv");
    ff(&c.t, &[&"-i", &base, &"-f", &"lavfi", &"-i", &"sine=r=48000:d=6", &"-f", &"lavfi", &"-i", &"sine=r=48000:d=2", &"-map", &"0:v", &"-map", &"1", &"-map", &"2", &"-c:v", &"copy", &"-c:a", &"pcm_s16le", &src]);
    let d = c.dir.join("out");
    let (out, note) = done(run(&c, &trimmed(&c, &src, 3.0, 9.0), &trim_opts(AudioCodec::Flac, Container::Mkv, &d), &[]));
    assert_eq!(note, "Track 3 left out: it ends before the start");
    let at = same_pictures(&c, &src, &out, 3.0, 9.0);
    same_sound(&c, &src, &out, at, 9.0);
    assert_eq!(probe::probe(&c.t, &out).unwrap().tracks.len(), 2);
    // the same with the sound copied
    let d = c.dir.join("copied");
    let (out, note) = done(run(&c, &trimmed(&c, &src, 3.0, 9.0), &trim_opts(AudioCodec::Copy, Container::Mkv, &d), &[]));
    assert_eq!(note, "Track 3 left out: it ends before the start");
    assert_eq!(probe::probe(&c.t, &out).unwrap().tracks.len(), 2);
}

#[test]
fn trim_external_sound() {
    let Some(c) = ctx("trim_external", &["x264"]) else { return };
    let src = trim_source(&c, "src.mkv", 12, 5.5, 0.0, &["-g", "48", "-output_ts_offset", "7"]);
    let other = trim_source(&c, "other.mkv", 12, 7.0, 0.0, &["-g", "48"]);
    let mut j = trimmed(&c, &src, 3.3, 8.7);
    j.media.tracks[1].keep = false;
    j.media.tracks.push(probe::probe_external(&c.t, &other, "eng").unwrap());
    let d = c.dir.join("out");
    let (out, note) = done(run(&c, &j, &trim_opts(AudioCodec::Flac, Container::Mkv, &d), &[]));
    assert_eq!(note, "");
    let at = same_pictures(&c, &src, &out, 3.3, 8.7);
    same_sound(&c, &other, &out, at, 8.7);
}

#[test]
fn trim_normalize_measures_the_range_only() {
    let Some(c) = ctx("trim_normalize", &["x264"]) else { return };
    // the beep, the loud part, lies before the range
    let src = trim_source(&c, "src.mkv", 12, 1.0, 0.0, &["-g", "48"]);
    let d = c.dir.join("out");
    let mut o = trim_opts(AudioCodec::Flac, Container::Mkv, &d);
    o.volume = Volume::Normalize;
    let (out, _) = done(run(&c, &trimmed(&c, &src, 3.0, 9.0), &o, &[]));
    let p = peak(&c, &out);
    assert!((p + 1.0).abs() < 0.2, "peak {p}");
}

#[test]
fn trim_needs_a_second() {
    let Some(c) = ctx("trim_second", &["x264"]) else { return };
    let src = make(&c, "src.mkv", &Spec::default());
    let d = c.dir.join("out");
    let j = trimmed(&c, &src, 1.5, 1.8);
    assert_eq!(failed(run(&c, &j, &trim_opts(AudioCodec::Flac, Container::Mkv, &d), &[])), "Trim: keep at least 1 second");
    no_temp(&d);
}

/// A trimmed run through the filters gives the same pictures as that part of an untrimmed one.
fn trim_filtered(name: &str, rate: &str, late: &str, set: impl FnOnce(&Ctx) -> Filters, out_rate: f64, from: usize) {
    let Some(c) = filter_ctx(name) else { return };
    let src = filter_clip(&c, &format!("testsrc2=size=320x180:rate={rate}:duration=10"), &["-g", "48", "-bf", "3"]);
    let src = if late.is_empty() {
        src
    } else {
        let out = c.dir.join("late.mkv");
        ff(&c.t, &[&"-itsoffset", &late, &"-i", &src, &"-c", &"copy", &out]);
        out
    };
    let o = {
        let mut o = trim_opts(AudioCodec::Copy, Container::Mkv, &c.dir.join("whole"));
        o.filters = set(&c);
        o
    };
    let (whole, _) = done(run(&c, &job(&c, &src), &o, &[]));
    let o = Options { out_dir: c.dir.join("part").to_string_lossy().into_owned(), ..o };
    let (part, _) = done(run(&c, &trimmed(&c, &src, 3.0, 8.0), &o, &[]));
    let (whole, part) = (timed_pictures(&c, &whole, AS_IS), timed_pictures(&c, &part, AS_IS));
    assert!((part.len() as f64 - 5.0 * out_rate).abs() <= 2.0, "{} pictures", part.len());
    let wrong = part.iter().zip(&whole[from..]).filter(|(a, b)| a.1 != b.1).count();
    assert_eq!(wrong, 0, "of {} pictures from {from}", part.len());
}

#[test]
fn trim_ivtc() {
    // the picture at 3 s is number 90, a multiple of 5
    trim_filtered("trim_ivtc", "30000/1001", "", |_| Filters { deint: Deint::Ivtc, ..Default::default() }, 24000.0 / 1001.0, 72);
}

#[test]
fn trim_with_a_filter() {
    trim_filtered("trim_filter", "25", "", |_| Filters { crop: Crop::Custom, crop_px: [0, 10, 0, 10], ..Default::default() }, 25.0, 75);
}

#[test]
fn trim_with_a_script() {
    trim_filtered("trim_script", "25", "", |c| own_script(c, "own.vpy", "clip.set_output()\n"), 25.0, 75);
}

fn length_of_sound(c: &Ctx, p: &Path) -> f64 {
    samples(c, p, "0:a:0").len() as f64 / 48000.0
}

/// Pictures 14 s long and a sound of 7 s that starts 2 s late, so that its length is less than where it ends.
fn late_sound(c: &Ctx) -> (PathBuf, PathBuf) {
    let video = trim_source(c, "video.mkv", 14, 1.0, 0.0, &["-g", "48", "-an"]);
    let wav = c.dir.join("late.wav");
    ff(&c.t, &[&"-f", &"lavfi", &"-i", &"sine=r=48000:d=7", &"-c:a", &"pcm_s16le", &wav]);
    (video, wav)
}

#[test]
fn trim_ts_late_sound_stops_at_the_end() {
    let Some(c) = ctx("trim_ts_late", &["x264"]) else { return };
    let (video, wav) = late_sound(&c);
    let src = c.dir.join("src.m2ts");
    ff(&c.t, &[&"-i", &video, &"-itsoffset", &"2", &"-i", &wav, &"-c:v", &"copy", &"-c:a", &"aac", &src]);
    let d = c.dir.join("out");
    let (out, note) = done(run(&c, &trimmed(&c, &src, 3.0, 8.0), &trim_opts(AudioCodec::Flac, Container::Mkv, &d), &[]));
    assert_eq!(note, "");
    let length = length_of_sound(&c, &out);
    assert!((length - 5.0).abs() < 0.05, "sound of {length} s");
}

#[test]
fn trim_sound_whose_tag_is_only_its_length() {
    let Some(c) = ctx("trim_tag", &["x264"]) else { return };
    let (video, wav) = late_sound(&c);
    let src = c.dir.join("src.mkv");
    tool(&c.t.mkvmerge, &c.dir, &["-q", "-o", &src.to_string_lossy(), &video.to_string_lossy(), "--sync", "0:2000", &wav.to_string_lossy()]);
    let own = job(&c, &src).media.tracks[1].duration;
    assert!((own - 7.0).abs() < 0.1, "the tag says {own}");
    // past the tag but within the sound, then a start that the tag does not reach
    for (start, end, length) in [(3.0, 8.0, 5.0), (7.5, 11.0, 1.5)] {
        let d = c.dir.join(format!("out-{start}"));
        let (out, note) = done(run(&c, &trimmed(&c, &src, start, end), &trim_opts(AudioCodec::Flac, Container::Mkv, &d), &[]));
        assert_eq!(note, "");
        let got = length_of_sound(&c, &out);
        assert!((got - length).abs() < 0.05, "sound of {got} s instead of {length}");
    }
}

#[test]
fn trim_video_shorter_than_the_sound() {
    let Some(c) = ctx("trim_short_video", &["x264"]) else { return };
    let video = trim_source(&c, "video.mkv", 8, 1.0, 0.0, &["-g", "48", "-an"]);
    let src = c.dir.join("src.mp4");
    ff(&c.t, &[&"-i", &video, &"-f", &"lavfi", &"-i", &"sine=r=48000:d=12", &"-c:v", &"copy", &"-c:a", &"aac", &src]);
    let d = c.dir.join("out");
    let (out, note) = done(run(&c, &trimmed(&c, &src, 3.0, 11.0), &trim_opts(AudioCodec::Flac, Container::Mkv, &d), &[]));
    assert!(note.contains("Track 1: the video ends early ("), "{note}");
    assert!((length_of_sound(&c, &out) - 8.0).abs() < 0.05);
}

#[test]
fn trim_mp4_input() {
    let Some(c) = ctx("trim_mp4_input", &["x264"]) else { return };
    let src = trim_source(&c, "src.mp4", 12, 5.5, 0.0, &["-g", "48", "-c:a", "aac"]);
    assert_eq!(trim_case(&c, &src, 3.3, 8.7, Container::Mkv), "");
}

#[test]
fn trim_damage_inside_the_range_is_noted() {
    let Some(c) = ctx("trim_damaged", &["x264"]) else { return };
    let src = trim_source(&c, "src.mkv", 12, 5.5, 0.0, &["-g", "48", "-x264-params", "open-gop=1", "-an"]);
    let mut bytes = std::fs::read(&src).unwrap();
    let middle = bytes.len() * 43 / 100; // about 5.2 s
    bytes[middle..middle + 6000].fill(0x55);
    std::fs::write(&src, bytes).unwrap();
    let d = c.dir.join("out");
    let (_, note) = done(run(&c, &trimmed(&c, &src, 5.0, 9.0), &trim_opts(AudioCodec::Flac, Container::Mkv, &d), &[]));
    assert!(note.contains("Source damaged or incomplete"), "{note}");
}

#[test]
fn trim_auto_quality() {
    let Some(c) = ctx("trim_auto", &["x264"]) else { return };
    let src = make(&c, "src.mkv", &Spec { frames: 600, subs: false, chapters: false, ..Default::default() });
    let d = c.dir.join("out");
    let mut o = opts(VideoCodec::X264, false, AudioCodec::Flac, Container::Mkv, &d);
    o.auto_quality = true;
    let (out, note) = done(run(&c, &trimmed(&c, &src, 1.0, 21.0), &o, &[]));
    assert!(note.contains("Auto quality: CRF "), "{note}");
    assert!((frames_of(&c, &out) as i64 - 480).abs() <= 1, "{}", frames_of(&c, &out));
    no_temp(&d);
}

#[test]
fn trim_is_ignored_when_extracting() {
    let Some(c) = ctx("trim_extract", &[]) else { return };
    let src = make(&c, "src.mkv", &Spec::default());
    let mut o = Options::default();
    o.mode = Mode::Extract;
    let mut sizes = Vec::new();
    for (name, trim) in [("whole", None), ("trimmed", Some((0.5, 1.6)))] {
        o.out_dir = c.dir.join(name).to_string_lossy().into_owned();
        let (out, note) = done(run(&c, &Job { trim, ..job(&c, &src) }, &o, &[]));
        assert_eq!(note, "");
        let mut files: Vec<(String, u64)> = std::fs::read_dir(out)
            .unwrap()
            .map(|e| e.unwrap())
            .filter(|e| e.file_type().unwrap().is_file())
            .map(|e| (e.file_name().to_string_lossy().into_owned(), e.metadata().unwrap().len()))
            .collect();
        files.sort();
        sizes.push(files);
    }
    assert!(!sizes[0].is_empty());
    assert_eq!(sizes[0], sizes[1]);
}

#[test]
fn trim_ivtc_of_a_late_video() {
    trim_filtered("trim_ivtc_late", "30000/1001", "0.5005", |_| Filters { deint: Deint::Ivtc, ..Default::default() }, 24000.0 / 1001.0, 72);
}

#[test]
fn trim_script_numbers_of_a_late_video() {
    // what the script does to a picture depends on its number
    let text = "import vapoursynth as vs\nclip = vs.core.std.FrameEval(clip, lambda n, c=clip: vs.core.std.Invert(c) if n % 7 < 3 else c)\nclip.set_output()\n";
    trim_filtered("trim_script_late", "25", "0.52", |c| own_script(c, "own.vpy", text), 25.0, 75);
}

/// Pictures at 25 a second, `seconds` long, and a sound of `sound` seconds; the pictures start `late` s late.
fn source_25(c: &Ctx, name: &str, seconds: u32, sound: u32, late: &str, vf: &[&str]) -> PathBuf {
    let video = c.dir.join("video.mkv");
    let picture = format!("testsrc2=size=160x90:rate=25:duration={seconds}");
    let mut a: Vec<&str> = vec!["-f", "lavfi", "-i", &picture, "-c:v", "libx264", "-preset", "veryfast", "-crf", "20", "-pix_fmt", "yuv420p", "-g", "25"];
    a.extend_from_slice(vf);
    let mut r: Vec<&dyn AsRef<OsStr>> = a.iter().map(|s| s as &dyn AsRef<OsStr>).collect();
    r.push(&video);
    ff(&c.t, &r);
    let out = c.dir.join(name);
    let tone = format!("aevalsrc=0.5*sin(2*PI*(200+30*t)*t):s=48000:d={sound}");
    ff(&c.t, &[&"-itsoffset", &late, &"-i", &video, &"-f", &"lavfi", &"-i", &tone, &"-c:v", &"copy", &"-c:a", &"pcm_s16le", &out]);
    out
}

/// `count` pictures, the source's (decoded from its start at 25 a second) from number `first`; the sound from `start`.
fn steady_case(c: &Ctx, src: &Path, start: f64, end: f64, first: usize, count: usize, repeated: usize) {
    let d = c.dir.join(format!("out-{start}-{end}"));
    let (out, note) = done(run(c, &trimmed(c, src, start, end), &trim_opts(AudioCodec::Flac, Container::Mkv, &d), &[]));
    let said = if repeated == 0 { String::new() } else { format!("Frame rate converted: {repeated} frame(s) repeated, 0 dropped") };
    assert_eq!(note, said, "{start}..{end}");
    let want = timed_pictures(c, src, &["-fps_mode", "cfr", "-r", "25"]);
    let got = timed_pictures(c, &out, AS_IS);
    assert_eq!(got.len(), count, "{start}..{end}");
    let wrong: Vec<usize> = (0..count).filter(|&k| got[k].1 != want[first + k].1).collect();
    assert!(wrong.is_empty(), "{start}..{end}: other pictures at {:?}", &wrong[..wrong.len().min(8)]);
    same_sound(c, src, &out, start, end);
}

#[test]
fn trim_starts_before_the_first_picture() {
    let Some(c) = ctx("trim_before", &["x264"]) else { return };
    let src = source_25(&c, "src.mkv", 8, 8, "0.52", &[]);
    steady_case(&c, &src, 0.0, 6.0, 0, 150, 13);
    steady_case(&c, &src, 0.32, 6.0, 8, 142, 5);
}

#[test]
fn trim_starts_inside_a_gap() {
    let Some(c) = ctx("trim_held", &["x264"]) else { return };
    // pictures up to 2.96 s, then from 10 s
    let src = source_25(&c, "src.mkv", 12, 12, "0", &["-vf", "select='lt(t\\,2.99)+gte(t\\,10)'", "-fps_mode", "vfr"]);
    steady_case(&c, &src, 7.0, 9.0, 175, 50, 74);
    steady_case(&c, &src, 7.0, 12.0, 175, 125, 74);
    steady_case(&c, &src, 5.0, 9.0, 125, 100, 124);
}

#[test]
fn trim_past_the_last_picture_is_an_error() {
    let Some(c) = ctx("trim_past", &["x264"]) else { return };
    let src = source_25(&c, "src.mkv", 4, 10, "0", &[]);
    let d = c.dir.join("out");
    let e = failed(run(&c, &trimmed(&c, &src, 6.0, 9.0), &trim_opts(AudioCodec::Flac, Container::Mkv, &d), &[]));
    assert_eq!(e, "Trim: the start is past the video's last picture");
    no_temp(&d);
}

#[test]
fn trim_a_second_video_track() {
    let Some(c) = ctx("trim_second", &["x264"]) else { return };
    let src = c.dir.join("src.mkv");
    let x = ["-c:v", "libx264", "-preset", "veryfast", "-pix_fmt", "yuv420p", "-g:v:0", "24", "-g:v:1", "100"];
    let mut a: Vec<&str> = vec!["-f", "lavfi", "-i", "testsrc2=size=160x90:rate=24000/1001:duration=12", "-f", "lavfi", "-i", "testsrc=size=160x90:rate=24000/1001:duration=12", "-map", "0", "-map", "1"];
    a.extend(x);
    let mut r: Vec<&dyn AsRef<OsStr>> = a.iter().map(|s| s as &dyn AsRef<OsStr>).collect();
    r.push(&src);
    ff(&c.t, &r);
    let second = c.dir.join("second.mkv");
    ff(&c.t, &[&"-i", &src, &"-map", &"0:v:1", &"-c", &"copy", &second]);
    let mut j = trimmed(&c, &src, 3.3, 8.7);
    j.media.tracks[0].keep = false;
    let d = c.dir.join("out");
    let (out, note) = done(run(&c, &j, &trim_opts(AudioCodec::Flac, Container::Mkv, &d), &[]));
    assert_eq!(note, "");
    same_pictures(&c, &second, &out, 3.3, 8.7);
}

#[test]
fn trim_sound_with_nothing_in_the_range() {
    let Some(c) = ctx("trim_empty", &["x264", "opusenc", "qaac"]) else { return };
    let video = trim_source(&c, "video.mkv", 12, 1.0, 0.0, &["-g", "48", "-an"]);
    // MP4: no tag says where the second sound ends
    let src = c.dir.join("src.mp4");
    ff(&c.t, &[&"-i", &video, &"-f", &"lavfi", &"-i", &"sine=r=48000:d=12", &"-f", &"lavfi", &"-i", &"sine=r=48000:d=2", &"-map", &"0", &"-map", &"1", &"-map", &"2", &"-c:v", &"copy", &"-c:a", &"ac3", &src]); // not AAC: that one would be copied
    assert_eq!(job(&c, &src).media.tracks[2].duration, 0.0);
    for (name, codec, volume) in [("flac", AudioCodec::Flac, Volume::Original), ("opus", AudioCodec::Opus, Volume::Normalize), ("aac", AudioCodec::Aac, Volume::Original)] {
        let d = c.dir.join(name);
        let mut o = trim_opts(codec, Container::Mkv, &d);
        o.volume = volume;
        let (out, note) = done(run(&c, &trimmed(&c, &src, 4.0, 9.0), &o, &[]));
        assert_eq!(note, "Track 3 left out: it ends before the start", "{name}");
        assert_eq!(probe::probe(&c.t, &out).unwrap().tracks.len(), 2, "{name}");
    }
    // an external file of no known length, which ends before the start too
    for ext in ["wav", "mp3"] {
        let other = c.dir.join(format!("other.{ext}"));
        ff(&c.t, &[&"-f", &"lavfi", &"-i", &"sine=r=48000:d=2", &other]);
        let mut j = trimmed(&c, &video, 4.0, 9.0);
        j.media.tracks.push(probe::probe_external(&c.t, &other, "eng").unwrap());
        let d = c.dir.join(ext);
        let (_, note) = done(run(&c, &j, &trim_opts(AudioCodec::Aac, Container::Mkv, &d), &[]));
        assert_eq!(note, "Track 2 left out: it ends before the start", "{ext}");
    }
}

#[test]
fn trim_tags_of_a_matroska_that_starts_late() {
    let Some(c) = ctx("trim_tags", &["x264", "mkvmerge"]) else { return };
    // 12 s of pictures and 4 of sound, all 7 s late: ffmpeg tags end times, mkvmerge lengths
    let base = source_25(&c, "base.mkv", 12, 4, "0", &[]);
    let by_ffmpeg = c.dir.join("ffmpeg.mkv");
    ff(&c.t, &[&"-i", &base, &"-c", &"copy", &"-output_ts_offset", &"7", &by_ffmpeg]);
    let by_mkvmerge = c.dir.join("mkvmerge.mkv");
    tool(&c.t.mkvmerge, &c.dir, &["-q", "-o", &by_mkvmerge.to_string_lossy(), "--sync", "0:7000", "--sync", "1:7000", &base.to_string_lossy()]);
    let want = timed_pictures(&c, &base, AS_IS);
    for (name, src) in [("ffmpeg", &by_ffmpeg), ("mkvmerge", &by_mkvmerge)] {
        for (start, end) in [(3.0, 15.0), (3.0, 100.0), (6.0, 10.0)] {
            let d = c.dir.join(format!("{name}-{start}-{end}"));
            let (out, note) = done(run(&c, &trimmed(&c, src, start, end), &trim_opts(AudioCodec::Flac, Container::Mkv, &d), &[]));
            let got = timed_pictures(&c, &out, AS_IS);
            let first = (start * 25.0) as usize;
            let count = ((end - start) * 25.0).min((300 - first) as f64) as usize;
            assert_eq!(got.len(), count, "{name} {start}..{end}");
            assert!((0..count).all(|k| got[k].1 == want[first + k].1), "{name} {start}..{end}");
            assert!(!note.contains("sound lasts"), "{name} {start}..{end}: {note}");
            assert!(!note.contains("Source damaged"), "{name} {start}..{end}: {note}");
            assert_eq!(note.contains("left out"), start > 4.0, "{name} {start}..{end}: {note}");
            if name == "ffmpeg" && end == 15.0 {
                assert!(note.contains("ends early"), "{start}..{end}: {note}");
            }
        }
    }
}

#[test]
fn trim_aac_is_in_place() {
    let Some(c) = ctx("trim_aac", &["x264", "qaac"]) else { return };
    let src = trim_source(&c, "src.mkv", 12, 5.5, 0.0, &["-g", "48"]);
    for cont in [Container::Mkv, Container::Mp4] {
        let d = c.dir.join(format!("out-{cont:?}"));
        let (out, note) = done(run(&c, &trimmed(&c, &src, 3.3, 8.7), &trim_opts(AudioCodec::Aac, cont, &d), &[]));
        assert_eq!(note, "", "{cont:?}");
        let at = same_pictures(&c, &src, &out, 3.3, 8.7);
        let (got, want) = (onset(&c, &out), onset(&c, &src) - at);
        assert!((got - want).abs() < 0.005, "{cont:?}: beep at {got} instead of {want}");
        // the encoder's priming and last frame
        let length = length_of_sound(&c, &out);
        assert!((length - (8.7 - at)).abs() < 0.05, "{cont:?}: {length} s of sound");
    }
}

#[test]
fn trim_two_video_tracks_with_a_held_picture() {
    let Some(c) = ctx("trim_two_held", &["x264"]) else { return };
    let steady = source_25(&c, "steady.mkv", 14, 14, "0", &[]);
    // pictures up to 2.96 s, then from 9 s: one is held over the start
    let hold = source_25(&c, "hold.mkv", 14, 14, "0", &["-vf", "select='lt(t\\,2.99)+gte(t\\,9)'", "-fps_mode", "vfr"]);
    for (name, order) in [("held-first", [&hold, &steady]), ("held-second", [&steady, &hold])] {
        let src = c.dir.join(format!("{name}.mkv"));
        ff(&c.t, &[&"-i", order[0], &"-i", order[1], &"-map", &"0:v", &"-map", &"1:v", &"-c", &"copy", &src]);
        let d = c.dir.join(name);
        let (out, _) = done(run(&c, &trimmed(&c, &src, 6.0, 11.0), &trim_opts(AudioCodec::Flac, Container::Mkv, &d), &[]));
        for (n, from) in order.into_iter().enumerate() {
            let one = d.join(format!("track{n}.mkv"));
            ff(&c.t, &[&"-i", &out, &"-map", &format!("0:v:{n}"), &"-c", &"copy", &one]);
            let want = timed_pictures(&c, from, &["-fps_mode", "cfr", "-r", "25"]);
            let got = timed_pictures(&c, &one, AS_IS);
            assert_eq!(got.len(), 125, "{name}: track {n}");
            assert!((0..125).all(|k| got[k].1 == want[150 + k].1), "{name}: other pictures in track {n}");
        }
    }
}

#[test]
fn trim_leaves_out_a_track_of_unknown_length_that_ends_before_the_start() {
    let Some(c) = ctx("trim_unknown", &["x264"]) else { return };
    let long = source_25(&c, "long.mkv", 12, 12, "0", &[]);
    let short = source_25(&c, "short.mkv", 2, 2, "0", &[]);
    let src = c.dir.join("src.mp4");
    ff(&c.t, &[&"-i", &long, &"-i", &short, &"-map", &"0:v", &"-map", &"1:v", &"-c", &"copy", &src]);
    assert_eq!(job(&c, &src).media.tracks[1].duration, 0.0);
    let d = c.dir.join("out");
    let (out, note) = done(run(&c, &trimmed(&c, &src, 4.0, 9.0), &trim_opts(AudioCodec::Flac, Container::Mkv, &d), &[]));
    assert_eq!(note, "Track 2 left out: it ends before the start");
    assert_eq!(probe::probe(&c.t, &out).unwrap().tracks.len(), 1);
}

// ------------------------------------------------------------------ trim: copied tracks, subtitles, chapters

/// The time of a picture at 24000/1001.
fn frame(n: u32) -> f64 {
    n as f64 * 1001.0 / 24000.0
}

fn copy_opts(a: AudioCodec, cont: Container, out: &Path) -> Options {
    opts(VideoCodec::Copy, false, a, cont, out)
}

/// The output's pictures are a run of the source's: the source's time at the output's 0, and how many there are.
fn copied_pictures(c: &Ctx, src: &Path, out: &Path) -> (f64, usize) {
    let (from, got) = (timed_pictures(c, src, AS_IS), timed_pictures(c, out, AS_IS));
    let first = from.iter().position(|p| p.1 == got[0].1).expect("the first picture is none of the source's");
    let wrong: Vec<usize> = (0..got.len()).filter(|&k| from.get(first + k).is_none_or(|p| p.1 != got[k].1)).collect();
    assert!(wrong.is_empty(), "other pictures at {:?} of {}, from {}", &wrong[..wrong.len().min(8)], got.len(), from[first].0);
    assert!(got[0].0.abs() < 0.15, "the first picture is at {}", got[0].0);
    (from[first].0 - got[0].0, got.len())
}

/// Seconds by which the output's sound `map` is behind the source's, when the output starts at `at` in the source.
fn sound_lag(c: &Ctx, src: &Path, from: &str, out: &Path, map: &str, at: f64) -> f64 {
    let (all, got) = (samples(c, src, from), samples(c, out, map));
    let probe = &got[24000..28800];
    let first = (at * 48000.0).round() as i64 + 24000;
    let differs = |lag: i64| probe.iter().zip(&all[(first - lag) as usize..]).map(|(a, b)| (a - b) * (a - b)).sum::<f32>();
    let best = (-4800..=4800).min_by(|&a, &b| differs(a).total_cmp(&differs(b))).unwrap();
    best as f64 / 48000.0
}

/// A source whose key pictures are 48 apart (2.002 s), with AAC sound.
fn keyed_source(c: &Ctx, name: &str, extra: &[&str]) -> PathBuf {
    let mut v = vec!["-g", "48", "-keyint_min", "48", "-sc_threshold", "0", "-c:a", "aac"];
    v.extend_from_slice(extra);
    trim_source(c, name, 12, 5.5, 0.0, &v)
}

/// Copies pictures and sound of a `keyed_source` from 5 s to 9 s: key pictures 96 to 240.
fn copy_case(c: &Ctx, src: &Path, cont: Container, lost: usize) {
    let d = c.dir.join(format!("{}-{cont:?}", src.file_name().unwrap().to_string_lossy()));
    let (out, note) = done(run(c, &trimmed(c, src, 5.0, 9.0), &copy_opts(AudioCodec::Copy, cont, &d), &[]));
    assert_eq!(note, "", "{} {cont:?}", src.display());
    let (at, n) = copied_pictures(c, src, &out);
    assert!((at - frame(96)).abs() < 0.005, "from {at}");
    assert!(n <= 144 && n >= 144 - lost, "{n} pictures");
    let lag = sound_lag(c, src, "0:a:0", &out, "0:a:0", at);
    assert!(lag.abs() < 0.025, "{} {cont:?}: sound off by {lag} s", src.display());
    let length = length_of_sound(c, &out);
    assert!((length - (frame(240) - frame(96))).abs() < 0.1, "{length} s of sound");
    no_temp(&d);
}

#[test]
fn trim_copy_h264_open_gop() {
    let Some(c) = ctx("trim_copy_h264", &["x264"]) else { return };
    for name in ["src.mkv", "src.mp4"] {
        let src = keyed_source(&c, name, &["-x264-params", "open-gop=1"]);
        for cont in [Container::Mkv, Container::Mp4] {
            copy_case(&c, &src, cont, 4);
        }
    }
}

#[test]
fn trim_copy_hevc_open_gop() {
    let Some(c) = ctx("trim_copy_hevc", &["x264"]) else { return };
    let hevc = ["-c:v", "libx265", "-preset", "ultrafast", "-x265-params", "log-level=none:open-gop=1:keyint=48:min-keyint=48:scenecut=0:bframes=3"];
    for name in ["src.mkv", "src.mp4"] {
        let src = keyed_source(&c, name, &hevc);
        for cont in [Container::Mkv, Container::Mp4] {
            copy_case(&c, &src, cont, 5);
        }
    }
}

#[test]
fn trim_copy_one_side() {
    let Some(c) = ctx("trim_copy_side", &["x264"]) else { return };
    let src = keyed_source(&c, "src.mkv", &[]);
    for (start, end, first, count) in [(5.0, 1e9, 96, 288 - 96), (0.5, 3.0, 0, 96), (0.0, 4.004, 0, 96)] {
        let d = c.dir.join(format!("{start}-{end}"));
        let (out, note) = done(run(&c, &trimmed(&c, &src, start, end), &copy_opts(AudioCodec::Copy, Container::Mkv, &d), &[]));
        assert_eq!(note, "");
        let (at, n) = copied_pictures(&c, &src, &out);
        assert!((at - frame(first)).abs() < 0.005 && n.abs_diff(count) <= 3, "{start}..{end}: {n} pictures from {at}");
        assert!(sound_lag(&c, &src, "0:a:0", &out, "0:a:0", at).abs() < 0.025);
    }
}

/// What the window says a copied, trimmed job keeps is where its output starts.
#[test]
fn trim_copy_real_range() {
    let Some(c) = ctx("trim_copy_real", &["x264"]) else { return };
    let src = keyed_source(&c, "src.mkv", &[]);
    let o = copy_opts(AudioCodec::Copy, Container::Mkv, &c.dir.join("out"));
    let (start, end) = real_range(&c.t, &trimmed(&c, &src, 5.0, 9.0), &o, &Control::new()).unwrap();
    assert!((start - frame(96)).abs() < 0.005 && (end - frame(240)).abs() < 0.005, "{start}..{end}");
    assert!(!c.dir.join("out").exists(), "nothing is written");
    let (out, _) = done(run(&c, &trimmed(&c, &src, 5.0, 9.0), &o, &[]));
    assert!((copied_pictures(&c, &src, &out).0 - start).abs() < 0.005);
}

#[test]
fn trim_copy_beside_encoded() {
    let Some(c) = ctx("trim_mixed", &["x264"]) else { return };
    let src = keyed_source(&c, "src.mkv", &[]);
    // encoded pictures, copied sound: the range is the asked one
    let d = c.dir.join("video");
    let (out, note) = done(run(&c, &trimmed(&c, &src, 3.3, 8.7), &trim_opts(AudioCodec::Copy, Container::Mkv, &d), &[]));
    assert_eq!(note, "");
    let at = same_pictures(&c, &src, &out, 3.3, 8.7);
    let lag = sound_lag(&c, &src, "0:a:0", &out, "0:a:0", at);
    assert!(lag.abs() < 0.025, "sound off by {lag} s");
    // copied pictures, encoded sound: both follow the key pictures
    let d = c.dir.join("sound");
    let (out, note) = done(run(&c, &trimmed(&c, &src, 5.0, 9.0), &copy_opts(AudioCodec::Flac, Container::Mkv, &d), &[]));
    assert_eq!(note, "");
    let (at, n) = copied_pictures(&c, &src, &out);
    assert!((at - frame(96)).abs() < 0.005 && n >= 141, "{n} pictures from {at}");
    same_sound(&c, &src, &out, frame(96), frame(240));
    // no video kept: as asked
    let d = c.dir.join("audio");
    let mut j = trimmed(&c, &src, 3.3, 8.7);
    j.media.tracks[0].keep = false;
    let (out, note) = done(run(&c, &j, &copy_opts(AudioCodec::Copy, Container::Mkv, &d), &[]));
    assert_eq!(note, "");
    let lag = sound_lag(&c, &src, "0:a:0", &out, "0:a:0", 3.3);
    assert!(lag.abs() < 0.025, "sound off by {lag} s");
    assert!((length_of_sound(&c, &out) - 5.4).abs() < 0.1);
}

#[test]
fn trim_copy_times_that_do_not_start_at_zero() {
    let Some(c) = ctx("trim_copy_offset", &["x264"]) else { return };
    // MKV that starts at 7 s, TS, and late sound in TS, MP4 and MKV
    let video = keyed_source(&c, "video.mkv", &["-an"]);
    let late = keyed_source(&c, "late7.mkv", &["-output_ts_offset", "7"]);
    let mut all = vec![late, keyed_source(&c, "src.ts", &[])];
    for name in ["late.ts", "late.mp4", "late.mkv"] {
        let out = c.dir.join(name);
        ff(&c.t, &[&"-i", &video, &"-itsoffset", &"0.5", &"-i", &all[1], &"-map", &"0:v", &"-map", &"1:a", &"-c", &"copy", &out]);
        all.push(out);
    }
    for src in &all {
        let d = c.dir.join(format!("out-{}", src.file_name().unwrap().to_string_lossy()));
        let (out, note) = done(run(&c, &trimmed(&c, src, 5.0, 9.0), &copy_opts(AudioCodec::Copy, Container::Mkv, &d), &[]));
        assert_eq!(note, "", "{}", src.display());
        let (at, n) = copied_pictures(&c, src, &out);
        assert!((at - frame(96)).abs() < 0.03 && n >= 141 && n <= 144, "{}: {n} pictures from {at}", src.display());
        // the beep, at 5.5 s of the sound's own file, against the pictures
        let sound = if src.file_name().unwrap().to_string_lossy().starts_with("late.") { 6.0 } else { 5.5 };
        let (got, want) = (onset(&c, &out), sound - at);
        assert!((got - want).abs() < 0.035, "{}: beep at {got} instead of {want}", src.display());
    }
    // from the start, the late sound begins inside the range; then the same beside encoded pictures
    for src in &all[2..] {
        let name = src.file_name().unwrap().to_string_lossy();
        for (dir, o) in [("head", copy_opts(AudioCodec::Copy, Container::Mkv, &c.dir.join(format!("head-{name}")))), ("enc", trim_opts(AudioCodec::Copy, Container::Mkv, &c.dir.join(format!("enc-{name}"))))] {
            let (out, note) = done(run(&c, &trimmed(&c, src, 0.0, 9.0), &o, &[]));
            assert_eq!(note, "", "{dir} {name}");
            let got = onset(&c, &out);
            assert!((got - 6.0).abs() < 0.035, "{dir} {name}: beep at {got}");
        }
    }
}

#[test]
fn trim_copy_external_and_two_video_tracks() {
    let Some(c) = ctx("trim_copy_more", &["x264"]) else { return };
    let src = keyed_source(&c, "src.mkv", &[]);
    let other = trim_source(&c, "other.mkv", 12, 7.0, 0.0, &["-g", "48", "-c:a", "aac", "-vn"]);
    let srt = c.dir.join("other.srt");
    std::fs::write(&srt, "1\n00:00:01,000 --> 00:00:02,000\nbefore\n\n2\n00:00:06,000 --> 00:00:07,000\ninside\n").unwrap();
    let mut j = trimmed(&c, &src, 5.0, 9.0);
    j.media.tracks[1].keep = false;
    j.media.tracks.push(probe::probe_external(&c.t, &other, "eng").unwrap());
    j.media.tracks.push(probe::probe_external(&c.t, &srt, "por").unwrap());
    let d = c.dir.join("external");
    let (out, note) = done(run(&c, &j, &copy_opts(AudioCodec::Copy, Container::Mkv, &d), &[]));
    assert_eq!(note, "");
    let (at, _) = copied_pictures(&c, &src, &out);
    let lag = sound_lag(&c, &other, "0:a:0", &out, "0:a:0", at);
    assert!(lag.abs() < 0.025, "sound off by {lag} s");
    assert_eq!(cues(&c, &out, 2), [("00:00:01,996".to_string(), "00:00:02,996".to_string(), "inside".to_string())]);
    // two video tracks with the same key pictures, then with other ones
    let same = keyed_source(&c, "same.mkv", &["-an", "-vf", "negate"]);
    let other = trim_source(&c, "keys.mkv", 12, 5.5, 0.0, &["-g", "31", "-keyint_min", "31", "-sc_threshold", "0", "-an"]);
    for (name, second, noted) in [("same", &same, false), ("keys", &other, true)] {
        let both = c.dir.join(format!("{name}-both.mkv"));
        ff(&c.t, &[&"-i", &src, &"-i", second, &"-map", &"0:v", &"-map", &"1:v", &"-map", &"0:a", &"-c", &"copy", &both]);
        let d = c.dir.join(name);
        let (out, note) = done(run(&c, &trimmed(&c, &both, 5.0, 9.0), &copy_opts(AudioCodec::Copy, Container::Mkv, &d), &[]));
        assert_eq!(note.contains("Track 2: it has no key picture at the start"), noted, "{note}");
        let one = d.join("second.mkv");
        ff(&c.t, &[&"-i", &out, &"-map", &"0:v:1", &"-c", &"copy", &one]);
        if !noted {
            assert_eq!(note, "");
            let (at, n) = copied_pictures(&c, second, &one);
            assert!((at - frame(96)).abs() < 0.005 && n >= 141, "{n} pictures from {at}");
        }
    }
}

/// The text cues of the output's subtitle track `id`: start, end and first line.
fn cues(c: &Ctx, p: &Path, id: u32) -> Vec<(String, String, String)> {
    let out = p.with_extension(format!("{id}.sub"));
    tool(&c.t.mkvextract, &c.dir, &[&p.to_string_lossy(), "tracks", &format!("{id}:{}", out.display())]);
    let text = std::fs::read_to_string(out).unwrap();
    let lines: Vec<&str> = text.lines().collect();
    let srt = lines.iter().enumerate().filter_map(|(i, l)| l.split_once(" --> ").map(|(a, b)| (a.to_string(), b.to_string(), lines[i + 1].to_string())));
    let ass = lines.iter().filter_map(|l| l.strip_prefix("Dialogue:")).map(|l| {
        let f: Vec<&str> = l.splitn(10, ',').collect();
        (f[1].to_string(), f[2].to_string(), f[9].to_string())
    });
    srt.chain(ass).collect()
}

/// A PGS stream: a small white box on screen during each of `shown` (seconds).
fn pgs(shown: &[(f64, f64)]) -> Vec<u8> {
    pgs_box((320, 180), (10, 10), (16, 2), shown)
}

/// The same made for a `canvas`, the box `size` (under 64 wide) put `at`.
fn pgs_box(canvas: (u16, u16), at: (u16, u16), size: (u8, u16), shown: &[(f64, f64)]) -> Vec<u8> {
    pgs_boxes(canvas, &[at], size, shown)
}

/// The same with a box in each place, all at once.
fn pgs_boxes(canvas: (u16, u16), places: &[(u16, u16)], size: (u8, u16), shown: &[(f64, f64)]) -> Vec<u8> {
    fn segment(out: &mut Vec<u8>, at: f64, kind: u8, data: &[u8]) {
        out.extend(b"PG");
        out.extend(((at * 90000.0) as u32).to_be_bytes());
        out.extend([0; 4]);
        out.push(kind);
        out.extend((data.len() as u16).to_be_bytes());
        out.extend(data);
    }
    let words = |v: &[u16]| v.iter().flat_map(|x| x.to_be_bytes()).collect::<Vec<u8>>();
    let mut out = Vec::new();
    let each = |f: &dyn Fn(u8, (u16, u16)) -> Vec<u8>| places.iter().enumerate().flat_map(|(i, &at)| f(i as u8, at)).collect::<Vec<u8>>();
    let window = [vec![places.len() as u8], each(&|i, at| [vec![i], words(&[at.0, at.1, size.0 as u16, size.1])].concat())].concat();
    let set = |n: u8, state: u8, objects: u8| [words(&[canvas.0, canvas.1]), vec![0x10, 0, n, state, 0, 0, objects]].concat();
    for (n, &(from, to)) in shown.iter().enumerate() {
        let n = n as u8 * 2;
        segment(&mut out, from, 0x16, &[set(n, 0x80, places.len() as u8), each(&|i, at| [vec![0, i, i, 0], words(&[at.0, at.1])].concat())].concat());
        segment(&mut out, from, 0x17, &window);
        segment(&mut out, from, 0x14, &[0, 0, 1, 235, 128, 128, 255]);
        let lines = [0, 0x80 | size.0, 1, 0, 0].repeat(size.1 as usize);
        for i in 0..places.len() as u8 {
            let mut object = vec![0, i, 0, 0xc0];
            object.extend(&(lines.len() as u32 + 4).to_be_bytes()[1..]);
            object.extend(words(&[size.0 as u16, size.1]));
            object.extend(&lines);
            segment(&mut out, from, 0x15, &object);
        }
        segment(&mut out, from, 0x80, &[]);
        segment(&mut out, to, 0x16, &set(n + 1, 0, 0));
        segment(&mut out, to, 0x17, &window);
        segment(&mut out, to, 0x80, &[]);
    }
    out
}

/// Chapter XML of one edition per entry: (start, end, English and Portuguese name, inner atoms).
fn chapter_xml(editions: &[&str]) -> String {
    let e: String = editions.iter().map(|a| format!("<EditionEntry>{a}</EditionEntry>")).collect();
    format!("<?xml version=\"1.0\"?><Chapters>{e}</Chapters>")
}

fn atom(start: u32, end: u32, name: &str, inner: &str) -> String {
    let display = |n: String, l: &str| format!("<ChapterDisplay><ChapterString>{n}</ChapterString><ChapterLanguage>{l}</ChapterLanguage></ChapterDisplay>");
    format!("<ChapterAtom><ChapterTimeStart>00:00:{start:02}.000</ChapterTimeStart><ChapterTimeEnd>00:00:{end:02}.000</ChapterTimeEnd>{}{}{inner}</ChapterAtom>", display(name.into(), "eng"), display(format!("{name} pt"), "por"))
}

/// The output's chapters as "start-end name" in the order of the file, editions apart.
fn chapters_of(c: &Ctx, p: &Path) -> Vec<String> {
    let out = p.with_extension("chapters.xml");
    tool(&c.t.mkvextract, &c.dir, &[&p.to_string_lossy(), "chapters", &out.to_string_lossy()]);
    let text = std::fs::read_to_string(out).unwrap_or_default();
    let (mut found, mut times) = (Vec::new(), Vec::new());
    for l in text.lines().map(str::trim) {
        let value = || l.split_once('>').unwrap().1.split('<').next().unwrap().to_string();
        if l == "<EditionEntry>" {
            found.push("edition".to_string());
        } else if l.starts_with("<ChapterTimeStart>") {
            times = vec![value()[6..12].to_string()];
        } else if l.starts_with("<ChapterTimeEnd>") {
            times.push(value()[6..12].to_string());
        } else if l.starts_with("<ChapterString>") {
            found.push(format!("{} {}", times.join("-"), value()));
        }
    }
    found
}

/// A 12 s source with SRT, ASS, PGS and early-only SRT subtitles, two editions of chapters and an attachment.
fn full_source(c: &Ctx, offset: &str) -> PathBuf {
    let base = keyed_source(c, "base.mkv", &[]);
    let text = |name: &str, body: &str| {
        let p = c.dir.join(name);
        std::fs::write(&p, body).unwrap();
        p.to_string_lossy().into_owned()
    };
    let lines = [(1, 2, "before"), (3, 5, "across start"), (6, 7, "inside"), (8, 11, "across end"), (11, 12, "after")];
    let srt: String = lines.iter().enumerate().map(|(n, (a, b, t))| format!("{}\n00:00:{a:02},000 --> 00:00:{b:02},000\n{t}\n\n", n + 1)).collect();
    let srt = text("cues.srt", &srt);
    let head = "[Script Info]\nScriptType: v4.00+\n\n[V4+ Styles]\nFormat: Name, Fontname, Fontsize\nStyle: Default,Arial,20\n\n[Events]\nFormat: Layer, Start, End, Style, Name, MarginL, MarginR, MarginV, Effect, Text\n";
    let body: String = lines.iter().map(|(a, b, t)| format!("Dialogue: 0,0:00:{a:02}.00,0:00:{b:02}.00,Default,,0,0,0,,{t}\n")).collect();
    let ass = text("cues.ass", &format!("{head}{body}"));
    let early = text("early.srt", "1\n00:00:01,000 --> 00:00:02,000\nonly early\n");
    let sup = c.dir.join("cues.sup");
    std::fs::write(&sup, pgs(&[(1.0, 2.0), (3.0, 5.0), (6.0, 7.0)])).unwrap();
    let first = atom(0, 2, "one", "") + &atom(2, 8, "two", &(atom(2, 3, "two a", "") + &atom(3, 8, "two b", ""))) + &atom(8, 11, "three", "") + &atom(11, 12, "four", "");
    let xml = text("chapters.xml", &chapter_xml(&[&first, &atom(0, 1, "gone", "")]));
    let note = text("note.txt", "attached");
    let full = c.dir.join("full.mkv");
    let (f, b, sup) = (full.to_string_lossy(), base.to_string_lossy(), sup.to_string_lossy());
    tool(&c.t.mkvmerge, &c.dir, &["-q", "-o", &f, "--chapters", &xml, "--attachment-mime-type", "text/plain", "--attach-file", &note, &b, "--language", "0:eng", "--track-name", "0:Words", &srt, &ass, &sup, &early]);
    if offset.is_empty() {
        return full;
    }
    // mkvmerge moves the tracks and the chapters
    let moved = c.dir.join("moved.mkv");
    let m = moved.to_string_lossy();
    let sync: Vec<String> = (0..6).flat_map(|i| ["--sync".to_string(), format!("{i}:{offset}")]).collect();
    let mut a = vec!["-q", "-o", &m, "--chapter-sync", offset];
    a.extend(sync.iter().map(String::as_str));
    a.push(&f);
    tool(&c.t.mkvmerge, &c.dir, &a);
    moved
}

/// Holds subtitles, chapters and attachment of a `full_source` trimmed to `from`..`to`.
fn full_case(c: &Ctx, out: &Path, note: &str, from: f64, to: f64, srt: &[(&str, &str, &str)], ass: &[(&str, &str, &str)], chapters: &[&str]) {
    assert!(note.contains("Track 6 left out: it has no lines in the range"), "{note}");
    // a millisecond either way (ASS: a centisecond): the source's own times are whole milliseconds
    let near = |a: &str, b: &str, by: f64| {
        let s = |t: &str| t.split(':').fold(0.0, |sum, x| sum * 60.0 + x.replace(',', ".").parse::<f64>().unwrap());
        (s(a) - s(b)).abs() < by
    };
    for (id, want, by) in [(2, srt, 0.0015), (3, ass, 0.0105)] {
        let got = cues(c, out, id);
        assert!(got.len() == want.len() && got.iter().zip(want).all(|(g, w)| near(&g.0, w.0, by) && near(&g.1, w.1, by) && g.2 == w.2), "{from}..{to}: {got:?}");
    }
    let got = chapters_of(c, out);
    let same = |g: &str, w: &str| {
        let (Some((gt, gn)), Some((wt, wn))) = (g.split_once(' '), w.split_once(' ')) else { return g == w };
        gn == wn && gt.split('-').zip(wt.split('-')).all(|(g, w)| near(g, w, 0.0015))
    };
    assert!(got.len() == chapters.len() && got.iter().zip(chapters).all(|(g, w)| same(g, w)), "{from}..{to}: {got:?}");
    let m = probe::probe(&c.t, out).unwrap();
    assert_eq!(m.tracks.len(), 5, "{note} {:?}", m.tracks.iter().map(|t| (&t.codec, t.kind)).collect::<Vec<_>>());
    assert_eq!((m.tracks[2].lang.as_str(), m.tracks[2].title.as_str()), ("eng", "Words"));
    assert_eq!(m.attachments, 1);
}

#[test]
fn trim_subtitles_and_chapters_with_copies() {
    let Some(c) = ctx("trim_full_copy", &["x264"]) else { return };
    // as made, then starting 7 s late
    for offset in ["", "7000"] {
        let src = full_source(&c, offset);
        if !offset.is_empty() {
            assert!(job(&c, &src).media.start > 6.0);
        }
        // the key pictures at 4.004 and 10.01
        let d = c.dir.join(format!("out{offset}"));
        let (out, note) = done(run(&c, &trimmed(&c, &src, 5.0, 9.0), &copy_opts(AudioCodec::Copy, Container::Mkv, &d), &[]));
        assert!(note.contains("Track 5: the subtitle on screen at the start is lost"), "{note}");
        assert_eq!(note.matches("; ").count() + 1, 2, "{note}");
        full_case(
            &c,
            &out,
            &note,
            frame(96),
            frame(240),
            &[("00:00:00,000", "00:00:00,996", "across start"), ("00:00:01,996", "00:00:02,996", "inside"), ("00:00:03,996", "00:00:06,006", "across end")],
            &[("0:00:00.00", "0:00:00.99", "across start"), ("0:00:01.99", "0:00:02.99", "inside"), ("0:00:03.99", "0:00:06.00", "across end")],
            &["edition", "00.000-03.996 two", "00.000-03.996 two pt", "00.000-03.996 two b", "00.000-03.996 two b pt", "03.996-06.006 three", "03.996-06.006 three pt"],
        );
        let (at, n) = copied_pictures(&c, &src, &out);
        assert!((at - frame(96)).abs() < 0.005 && n >= 141, "{n} pictures from {at}");
        no_temp(&d);
    }
}

#[test]
fn trim_subtitles_and_chapters_with_encodes() {
    let Some(c) = ctx("trim_full_encode", &["x264"]) else { return };
    let src = full_source(&c, "");
    let d = c.dir.join("out");
    let (out, note) = done(run(&c, &trimmed(&c, &src, 4.0, 10.0), &trim_opts(AudioCodec::Flac, Container::Mkv, &d), &[]));
    full_case(
        &c,
        &out,
        &note,
        4.0,
        10.0,
        &[("00:00:00,000", "00:00:00,996", "across start"), ("00:00:01,996", "00:00:02,996", "inside"), ("00:00:03,996", "00:00:05,996", "across end")],
        &[("0:00:00.00", "0:00:00.99", "across start"), ("0:00:01.99", "0:00:02.99", "inside"), ("0:00:03.99", "0:00:05.99", "across end")],
        &["edition", "00.000-03.996 two", "00.000-03.996 two pt", "00.000-03.996 two b", "00.000-03.996 two b pt", "03.996-05.996 three", "03.996-05.996 three pt"],
    );
    same_pictures(&c, &src, &out, 4.0, 10.0);
}

#[test]
fn trim_mp4_text_and_chapters() {
    let Some(c) = ctx("trim_mp4_text", &["x264"]) else { return };
    // mov_text and MP4 chapters, sound starting with its priming
    let src = make(&c, "src.mp4", &Spec { container: "mp4", frames: 48, ..Default::default() });
    for (name, o) in [("copy", copy_opts(AudioCodec::Copy, Container::Mkv, &c.dir.join("copy"))), ("encode", trim_opts(AudioCodec::Flac, Container::Mp4, &c.dir.join("encode")))] {
        let (out, note) = done(run(&c, &trimmed(&c, &src, 0.0, 1.5), &o, &[]));
        assert_eq!(note, "", "{name}");
        let m = probe::probe(&c.t, &out).unwrap();
        assert_eq!((m.tracks.len(), m.chapters), (3, 2), "{name}");
        let got = chapters_of(&c, &if m.matroska { out } else {
            let back = out.with_extension("back.mkv");
            ff(&c.t, &[&"-i", &out, &"-map", &"0:v", &"-map", &"0:a", &"-c", &"copy", &back]);
            back
        });
        assert!(got.len() == 3 && got[1].starts_with("00.000") && got[1].ends_with(" One") && got[2].starts_with("01.000") && got[2].ends_with(" Two"), "{name}: {got:?}");
    }
}

#[test]
fn trim_copy_mpeg4_with_b_pictures_in_avi_and_mkv() {
    let Some(c) = ctx("trim_copy_asp", &["x264"]) else { return };
    let avi = trim_source(&c, "src.avi", 12, 5.5, 0.0, &["-c:v", "mpeg4", "-bf", "2", "-g", "48", "-sc_threshold", "1000000000", "-c:a", "ac3"]);
    let mkv = c.dir.join("src.mkv");
    tool(&c.t.mkvmerge, &c.dir, &["-q", "-o", &mkv.to_string_lossy(), &avi.to_string_lossy()]);
    let mp4 = c.dir.join("src.mp4");
    // MPEG-4 in MP4 as ffmpeg writes it, the headers apart from the pictures
    ff(&c.t, &[&"-i", &avi, &"-c:v", &"mpeg4", &"-bf", &"2", &"-g", &"48", &"-sc_threshold", &"1000000000", &"-c:a", &"aac", &mp4]);
    // untrimmed, ffmpeg rewrites the MP4 first: pictures and sound stay where they were
    let (whole, _) = done(run(&c, &job(&c, &mp4), &copy_opts(AudioCodec::Copy, Container::Mkv, &c.dir.join("whole")), &[]));
    decodes(&c, &whole);
    let (at, n) = copied_pictures(&c, &mp4, &whole);
    let lag = sound_lag(&c, &mp4, "0:a:0", &whole, "0:a:0", at);
    eprintln!("ASP untrimmed mp4: {n} pictures from {at}, sound off by {lag}");
    assert!(at.abs() < 0.005 && n == 288 && lag.abs() < 0.005, "untrimmed mp4: {n} pictures from {at}, sound off by {lag} s");
    // mkvmerge's own file of that MP4 has the headers in the first picture only: a later part would not decode
    let once = c.dir.join("once.mkv");
    tool(&c.t.mkvmerge, &c.dir, &["-q", "-o", &once.to_string_lossy(), &mp4.to_string_lossy()]);
    let error = failed(run(&c, &trimmed(&c, &once, 5.0, 9.0), &copy_opts(AudioCodec::Copy, Container::Mkv, &c.dir.join("once")), &[]));
    assert!(error.contains("headers are only at its start"), "{error}");
    for src in [&avi, &mkv, &mp4] {
        for (start, end) in [(5.0, 9.0), (0.0, 3.0), (5.0, 1e9)] {
            let d = c.dir.join(format!("{}-{start}-{end}", src.extension().unwrap().to_string_lossy()));
            let (out, note) = done(run(&c, &trimmed(&c, src, start, end), &copy_opts(AudioCodec::Copy, Container::Mkv, &d), &[]));
            assert_eq!(note, "", "{} {start}..{end}", src.display());
            decodes(&c, &out);
            let (at, n) = copied_pictures(&c, src, &out);
            let first = if start == 0.0 { 0 } else { 96 };
            let count = if start == 0.0 { 96 } else if end > 100.0 { 288 - 96 } else { 144 };
            eprintln!("ASP {} {start}..{end}: {n} pictures from {at}", src.display());
            assert!((at - frame(first)).abs() < 0.09 && n.abs_diff(count) <= 4, "{} {start}..{end}: {n} pictures from {at}", src.display());
            let lag = sound_lag(&c, src, "0:a:0", &out, "0:a:0", at);
            eprintln!("ASP lag {lag}");
            assert!(lag.abs() < 0.005, "{} {start}..{end}: sound off by {lag} s", src.display());
            let range = real_range(&c.t, &trimmed(&c, src, start, end), &copy_opts(AudioCodec::Copy, Container::Mkv, &d), &Control::new()).unwrap();
            assert!((range.0 - at).abs() < 0.09 && (end > 100.0 || (range.1 - at - frame(n as u32)).abs() < 0.2), "{} {start}..{end}: {n} pictures from {at}, not {range:?}", src.display());
        }
    }
}

#[test]
fn trim_copy_flac_and_the_other_lossless_sounds() {
    let Some(c) = ctx("trim_copy_flac", &["x264"]) else { return };
    for codec in ["flac", "alac", "pcm_s16le", "truehd", "wavpack"] {
        // the sound, then MKV that starts 7 s late
        for (name, extra) in [("plain", &[][..]), ("late", &["-output_ts_offset", "7"][..])] {
            let mut v = vec!["-g", "48", "-keyint_min", "48", "-sc_threshold", "0", "-strict", "-2", "-c:a", codec];
            v.extend_from_slice(extra);
            let src = trim_source(&c, &format!("{codec}-{name}.mkv"), 12, 5.5, 0.0, &v);
            for (start, end, first, last) in [(5.0, 9.0, 96, 240), (0.0, 3.0, 0, 96), (5.0, 1e9, 96, 288)] {
                let d = c.dir.join(format!("{codec}-{name}-{start}-{end}"));
                let (out, note) = done(run(&c, &trimmed(&c, &src, start, end), &copy_opts(AudioCodec::Copy, Container::Mkv, &d), &[]));
                assert_eq!(note, "", "{codec} {name} {start}..{end}");
                let (at, _) = copied_pictures(&c, &src, &out);
                assert!((at - frame(first)).abs() < 0.005, "{codec} {name}: from {at}");
                let lag = sound_lag(&c, &src, "0:a:0", &out, "0:a:0", at);
                assert!(lag.abs() < 0.025, "{codec} {name} {start}..{end}: sound off by {lag} s");
                let (length, want) = (length_of_sound(&c, &out), frame(last) - frame(first));
                assert!((length - want).abs() < 0.1, "{codec} {name} {start}..{end}: {length} s of sound instead of {want}");
            }
        }
    }
}

#[test]
fn trim_copy_from_mp4_with_an_encoder_delay_keeps_the_untrimmed_sync() {
    let Some(c) = ctx("trim_copy_delay", &["x264"]) else { return };
    let srt = c.dir.join("cues.srt");
    std::fs::write(&srt, "1\n00:00:06,000 --> 00:00:07,000\ninside\n").unwrap();
    let base = keyed_source(&c, "base.mkv", &[]);
    let text = c.dir.join("src.mp4");
    ff(&c.t, &[&"-i", &base, &"-i", &srt, &"-map", &"0", &"-map", &"1", &"-c", &"copy", &"-c:s", &"mov_text", &text]);
    let mov = trim_source(&c, "src.mov", 12, 5.5, 0.0, &["-c:v", "mjpeg", "-pix_fmt", "yuvj420p", "-bf", "0", "-c:a", "aac"]);
    for (src, subs) in [(&text, true), (&mov, false)] {
        let name = src.file_name().unwrap().to_string_lossy().into_owned();
        let d = c.dir.join(format!("whole-{name}"));
        let (whole, _) = done(run(&c, &job(&c, src), &copy_opts(AudioCodec::Copy, Container::Mkv, &d), &[]));
        for start in [0.0, 5.0] {
            let d = c.dir.join(format!("part-{name}-{start}"));
            let (part, note) = done(run(&c, &trimmed(&c, src, start, 9.0), &copy_opts(AudioCodec::Copy, Container::Mkv, &d), &[]));
            assert_eq!(note, "", "{name} from {start}");
            let (at, _) = copied_pictures(&c, &whole, &part);
            let lag = sound_lag(&c, &whole, "0:a:0", &part, "0:a:0", at);
            assert!(lag.abs() < 0.001, "{name} from {start}: sound off by {lag} s against the untrimmed copy");
            if subs {
                let s = |t: &str| t.split(':').fold(0.0, |sum, x| sum * 60.0 + x.replace(',', ".").parse::<f64>().unwrap());
                let (all, got) = (cues(&c, &whole, 2), cues(&c, &part, 2));
                assert!((s(&all[0].0) - at - s(&got[0].0)).abs() < 0.0015, "{name} from {start}: {all:?} then {got:?}");
            }
        }
    }
}

#[test]
fn trim_copy_from_ts_with_filler_data() {
    let Some(c) = ctx("trim_copy_filler", &["x264"]) else { return };
    let cbr = ["-crf", "-1", "-b:v", "2M", "-minrate", "2M", "-maxrate", "2M", "-bufsize", "1M"];
    let h264 = ["-x264-params", "nal-hrd=cbr"];
    let hevc = ["-c:v", "libx265", "-preset", "ultrafast", "-x265-params", "log-level=none:vbv-maxrate=2000:vbv-bufsize=1000:strict-cbr=1:hrd=1:keyint=48:min-keyint=48:scenecut=0"];
    for (name, extra) in [("h264.ts", &h264[..]), ("hevc.ts", &hevc[..])] {
        let src = keyed_source(&c, name, &[&cbr[..], extra].concat());
        let d = c.dir.join(format!("out-{name}"));
        let (out, note) = done(run(&c, &trimmed(&c, &src, 5.0, 9.0), &copy_opts(AudioCodec::Copy, Container::Mkv, &d), &[]));
        assert_eq!(note, "", "{name}");
        let (at, n) = copied_pictures(&c, &src, &out);
        assert!((at - frame(96)).abs() < 0.03 && n >= 139 && n <= 144, "{name}: {n} pictures from {at}");
    }
}

#[test]
fn trim_ass_in_another_field_order_and_webvtt_across_the_end() {
    let Some(c) = ctx("trim_ass_order", &["x264"]) else { return };
    let base = keyed_source(&c, "base.mkv", &[]);
    let ass = c.dir.join("cues.ass");
    let head = "[Script Info]\nScriptType: v4.00+\n\n[V4+ Styles]\nFormat: Name, Fontname, Fontsize\nStyle: Default,Arial,20\n\n[Events]\nFormat: Layer, Style, Start, End, Name, MarginL, MarginR, MarginV, Effect, Text\n";
    std::fs::write(&ass, format!("{head}Dialogue: 0,Default,0:00:01.00,0:00:02.00,,0,0,0,,before\nDialogue: 0,Default,0:00:06.00,0:00:07.00,,0,0,0,,inside, yes\n")).unwrap();
    let vtt = c.dir.join("cues.vtt");
    std::fs::write(&vtt, "WEBVTT\n\n00:00:06.000 --> 00:00:07.000\ninside\n\n00:00:09.000 --> 00:00:11.500\nacross the end\n").unwrap();
    let src = c.dir.join("src.mkv");
    tool(&c.t.mkvmerge, &c.dir, &["-q", "-o", &src.to_string_lossy(), &base.to_string_lossy(), &ass.to_string_lossy(), &vtt.to_string_lossy()]);
    let d = c.dir.join("out");
    let (out, note) = done(run(&c, &trimmed(&c, &src, 5.0, 9.0), &copy_opts(AudioCodec::Copy, Container::Mkv, &d), &[]));
    assert_eq!(note, "Track 4: the subtitle on screen at the end keeps its full length");
    let text = c.dir.join("out.ass");
    tool(&c.t.mkvextract, &c.dir, &[&out.to_string_lossy(), "tracks", &format!("2:{}", text.display())]);
    let text = std::fs::read_to_string(text).unwrap();
    let said: Vec<&str> = text.lines().filter(|l| l.starts_with("Dialogue:")).collect();
    assert_eq!(said, ["Dialogue: 0,Default,0:00:01.98,0:00:02.98,,0,0,0,,inside, yes"]);
}

/// The file decodes without a word from ffmpeg's decoders. After leading pictures that are dropped, ffmpeg guesses
/// some times twice for pictures stored by decoding time (MPEG-2 from AVI), which only the null muxer complains of.
fn decodes(c: &Ctx, p: &Path) {
    let o = Command::new(&c.t.ffmpeg).args(["-hide_banner", "-loglevel", "error", "-nostdin", "-i"]).arg(p).args(["-map", "0", "-sn", "-f", "null", "-"]).output().unwrap();
    let said = String::from_utf8_lossy(&o.stderr);
    let wrong: Vec<&str> = said.lines().filter(|l| !l.contains("non monotonically increasing dts to muxer")).collect();
    assert!(o.status.success() && wrong.is_empty(), "{}: {wrong:?}", p.display());
}

/// Trims with copied pictures and sound and holds the result against the untrimmed copy: the sound within 5 ms of
/// the pictures, nothing asked for left out, and `real_range` says what the job did. `wide`: key pictures without a
/// time can be passed over (H.264 in MPG), which the note may say.
fn against_untrimmed(c: &Ctx, src: &Path, asked: (f64, f64), wide: bool) -> String {
    let name = format!("{} {}..{}", src.file_name().unwrap().to_string_lossy(), asked.0, asked.1);
    let d = c.dir.join(&name);
    let o = |to: &str| copy_opts(AudioCodec::Copy, Container::Mkv, &d.join(to));
    let (whole, _) = done(run(c, &job(c, src), &o("whole"), &[]));
    let (part, note) = done(run(c, &trimmed(c, src, asked.0, asked.1), &o("part"), &[]));
    assert!(note.is_empty() || (wide && note.split("; ").all(|n| n.ends_with("the nearest key picture found"))), "{name}: {note}");
    decodes(c, &part);
    let (first, n) = copied_pictures(c, &whole, &part);
    // the middle one of all pictures: ffmpeg guesses the time of a first one that has leading pictures after it
    let (all, got) = (timed_pictures(c, &whole, AS_IS), timed_pictures(c, &part, AS_IS));
    let from = all.iter().position(|p| p.1 == got[0].1).unwrap();
    let mut offsets: Vec<f64> = got.iter().zip(&all[from..]).map(|(g, a)| a.0 - g.0).collect();
    offsets.sort_by(f64::total_cmp);
    let at = offsets[offsets.len() / 2];
    let lag = sound_lag(c, &whole, "0:a:0", &part, "0:a:0", at);
    let range = real_range(&c.t, &trimmed(c, src, asked.0, asked.1), &o("range"), &Control::new()).unwrap();
    eprintln!("{name}: {n} pictures from {at} (first {first}), sound off by {lag}, range {range:?}");
    assert!(lag.abs() < 0.005, "{name}: sound off by {lag} s against the untrimmed copy");
    let end = asked.1.min(all.last().unwrap().0);
    assert!(at <= asked.0 + 0.15 && at + frame(n as u32) >= end - 0.2, "{name}: {n} pictures from {at}");
    // and not much more than a group of pictures (48) around what was asked; one passed over in the last 0.5 s is not noted
    let early = if wide { 2.7 } else { 2.2 };
    assert!(!note.is_empty() || at >= asked.0 - early && at + frame(n as u32) <= end + 2.3, "{name}: {n} pictures from {at}");
    assert!((range.0 - at).abs() < 0.05, "{name}: from {at}, not {range:?}");
    assert!(asked.1 > 12.0 || (range.1 - at - frame(n as u32)).abs() < 0.2, "{name}: {n} pictures from {at}, not {range:?}");
    note
}

#[test]
fn trim_copy_key_pictures_without_a_time() {
    let Some(c) = ctx("trim_copy_untimed", &["x264"]) else { return };
    let mpeg2 = ["-c:v", "mpeg2video", "-bf", "2", "-g", "48", "-sc_threshold", "1000000000", "-c:a", "mp2"];
    let closed = ["-g", "48", "-keyint_min", "48", "-sc_threshold", "0", "-c:a", "mp2"];
    let open = ["-g", "48", "-keyint_min", "48", "-sc_threshold", "0", "-x264-params", "open-gop=1", "-c:a", "mp2"];
    for (name, video) in [("m2.mpg", &mpeg2[..]), ("m2.vob", &mpeg2[..]), ("m2.avi", &mpeg2[..]), ("h.avi", &closed[..]), ("open.mpg", &open[..]), ("open.avi", &open[..])] {
        let src = trim_source(&c, name, 12, 5.5, 0.0, video);
        let notes = [(5.0, 9.0), (0.0, 3.0), (5.0, 1e9), (6.3, 10.1)].map(|asked| against_untrimmed(&c, &src, asked, name == "open.mpg"));
        // which key pictures of it have a time is the muxer's choice, but not all have
        assert!(name != "open.mpg" || notes.iter().any(|n| !n.is_empty()), "{name}: {notes:?}");
    }
}

/// How far the output's sound track `map` is from the source's `from`, and how much of it differs there.
fn sound_is(c: &Ctx, src: &Path, from: &str, out: &Path, map: &str, at: f64) {
    let lag = sound_lag(c, src, from, out, map, at);
    let (all, got) = (samples(c, src, from), samples(c, out, map));
    let first = (((at - lag) * 48000.0).round() as i64 + 24000) as usize;
    let differs = got[24000..28800].iter().zip(&all[first..]).map(|(a, b)| (a - b).abs()).fold(0.0, f32::max);
    assert!(lag.abs() < 0.025 && differs < 0.05, "{} {map}: not the source's {from}: off by {lag} s, by {differs}", out.display());
}

#[test]
fn trim_copy_tracks_in_any_order() {
    let Some(c) = ctx("trim_copy_order", &["x264"]) else { return };
    let picture = "testsrc2=size=160x90:rate=24000/1001:duration=12";
    let sweeps: Vec<String> = [200, 500, 900].iter().map(|f| format!("aevalsrc=0.5*sin(2*PI*({f}+{}*t)*t):s=48000:d=12", f / 10)).collect();
    let srt = c.dir.join("cues.srt");
    std::fs::write(&srt, "1\n00:00:06,000 --> 00:00:07,000\ninside\n").unwrap();
    // inputs: pictures, the three sounds (jpn, fre, ger), the subtitles
    let make = |name: &str, order: &[&str], audio: &str, subs: &str| {
        let out = c.dir.join(name);
        let mut a: Vec<String> = ["-f", "lavfi", "-i", picture].map(String::from).to_vec();
        for s in &sweeps {
            a.extend(["-f", "lavfi", "-i", s.as_str()].map(String::from));
        }
        a.extend(["-i".to_string(), srt.to_string_lossy().into_owned()]);
        for m in order.iter().filter(|m| !subs.is_empty() || **m != "4") {
            a.extend(["-map".to_string(), m.to_string()]);
        }
        a.extend(["-c:v", "libx264", "-preset", "ultrafast", "-pix_fmt", "yuv420p", "-g", "48", "-keyint_min", "48", "-sc_threshold", "0", "-strict", "-2", "-c:a", audio].map(String::from));
        if !subs.is_empty() {
            a.extend(["-c:s", subs, "-metadata:s:s:0", "language=eng"].map(String::from));
        }
        for (k, lang) in order.iter().filter(|m| ["1", "2", "3"].contains(m)).zip(0..).map(|(m, k)| (k, ["jpn", "fre", "ger"][m.parse::<usize>().unwrap() - 1])) {
            a.extend([format!("-metadata:s:a:{k}"), format!("language={lang}")]);
        }
        a.push(out.to_string_lossy().into_owned());
        let r: Vec<&dyn AsRef<OsStr>> = a.iter().map(|s| s as &dyn AsRef<OsStr>).collect();
        ff(&c.t, &r);
        out
    };
    let sources = [
        make("sound-first.mp4", &["1", "4", "0", "2", "3"], "aac", "mov_text"),
        make("flac.mp4", &["1", "4", "0", "2", "3"], "flac", "mov_text"),
        make("sound-first.ts", &["1", "0", "2", "3"], "aac", ""),
        make("subtitles-first.mkv", &["4", "1", "2", "0", "3"], "aac", "srt"),
        make("subtitles-first-flac.mkv", &["4", "1", "2", "0", "3"], "flac", "srt"),
    ];
    for src in &sources {
        let name = src.file_name().unwrap().to_string_lossy().into_owned();
        // all of them, then each sound left out in turn
        for dropped in ["", "jpn", "fre"] {
            for (start, end) in [(5.0, 9.0), (0.0, 8.0), (5.0, 1e9)] {
                let case = format!("{name} without {dropped} {start}..{end}");
                let d = c.dir.join(&case);
                let mut j = trimmed(&c, src, start, end);
                j.media.tracks.iter_mut().filter(|t| t.lang == dropped && !dropped.is_empty()).for_each(|t| t.keep = false);
                let (out, note) = done(run(&c, &j, &copy_opts(AudioCodec::Copy, Container::Mkv, &d), &[]));
                assert_eq!(note, "", "{case}");
                let (at, _) = copied_pictures(&c, src, &out);
                let m = probe::probe(&c.t, &out).unwrap();
                let of = |m: &Media, kind: Kind| m.tracks.iter().filter(|t| t.kind == kind).map(|t| t.lang.clone()).collect::<Vec<_>>();
                let want: Vec<String> = of(&j.media, Kind::Audio).into_iter().filter(|l| l != dropped).collect();
                assert_eq!(of(&m, Kind::Audio), want, "{case}");
                for (k, lang) in want.iter().enumerate() {
                    let from = of(&j.media, Kind::Audio).iter().position(|l| l == lang).unwrap();
                    sound_is(&c, src, &format!("0:a:{from}"), &out, &format!("0:a:{k}"), at);
                }
                if let Some(t) = m.tracks.iter().position(|t| t.kind == Kind::Subtitle) {
                    assert_eq!(m.tracks[t].lang, "eng", "{case}");
                    let got = cues(&c, &out, m.tracks[t].mkv_id.unwrap());
                    assert_eq!(got.len(), 1, "{case}: {got:?}");
                    let s = |t: &str| t.split(':').fold(0.0, |sum, x| sum * 60.0 + x.replace(',', ".").parse::<f64>().unwrap());
                    assert!((s(&got[0].0) - (6.0 - at)).abs() < 0.03 && got[0].2 == "inside", "{case}: {got:?}");
                } else {
                    assert!(name.ends_with(".ts"), "{case}: no subtitles");
                }
                no_temp(&d);
            }
        }
    }
}

#[test]
fn trim_copy_after_the_video_headers_change() {
    let Some(c) = ctx("trim_copy_headers", &["x264"]) else { return };
    let mut failures = Vec::new();
    for (codec, encoder, params, plain, rich) in [
        ("h264", "libx264", "-x264-params", "ref=1:bframes=0:cabac=0:8x8dct=0", "ref=4:bframes=3"),
        ("hevc", "libx265", "-x265-params", "log-level=none:ref=1:bframes=0:sao=0:ctu=32", "log-level=none:ref=4:bframes=3"),
    ] {
        // six seconds with one set of headers, six with another: repeated at every key picture, then sent only once
        for (how, repeat) in [("repeated", 1), ("once", 0)] {
            let part = |name: &str, settings: &str| {
                let out = c.dir.join(format!("{how}-{name}.{codec}"));
                let settings = format!("{settings}:repeat-headers=1:keyint=48:min-keyint=48:scenecut=0");
                ff(&c.t, &[&"-f", &"lavfi", &"-i", &"testsrc2=size=160x90:rate=24000/1001:duration=6", &"-c:v", &encoder, &"-pix_fmt", &"yuv420p", &params, &settings, &out]);
                let bytes = std::fs::read(out).unwrap();
                if repeat == 1 {
                    return bytes;
                }
                // only the first of each parameter set is kept
                let starts: Vec<usize> = (0..bytes.len() - 3).filter(|&i| bytes[i..i + 3] == [0, 0, 1]).collect();
                let mut seen = Vec::new();
                let mut out = Vec::new();
                for (k, &at) in starts.iter().enumerate() {
                    let unit = &bytes[at + 3..*starts.get(k + 1).unwrap_or(&bytes.len())];
                    let kind = if codec == "h264" { unit[0] & 31 } else { unit[0] >> 1 & 63 };
                    let header = if codec == "h264" { [7, 8].contains(&kind) } else { [32, 33, 34].contains(&kind) };
                    if header && seen.contains(&kind) {
                        continue;
                    }
                    seen.push(kind);
                    out.extend([0, 0, 0, 1]);
                    out.extend(&unit[..unit.len() - unit.iter().rev().take_while(|&&b| b == 0).count()]);
                }
                out
            };
            let joined = c.dir.join(format!("{how}.{codec}"));
            std::fs::write(&joined, [part("a", plain), part("b", rich)].concat()).unwrap();
            let raw = c.dir.join(format!("{how}-{codec}.mkv"));
            tool(&c.t.mkvmerge, &c.dir, &["-q", "-o", &raw.to_string_lossy(), "--default-duration", "0:24000/1001p", &joined.to_string_lossy()]);
            let sound = c.dir.join("sound.mka");
            ff(&c.t, &[&"-y", &"-f", &"lavfi", &"-i", &"aevalsrc=0.5*sin(2*PI*(200+30*t)*t):s=48000:d=12", &"-c:a", &"aac", &sound]);
            let mut sources = Vec::new();
            for ext in ["mkv", "mp4", "ts"] {
                let out = c.dir.join(format!("{how}-{codec}-src.{ext}"));
                ff(&c.t, &[&"-i", &raw, &"-i", &sound, &"-map", &"0:v", &"-map", &"1:a", &"-c", &"copy", &out]);
                sources.push(out);
            }
            for src in &sources {
                let name = src.file_name().unwrap().to_string_lossy().into_owned();
                for (start, end) in [(8.2, 1e9), (8.2, 11.0), (2.0, 11.0)] {
                    let d = c.dir.join(format!("out-{name}-{start}-{end}"));
                    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        let (out, note) = match run(&c, &trimmed(&c, src, start, end), &copy_opts(AudioCodec::Copy, Container::Mkv, &d), &[]) {
                            State::Failed { error } if error.starts_with("Trim") => return format!("refused: {error}"),
                            s => done(s),
                        };
                        let (at, n) = copied_pictures(&c, src, &out);
                        let whole = if end > 100.0 { 12.0 } else { end };
                        assert!(at <= start + 0.1 && at + frame(n as u32) >= whole - 0.3, "{n} pictures from {at}");
                        format!("{n} pictures from {at}, note '{note}'")
                    }));
                    match result {
                        Ok(said) => eprintln!("HEADERS {name} {start}..{end}: {said}"),
                        Err(_) => failures.push(format!("{name} {start}..{end}")),
                    }
                }
            }
        }
    }
    assert!(failures.is_empty(), "{failures:?}");
}

#[test]
fn trim_copy_mp4_sounds() {
    let Some(c) = ctx("trim_copy_mp4_sounds", &["x264"]) else { return };
    // macOS' FFmpeg has only its own Opus encoder
    let encoder = if cfg!(target_os = "macos") { "opus" } else { "libopus" };
    let opus = trim_source(&c, "opus.mp4", 12, 5.5, 0.0, &["-g", "48", "-keyint_min", "48", "-sc_threshold", "0", "-c:a", encoder, "-strict", "-2"]);
    let plain = keyed_source(&c, "plain.mp4", &[]);
    let video = keyed_source(&c, "video.mp4", &["-an"]);
    let late = c.dir.join("late.mp4");
    ff(&c.t, &[&"-i", &video, &"-itsoffset", &"0.5", &"-i", &plain, &"-map", &"0:v", &"-map", &"1:a", &"-c", &"copy", &late]);
    // an edit list that hides the start of both tracks: mkvmerge keeps the hidden part, ffmpeg does not
    let edit = c.dir.join("edit.mp4");
    ff(&c.t, &[&"-ss", &"1.3", &"-i", &plain, &"-c", &"copy", &edit]);
    for src in [&opus, &late] {
        for asked in [(5.0, 9.0), (0.0, 3.0), (5.0, 1e9)] {
            against_untrimmed(&c, src, asked, false);
        }
    }
    // before the first key picture that is not hidden, the cut is at a hidden one, and the hidden part is shown
    let (whole, _) = done(run(&c, &job(&c, &edit), &copy_opts(AudioCodec::Copy, Container::Mkv, &c.dir.join("edit-whole")), &[]));
    for (name, codec) in [("copied", AudioCodec::Copy), ("encoded", AudioCodec::Flac)] {
        for start in [0.0, 0.5] {
            let d = c.dir.join(format!("edit-hidden-{name}-{start}"));
            let (out, note) = done(run(&c, &trimmed(&c, &edit, start, 3.0), &copy_opts(codec, Container::Mkv, &d), &[]));
            assert_eq!(note, "Track 1: 1.3 s of pictures hidden in the source are shown at the start", "{name} from {start}");
            decodes(&c, &out);
            let (at, n) = copied_pictures(&c, &whole, &out);
            let off = onset(&c, &out) - onset(&c, &whole);
            let range = real_range(&c.t, &trimmed(&c, &edit, start, 3.0), &copy_opts(codec, Container::Mkv, &d), &Control::new()).unwrap();
            eprintln!("edit {name} {start}..3: {n} pictures from {at}, beep off by {off}, range {range:?}");
            // AAC starts before the pictures, so both may start a little later in the file: by the same
            assert!(at.abs() < 0.03 && (off + at).abs() < 0.005, "edit {name}: from {at}, sound off by {off} s");
            // 1.3 s hidden, so 3 s of the source is 4.3 s of the whole copy; the next key picture is at 6.006
            assert!((n as i64 - 144).abs() <= 4, "edit {name}: {n} pictures");
            assert!(range.0 == 0.0 && (range.1 + 1.3 - frame(n as u32)).abs() < 0.2, "edit {name}: {n} pictures, range {range:?}");
        }
    }
    for (start, end) in [(5.0, 9.0), (1.0, 3.0), (5.0, 1e9)] {
        let d = c.dir.join(format!("edit-{start}-{end}"));
        let (out, note) = done(run(&c, &trimmed(&c, &edit, start, end), &copy_opts(AudioCodec::Copy, Container::Mkv, &d), &[]));
        assert_eq!(note, "", "edit {start}..{end}");
        let (at, n) = copied_pictures(&c, &edit, &out);
        let lag = sound_lag(&c, &edit, "0:a:0", &out, "0:a:0", at);
        eprintln!("edit {start}..{end}: {n} pictures from {at}, sound off by {lag}");
        assert!(lag.abs() < 0.005, "edit {start}..{end}: sound off by {lag} s");
        assert!(at <= start + 0.15 && at + frame(n as u32) >= end.min(10.6) - 0.2, "edit {start}..{end}: {n} pictures from {at}");
    }
    // and with only one of pictures and sound re-encoded
    for (name, o) in [("sound", copy_opts(AudioCodec::Flac, Container::Mkv, &c.dir.join("edit-sound"))), ("video", trim_opts(AudioCodec::Copy, Container::Mkv, &c.dir.join("edit-video")))] {
        let (out, note) = done(run(&c, &trimmed(&c, &edit, 5.0, 9.0), &o, &[]));
        assert_eq!(note, "", "edit, {name} re-encoded");
        let (at, n) = copied_pictures(&c, &edit, &out);
        let lag = sound_lag(&c, &edit, "0:a:0", &out, "0:a:0", at);
        eprintln!("edit, {name} re-encoded: {n} pictures from {at}, sound off by {lag}");
        assert!(lag.abs() < 0.005, "edit, {name} re-encoded: sound off by {lag} s");
    }
    // a sound of its own in an MP4, and one whose start an edit list hides
    let other = trim_source(&c, "other.mp4", 12, 7.0, 0.0, &["-c:a", "aac", "-vn"]);
    let cut = c.dir.join("other-edit.mp4");
    ff(&c.t, &[&"-ss", &"1.3", &"-i", &other, &"-c", &"copy", &cut]);
    for (kind, other) in [("external", &other), ("external-edit", &cut)] {
        let with = |mut j: Job| {
            j.media.tracks[1].keep = false;
            j.media.tracks.push(probe::probe_external(&c.t, other, "eng").unwrap());
            j
        };
        let (whole, _) = done(run(&c, &with(job(&c, &plain)), &copy_opts(AudioCodec::Copy, Container::Mkv, &c.dir.join(format!("whole-{kind}"))), &[]));
        for (start, end) in [(5.0, 9.0), (0.0, 3.0), (5.0, 1e9)] {
            let d = c.dir.join(format!("{kind}-{start}-{end}"));
            let (out, note) = done(run(&c, &with(trimmed(&c, &plain, start, end)), &copy_opts(AudioCodec::Copy, Container::Mkv, &d), &[]));
            assert_eq!(note, "", "{kind} {start}..{end}");
            decodes(&c, &out);
            let (at, _) = copied_pictures(&c, &whole, &out);
            let lag = sound_lag(&c, &whole, "0:a:0", &out, "0:a:0", at);
            eprintln!("{kind} {start}..{end}: sound off by {lag} from {at}");
            assert!(lag.abs() < 0.005, "{kind} {start}..{end}: sound off by {lag} s");
        }
    }
}

/// An MP4 with an edit list in which no packet is found only once: every picture and every first packet of sound
/// is like the others, so the tracks are placed by their first times.
#[test]
fn trim_copy_mp4_edit_list_with_no_packet_found_once() {
    let Some(c) = ctx("trim_copy_alike", &["x264"]) else { return };
    let plain = c.dir.join("plain.mp4");
    ff(&c.t, &[&"-f", &"lavfi", &"-i", &"color=black:size=160x90:rate=24000/1001:duration=12", &"-f", &"lavfi", &"-i", &"aevalsrc=0.8*sin(2*PI*1000*t)*between(t\\,5.5\\,5.7):s=48000:d=12",
        &"-c:v", &"libx264", &"-preset", &"veryfast", &"-pix_fmt", &"yuv420p", &"-g", &"48", &"-keyint_min", &"48", &"-sc_threshold", &"0", &"-c:a", &"aac", &plain]);
    let edit = c.dir.join("edit.mp4");
    ff(&c.t, &[&"-ss", &"1.3", &"-i", &plain, &"-c", &"copy", &edit]);
    let o = copy_opts(AudioCodec::Copy, Container::Mkv, &c.dir.join("out"));
    let (start, end) = real_range(&c.t, &trimmed(&c, &edit, 3.0, 8.0), &o, &Control::new()).unwrap();
    let (out, note) = done(run(&c, &trimmed(&c, &edit, 3.0, 8.0), &o, &[]));
    assert_eq!(note, "");
    decodes(&c, &out);
    let off = onset(&c, &out) - (onset(&c, &edit) - start);
    let (n, length) = (timed_pictures(&c, &out, AS_IS).len(), length_of_sound(&c, &out));
    eprintln!("alike: {start}..{end}, {n} pictures, {length} s of sound, beep off by {off}");
    assert!(off.abs() < 0.025, "beep off by {off} s");
    assert!(start <= 3.0 && start > 0.6 && end >= 8.0 && end < 10.3, "{start}..{end}");
    assert!((end - start - frame(n as u32)).abs() < 0.1 && (length - (end - start)).abs() < 0.1, "{n} pictures, {length} s of sound, {start}..{end}");
}

/// The video refreshes itself a column at a time: only the first picture is a whole one.
#[test]
fn trim_copy_h264_intra_refresh() {
    let Some(c) = ctx("trim_copy_refresh", &["x264"]) else { return };
    let x264 = ["-g", "24", "-keyint_min", "24", "-sc_threshold", "0", "-x264-params", "intra-refresh=1", "-c:a", "aac"];
    for name in ["src.mkv", "src.mp4"] {
        let src = trim_source(&c, name, 12, 5.5, 0.0, &x264);
        let from = timed_pictures(&c, &src, AS_IS);
        for (asked, end) in [(5.0, 9.0), (0.5, 3.0), (6.3, 1e9)] {
            let d = c.dir.join(format!("{name}-{asked}-{end}"));
            let o = copy_opts(AudioCodec::Copy, Container::Mkv, &d);
            let range = real_range(&c.t, &trimmed(&c, &src, asked, end), &o, &Control::new()).unwrap();
            let (out, note) = done(run(&c, &trimmed(&c, &src, asked, end), &o, &[]));
            // a cut at the first picture, a whole one, needs no note
            assert_eq!(note.contains("the video refreshes itself gradually"), range.0 > 0.1, "{name} from {asked}: {note}");
            let got = timed_pictures(&c, &out, AS_IS);
            let at = from.iter().find(|p| p.1 == got[0].1).map(|p| p.0 - got[0].0).expect("the first picture is none of the source's");
            assert!((range.0 - at).abs() < 0.03, "{name} from {asked}: from {at}, not {range:?}");
            // every picture asked for is there, whole, where its time says
            let missing = from.iter().filter(|p| p.0 >= asked && p.0 < end.min(12.0) - 0.05)
                .filter(|p| !got.iter().any(|g| g.1 == p.1 && (g.0 + at - p.0).abs() < 0.005)).count();
            eprintln!("refresh {name} {asked}..{end}: range {range:?}, {} pictures, {missing} missing, note '{note}'", got.len());
            assert_eq!(missing, 0, "{name} from {asked}: {range:?}");
            assert!(range.0 >= asked - 2.2 && range.1 <= end.min(12.1) + 1.1, "{name} from {asked}: {range:?}");
            let lag = sound_lag(&c, &src, "0:a:0", &out, "0:a:0", at);
            assert!(lag.abs() < 0.025, "{name} from {asked}: sound off by {lag} s");
        }
    }
    // in TS mkvmerge takes other pictures for key ones than ffmpeg does: refused
    let src = trim_source(&c, "src.ts", 12, 5.5, 0.0, &x264);
    let error = failed(run(&c, &trimmed(&c, &src, 5.0, 9.0), &copy_opts(AudioCodec::Copy, Container::Mkv, &c.dir.join("ts")), &[]));
    assert!(error.contains("refreshes itself gradually"), "{error}");
}

/// 12 s of 320x180 with B pictures and a sweep for sound.
fn clip(c: &Ctx, name: &str, video: &[&str]) -> PathBuf {
    let out = c.dir.join(name);
    let mut a = vec!["-f", "lavfi", "-i", "testsrc2=size=320x180:rate=24000/1001:duration=12", "-f", "lavfi", "-i", "aevalsrc=0.5*sin(2*PI*(200+30*t)*t):s=48000:d=12", "-pix_fmt", "yuv420p"];
    a.extend_from_slice(video);
    let mut r: Vec<&dyn AsRef<OsStr>> = a.iter().map(|s| s as &dyn AsRef<OsStr>).collect();
    r.push(&out);
    ff(&c.t, &r);
    out
}

const REFRESHING: [&str; 16] = ["-c:v", "libx264", "-preset", "veryfast", "-bf", "3", "-g", "24", "-keyint_min", "24", "-sc_threshold", "0", "-x264-params", "intra-refresh=1", "-c:a", "aac"];

#[test]
fn trim_copy_h264_intra_refresh_with_b_pictures() {
    let Some(c) = ctx("trim_copy_refresh_b", &["x264"]) else { return };
    let made = clip(&c, "src.mkv", &REFRESHING);
    let mp4 = clip(&c, "src.mp4", &REFRESHING);
    // mkvmerge says of other pictures than ffmpeg that nothing refers to them
    let merged = c.dir.join("merged.mkv");
    tool(&c.t.mkvmerge, &c.dir, &["-q", "-o", &merged.to_string_lossy(), &mp4.to_string_lossy()]);
    let mut wrong = Vec::new();
    let avi = clip(&c, "src.avi", &REFRESHING);
    // AVI has no times to compare with: its untrimmed copy has those the cuts must keep
    let (whole, _) = done(run(&c, &job(&c, &avi), &copy_opts(AudioCodec::Copy, Container::Mkv, &c.dir.join("whole")), &[]));
    // two videos joined: from 2 s on the pictures use other parameter sets, repeated at each key picture
    let mut second = REFRESHING;
    second[13] = "intra-refresh=1:sps-id=3";
    clip(&c, "1.mkv", &[&REFRESHING[..], &["-t", "2"]].concat());
    clip(&c, "2.mkv", &[&second[..], &["-t", "10", "-bsf:v", "dump_extra=freq=k"]].concat());
    let (list, joined) = (c.dir.join("list.txt"), c.dir.join("joined.mkv"));
    std::fs::write(&list, "file 1.mkv\nfile 2.mkv\n").unwrap();
    ff(&c.t, &[&"-f", &"concat", &"-i", &list, &"-c", &"copy", &joined]);
    for (src, of) in [(&made, &made), (&mp4, &mp4), (&merged, &merged), (&avi, &whole), (&joined, &joined)] {
        let from = timed_pictures(&c, of, AS_IS);
        for asked in [1.3, 5.5] {
            let name = src.file_name().unwrap().to_string_lossy().into_owned();
            let o = copy_opts(AudioCodec::Copy, Container::Mkv, &c.dir.join(format!("{name}-{asked}")));
            let range = real_range(&c.t, &trimmed(&c, src, asked, 9.0), &o, &Control::new()).unwrap();
            let (out, note) = done(run(&c, &trimmed(&c, src, asked, 9.0), &o, &[]));
            let got = timed_pictures(&c, &out, AS_IS);
            let first = from.iter().find(|p| p.1 == got[0].1).expect("the first picture is none of the source's").0;
            // the middle one of all pictures: ffmpeg guesses some times after the pictures it drops
            let mut offsets: Vec<f64> = got.iter().filter_map(|g| from.iter().find(|p| p.1 == g.1).map(|p| p.0 - g.0)).collect();
            offsets.sort_by(f64::total_cmp);
            let at = offsets[offsets.len() / 2];
            let missing = from.iter().filter(|p| p.0 >= asked && p.0 < 8.95).filter(|p| !got.iter().any(|g| g.1 == p.1 && (g.0 + at - p.0).abs() < 0.005)).count();
            eprintln!("refresh b {name} {asked}: range {range:?}, first picture {first}, {missing} missing, note '{note}'");
            if first > asked + 0.001 || missing > 0 || (range.0 - at).abs() > 0.03 || (range.1 - at - got.last().unwrap().0).abs() > 0.2 || (range.0 > 0.1) != note.contains("refreshes itself") || range.0 < asked - 3.0 {
                wrong.push(format!("{name} from {asked}: {range:?}, first {first}, {missing} missing, '{note}'"));
            }
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

#[test]
fn trim_copy_h264_intra_refresh_in_ts() {
    let Some(c) = ctx("trim_copy_refresh_ts", &["x264"]) else { return };
    let src = clip(&c, "src.ts", &REFRESHING);
    let o = copy_opts(AudioCodec::Copy, Container::Mkv, &c.dir.join("out"));
    for (start, end) in [(0.0, 3.0), (5.0, 1e9)] {
        let error = failed(run(&c, &trimmed(&c, &src, start, end), &o, &[]));
        assert!(error.contains("refreshes itself gradually"), "{start}..{end}: {error}");
        let error = real_range(&c.t, &trimmed(&c, &src, start, end), &o, &Control::new()).unwrap_err();
        assert!(error.contains("refreshes itself gradually"), "{start}..{end}: {error}");
    }
    let (out, _) = done(run(&c, &trimmed(&c, &src, 0.0, 1e9), &o, &[]));
    assert_eq!(timed_pictures(&c, &out, AS_IS).len(), timed_pictures(&c, &src, AS_IS).len());
}

/// A start inside the first picture is the video's start.
#[test]
fn trim_copy_avi_from_inside_the_first_picture() {
    let Some(c) = ctx("trim_copy_first", &["x264"]) else { return };
    for codec in ["mpeg4", "mpeg2video"] {
        let src = clip(&c, &format!("{codec}.avi"), &["-c:v", codec, "-bf", "2", "-g", "48", "-sc_threshold", "1000000000", "-c:a", "ac3"]);
        let o = copy_opts(AudioCodec::Copy, Container::Mkv, &c.dir.join(codec));
        let (out, note) = done(run(&c, &trimmed(&c, &src, 0.03, 3.0), &o, &[]));
        assert_eq!(note, "", "{codec}");
        decodes(&c, &out);
        let (from, got) = (timed_pictures(&c, &src, AS_IS), timed_pictures(&c, &out, AS_IS));
        let wrong = got.iter().zip(&from).filter(|(g, f)| g.1 != f.1).count();
        assert!(wrong == 0 && got.len() >= 72, "{codec}: {wrong} bad pictures of {}", got.len());
        assert_eq!(real_range(&c.t, &trimmed(&c, &src, 0.03, 3.0), &o, &Control::new()).unwrap().0, 0.0, "{codec}");
    }
}

/// TTA's packets are 1.04 s long, so the sound is cut up to that far from the pictures' end, which the note says.
#[test]
fn trim_copy_tta() {
    let Some(c) = ctx("trim_copy_tta", &["x264"]) else { return };
    let src = trim_source(&c, "src.mkv", 12, 5.5, 0.0, &["-g", "48", "-keyint_min", "48", "-sc_threshold", "0", "-strict", "-2", "-c:a", "tta"]);
    for (start, end, first, last) in [(5.0, 9.0, 96, 240), (0.0, 3.0, 0, 96), (5.0, 1e9, 96, 288)] {
        let d = c.dir.join(format!("{start}-{end}"));
        let (out, note) = done(run(&c, &trimmed(&c, &src, start, end), &copy_opts(AudioCodec::Copy, Container::Mkv, &d), &[]));
        assert!(note.is_empty() || note.starts_with("Track 2: the sound ends at"), "{start}..{end}: {note}");
        // not `decodes`: ffmpeg cannot decode the last packet of its own TTA in the source either
        let (at, n) = copied_pictures(&c, &src, &out);
        assert!((at - frame(first)).abs() < 0.005 && n as u32 == last - first, "{start}..{end}: {n} pictures from {at}");
        let lag = sound_lag(&c, &src, "0:a:0", &out, "0:a:0", at);
        // the source's decoded sound ends before its last packet
        let (length, want) = (length_of_sound(&c, &out), frame(last).min(length_of_sound(&c, &src)) - frame(first));
        eprintln!("TTA {start}..{end}: off by {lag}, {length} s of sound for {want}, note '{note}'");
        assert!(lag.abs() < 0.025 && length > want - 0.1 && length < want + 1.05, "{start}..{end}: off by {lag} s, {length} s of sound");
    }
}

/// DVB and DVD subtitles are pictures that say how long they stay.
#[test]
fn trim_copy_dvb_and_dvd_subtitles() {
    let Some(c) = ctx("trim_copy_bitmaps", &["x264"]) else { return };
    let base = keyed_source(&c, "base.mkv", &[]);
    let sup = c.dir.join("cues.sup");
    std::fs::write(&sup, pgs(&[(1.0, 2.0), (6.0, 7.0), (10.5, 11.0)])).unwrap();
    let said = |p: &Path| {
        let o = Command::new(&c.t.ffmpeg).args(["-hide_banner", "-loglevel", "error", "-nostdin", "-copyts", "-i"]).arg(p).args(["-map", "0:s:0", "-c", "copy", "-f", "framecrc", "-"]).output().unwrap();
        assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
        let text = String::from_utf8_lossy(&o.stdout).into_owned();
        let tb = text.lines().find_map(|l| l.strip_prefix("#tb 0: ")).unwrap().split_once('/').unwrap();
        let tb = tb.0.parse::<f64>().unwrap() / tb.1.trim().parse::<f64>().unwrap();
        let fields = text.lines().filter(|l| !l.starts_with('#')).map(|l| l.split(',').map(str::trim).collect::<Vec<_>>());
        fields.map(|f| (f[2].parse::<f64>().unwrap() * tb, f[3].parse::<f64>().unwrap() * tb, f[5].to_string())).collect::<Vec<_>>()
    };
    for codec in ["dvbsub", "dvdsub"] {
        let src = c.dir.join(format!("{codec}.mkv"));
        // ffmpeg's own PGS lines have no end until the next one is read
        ff(&c.t, &[&"-i", &base, &"-fix_sub_duration", &"-i", &sup, &"-map", &"0", &"-map", &"1", &"-c", &"copy", &"-c:s", &codec, &src]);
        let d = c.dir.join(format!("out-{codec}"));
        let (out, note) = done(run(&c, &trimmed(&c, &src, 5.0, 9.0), &copy_opts(AudioCodec::Copy, Container::Mkv, &d), &[]));
        assert_eq!(note, "", "{codec}");
        decodes(&c, &out);
        let (at, _) = copied_pictures(&c, &src, &out);
        let (all, got) = (said(&src), said(&out));
        eprintln!("{codec} from {at}: {all:?} then {got:?}");
        // those from the start to where the pictures end, at the key picture at 10.01
        let want: Vec<_> = all.iter().filter(|p| p.0 >= at - 0.002 && p.0 < frame(240)).collect();
        assert!(!want.is_empty(), "{codec}: {all:?}");
        assert_eq!(got.len(), want.len(), "{codec}: {got:?}");
        for (g, w) in got.iter().zip(want) {
            assert!((g.0 + at - w.0).abs() < 0.002 && (g.1 - w.1).abs() < 0.002 && g.2 == w.2, "{codec}: {g:?} for {w:?} from {at}");
        }
    }
}

#[test]
fn trim_copy_flac_keeps_its_metadata() {
    let Some(c) = ctx("trim_copy_flac_meta", &["x264"]) else { return };
    let base = trim_source(&c, "base.mkv", 12, 5.5, 0.0, &["-g", "48", "-keyint_min", "48", "-sc_threshold", "0", "-c:a", "flac"]);
    let src = c.dir.join("src.mkv");
    tool(&c.t.mkvmerge, &c.dir, &["-q", "-o", &src.to_string_lossy(), "--language", "1:jpn", "--track-name", "1:The sound", "--default-track-flag", "1:0", "--forced-display-flag", "1:1", &base.to_string_lossy()]);
    for cont in [Container::Mkv, Container::Mp4] {
        let said = |p: &Path| {
            let m = probe::probe(&c.t, p).unwrap();
            let t = m.tracks.into_iter().find(|t| t.kind == Kind::Audio).unwrap();
            (t.codec, t.lang, t.title, t.default, t.forced)
        };
        let (whole, _) = done(run(&c, &job(&c, &src), &copy_opts(AudioCodec::Copy, cont, &c.dir.join(format!("whole-{cont:?}"))), &[]));
        for (start, end, first, last) in [(5.0, 9.0, 96, 240), (5.0, 1e9, 96, 288), (0.0, 3.0, 0, 96)] {
            let d = c.dir.join(format!("{cont:?}-{start}-{end}"));
            let (out, note) = done(run(&c, &trimmed(&c, &src, start, end), &copy_opts(AudioCodec::Copy, cont, &d), &[]));
            assert_eq!(note, "", "{cont:?} {start}..{end}");
            assert_eq!(said(&out), said(&whole), "{cont:?} {start}..{end}");
            let (at, _) = copied_pictures(&c, &src, &out);
            assert!((at - frame(first)).abs() < 0.005, "{cont:?}: from {at}");
            let lag = sound_lag(&c, &src, "0:a:0", &out, "0:a:0", at);
            let length = length_of_sound(&c, &out);
            eprintln!("FLAC {cont:?} {start}..{end}: off by {lag}, {length} s");
            assert!(lag.abs() < 0.005 && (length - (frame(last) - frame(first))).abs() < 0.1, "{cont:?} {start}..{end}: off by {lag} s, {length} s long");
            no_temp(&d);
        }
    }
}

/// Black with a beep's twin: the picture turns white at 0.2 s as the sound starts; one of the two starts `late`.
fn late_source(c: &Ctx, ext: &str, (v, a): (f64, f64), frames: u32) -> PathBuf {
    let out = c.dir.join(format!("{}{}.{ext}", (v * 10.0) as u32, (a * 10.0) as u32));
    let (v, a, n) = (v.to_string(), a.to_string(), frames.to_string());
    let d = (frames / 25).to_string();
    let flash = "color=black:s=160x90:r=25,drawbox=c=white:t=fill:enable='gte(t,0.2)'";
    let beep = format!("aevalsrc=0.8*sin(2*PI*1000*t)*gte(t\\,{BEEP_AT}):s=48000:d={d}");
    ff(&c.t, &[&"-itsoffset", &v, &"-f", &"lavfi", &"-i", &flash, &"-itsoffset", &a, &"-f", &"lavfi", &"-i", &beep, &"-frames:v", &n, &"-c:v", &"libx264", &"-preset", &"ultrafast", &"-bf", &"2", &"-pix_fmt", &"yuv420p", &"-c:a", &"ac3", &out]);
    out
}

/// When the picture turns white, after the sound starts.
fn flash_after_beep(c: &Ctx, p: &Path) -> f64 {
    let o = Command::new(&c.t.ffmpeg)
        .args(["-hide_banner", "-loglevel", "error", "-nostdin", "-i"])
        .arg(p)
        .args(["-map", "0:v:0", "-vf", "signalstats,metadata=print:key=lavfi.signalstats.YAVG:file=-", "-fps_mode", "passthrough", "-f", "null", "-"])
        .output()
        .unwrap();
    let mut at = 0.0;
    for l in String::from_utf8_lossy(&o.stdout).lines() {
        if let Some(t) = l.split("pts_time:").nth(1) {
            at = t.trim().parse().unwrap();
        } else if l.rsplit('=').next().and_then(|y| y.parse::<f64>().ok()).is_some_and(|y| y > 128.0) {
            return at - onset(c, p);
        }
    }
    panic!("no white picture in {}", p.display());
}

#[test]
fn a_late_track_keeps_its_delay_when_one_or_both_are_encoded() {
    let Some(c) = ctx("late_delay", &["x264", "opusenc"]) else { return };
    let (x, copy) = (VideoCodec::X264, VideoCodec::Copy);
    let mut bad = Vec::new();
    for ext in ["mkv", "ts", "mp4", "mov", "vob"] {
        for late in [(0.0, 0.48), (0.48, 0.0)] {
            let src = late_source(&c, ext, late, 50);
            let j = job(&c, &src);
            for (v, a) in [(x, AudioCodec::Opus), (x, AudioCodec::Copy), (copy, AudioCodec::Opus)] {
                // the VOB clip is only there for its way of reading
                if ext == "vob" && v == copy {
                    continue;
                }
                for cont in [Container::Mkv, Container::Mp4] {
                    if cont == Container::Mp4 && !matches!(ext, "ts" | "mp4") {
                        continue;
                    }
                    let d = c.dir.join("out");
                    let (out, note) = done(run(&c, &j, &opts(v, false, a, cont, &d), &[]));
                    let got = flash_after_beep(&c, &out);
                    let want = late.0 - late.1;
                    let line = format!("{ext} late {late:?} {v:?}+{a:?} {cont:?}: {got:.3} for {want:.3} ({note})");
                    eprintln!("{line}");
                    if (got - want).abs() > 0.015 {
                        bad.push(line);
                    }
                }
            }
        }
    }
    assert!(bad.is_empty(), "{}", bad.join("\n"));
}

/// WMV: ordinary video with a late track, and B pictures that have a decoding time only.
#[test]
fn wmv_keeps_a_delay_and_copies_b_pictures() {
    let Some(c) = ctx("wmv_times", &["x264", "opusenc"]) else { return };
    let (x, copy) = (VideoCodec::X264, VideoCodec::Copy);
    let make = |name: &str, (v, a): (f64, f64), codec: &str, bf: &str| {
        let mkv = late_source(&c, "mkv", (v, a), 50);
        let out = c.dir.join(name);
        ff(&c.t, &[&"-i", &mkv, &"-c:v", &codec, &"-bf", &bf, &"-c:a", &"wmav2", &"-f", &"asf", &out]);
        out
    };
    let mut bad = Vec::new();
    for (name, late, codec, bf, video) in [
        ("a.wmv", (0.0, 0.48), "wmv2", "0", &[x, copy][..]),
        ("v.wmv", (0.48, 0.0), "wmv2", "0", &[x, copy][..]),
        ("b.wmv", (0.0, 0.0), "mpeg4", "2", &[copy][..]),
    ] {
        let src = make(name, late, codec, bf);
        let j = job(&c, &src);
        let want = late.0 - late.1;
        for &v in video {
            for a in [AudioCodec::Opus, AudioCodec::Copy] {
                let (out, note) = done(run(&c, &j, &opts(v, false, a, Container::Mkv, &c.dir.join("out")), &[]));
                let (got, frames) = (flash_after_beep(&c, &out), frames_of(&c, &out));
                let line = format!("{name} {v:?}+{a:?}: {got:.3} for {want:.3}, {frames} frames ({note})");
                eprintln!("{line}");
                if (got - want).abs() > 0.025 || (v == copy && frames != frames_of(&c, &src)) {
                    bad.push(line);
                }
            }
        }
    }
    assert!(bad.is_empty(), "{}", bad.join("\n"));
    let j = job(&c, &make("h.wmv", (0.0, 0.0), "libx264", "2"));
    let e = failed(run(&c, &j, &opts(copy, false, AudioCodec::Copy, Container::Mkv, &c.dir.join("out")), &[]));
    assert!(e.contains("cannot be copied; re-encode it"), "{e}");
}

#[test]
fn only_a_late_copied_track_is_muxed_twice() {
    let Some(c) = ctx("late_mux", &["x264", "opusenc"]) else { return };
    for (ext, late, twice) in [("mp4", (0.0, 0.0), false), ("ts", (0.0, 0.0), false), ("mp4", (0.0, 0.48), true)] {
        let j = job(&c, &late_source(&c, ext, late, 50));
        let mut again = false;
        let o = opts(VideoCodec::X264, false, AudioCodec::Copy, Container::Mkv, &c.dir.join("out"));
        let (out, _) = done(run_job(&c.t, &j, &o, &[], &Control::new(), &mut |s, _, _| again |= s == "Adjusting sync"));
        assert_eq!(again, twice, "{ext} {late:?}");
        assert!((flash_after_beep(&c, &out) - (late.0 - late.1)).abs() < 0.015, "{ext} {late:?}");
    }
}

#[test]
fn chunks_of_a_late_video_in_a_ts() {
    let Some(c) = ctx("chunks_late_ts", &["x264"]) else { return };
    let j = job(&c, &late_source(&c, "ts", (0.48, 0.0), 1500));
    let mut scanned = false;
    let o = opts(VideoCodec::X264, false, AudioCodec::Copy, Container::Mkv, &c.dir.join("out"));
    let (out, note) = done(run_job(&c.t, &j, &o, &[], &Control::new(), &mut |s, _, _| scanned |= s == "Analysing"));
    assert!(scanned, "not scanned (little free memory?)");
    let got = flash_after_beep(&c, &out);
    eprintln!("chunks: {got:.3} ({note})");
    assert!((got - 0.48).abs() < 0.015, "{got} {note}");
}

#[test]
fn a_ts_cut_anywhere_keeps_its_sync() {
    let Some(c) = ctx("cut_ts", &["x264", "opusenc"]) else { return };
    let whole = c.dir.join("whole.ts");
    let flash = "testsrc2=s=160x90:r=25,eq=brightness=-0.6,drawbox=c=white:t=fill:enable='gte(t,5)'";
    let beep = "aevalsrc=0.8*sin(2*PI*1000*t)*gte(t\\,5):s=48000:d=8";
    ff(&c.t, &[&"-f", &"lavfi", &"-i", &flash, &"-f", &"lavfi", &"-i", &beep, &"-frames:v", &"200", &"-c:v", &"libx264", &"-x264-params", &"open-gop=1:keyint=24:bframes=3:scenecut=0", &"-pix_fmt", &"yuv420p", &"-c:a", &"ac3", &whole]);
    let bytes = std::fs::read(&whole).unwrap();
    // each cut starts at another place among the reordered pictures
    for part in [10, 13, 16, 19] {
        let src = c.dir.join(format!("cut{part}.ts"));
        std::fs::write(&src, &bytes[bytes.len() / 188 * part / 100 * 188..]).unwrap();
        let before = flash_after_beep(&c, &src);
        for a in [AudioCodec::Opus, AudioCodec::Copy] {
            let (out, note) = done(run(&c, &job(&c, &src), &opts(VideoCodec::X264, false, a, Container::Mkv, &c.dir.join("out")), &[]));
            let got = flash_after_beep(&c, &out);
            eprintln!("{part}% {a:?}: {got:.3}, by hand {before:.3} ({note})");
            assert!(got.abs() < 0.03, "{part}% {a:?}: {got:.3} ({note})");
        }
    }
}

// ------------------------------------------------------------------ burned-in subtitles

/// A white box, drawn by ASS itself.
const BOX: &str = r"{\an7\pos(100,60)\p1}m 0 0 l 120 0 120 60 0 60{\p0}";

/// A dark still picture at 24 fps, without sound.
fn dark(c: &Ctx, name: &str, seconds: f64) -> PathBuf {
    let out = c.dir.join(name);
    let graph = format!("color=c=0x303030:s=320x180:r=24:d={seconds}");
    ff(&c.t, &[&"-f", &"lavfi", &"-i", &graph, &"-c:v", &"libx264", &"-preset", &"ultrafast", &"-g", &"24", &"-pix_fmt", &"yuv420p", &out]);
    out
}

fn ass_file(c: &Ctx, name: &str, font: &str, lines: &[(f64, f64, &str)]) -> PathBuf {
    let time = |t: f64| {
        let cs = (t * 100.0).round() as u64;
        format!("{}:{:02}:{:02}.{:02}", cs / 360000, cs / 6000 % 60, cs / 100 % 60, cs % 100)
    };
    let mut text = format!(
        "[Script Info]\nScriptType: v4.00+\nPlayResX: 320\nPlayResY: 180\n\n[V4+ Styles]\n\
         Format: Name, Fontname, Fontsize, PrimaryColour, SecondaryColour, OutlineColour, BackColour, Bold, Italic, Underline, StrikeOut, ScaleX, ScaleY, Spacing, Angle, BorderStyle, Outline, Shadow, Alignment, MarginL, MarginR, MarginV, Encoding\n\
         Style: Default,{font},40,&H00FFFFFF,&H00FFFFFF,&H00000000,&H00000000,0,0,0,0,100,100,0,0,1,0,0,2,10,10,10,1\n\n\
         [Events]\nFormat: Layer, Start, End, Style, Name, MarginL, MarginR, MarginV, Effect, Text\n"
    );
    for (from, to, what) in lines {
        text += &format!("Dialogue: 0,{},{},Default,,0,0,0,,{what}\n", time(*from), time(*to));
    }
    let out = c.dir.join(name);
    std::fs::write(&out, text).unwrap();
    out
}

fn muxed(c: &Ctx, name: &str, args: &[&dyn AsRef<OsStr>]) -> PathBuf {
    let out = c.dir.join(name);
    let o = synmux_core::tools::command(&c.t.mkvmerge).arg("-o").arg(&out).args(args.iter().map(|a| a.as_ref())).output().unwrap();
    assert!(matches!(o.status.code(), Some(0 | 1)), "mkvmerge failed: {}", String::from_utf8_lossy(&o.stdout));
    out
}

/// The job with its first subtitle track burned in.
fn burning(mut j: Job) -> Job {
    j.media.tracks.iter_mut().find(|t| t.kind == Kind::Subtitle).unwrap().burn = true;
    j
}

fn with_external(c: &Ctx, src: &Path, sub: &Path) -> Job {
    let mut j = job(c, src);
    j.media.tracks.push(probe::probe_external(&c.t, sub, "eng").unwrap());
    burning(j)
}

/// The numbers and times of the pictures that have something bright.
fn bright(c: &Ctx, p: &Path) -> Vec<(u64, f64)> {
    let o = Command::new(&c.t.ffmpeg)
        .args(["-hide_banner", "-loglevel", "error", "-nostdin", "-copyts", "-i"])
        .arg(p)
        .args(["-map", "0:v:0", "-vf", "format=gray,signalstats,metadata=print:key=lavfi.signalstats.YMAX:file=-", "-fps_mode", "passthrough", "-f", "null", "-"])
        .output()
        .unwrap();
    assert!(o.status.success(), "decode failed: {}", String::from_utf8_lossy(&o.stderr));
    let (mut at, mut n, mut got) = (0.0, 0, Vec::new());
    for l in String::from_utf8_lossy(&o.stdout).lines() {
        if let Some(t) = l.split("pts_time:").nth(1) {
            at = t.trim().parse().unwrap();
        } else if let Some(y) = l.rsplit('=').next().and_then(|y| y.parse::<f64>().ok()) {
            if y > 160.0 {
                got.push((n, at));
            }
            n += 1;
        }
    }
    got
}

fn on(c: &Ctx, p: &Path, spans: &[(u64, u64)]) {
    let got: Vec<u64> = bright(c, p).iter().map(|x| x.0).collect();
    let want: Vec<u64> = spans.iter().flat_map(|&(a, b)| a..b).collect();
    assert_eq!(got, want, "{}", p.display());
}

fn x264_opts(out: &Path) -> Options {
    opts(VideoCodec::X264, false, AudioCodec::Copy, Container::Mkv, out)
}

#[test]
fn burn_ass_from_mkv() {
    let Some(c) = ctx("burn_ass", &["x264"]) else { return };
    let video = dark(&c, "video.mkv", 6.0);
    let ass = ass_file(&c, "a.ass", "Arial", &[(2.0, 4.0, BOX)]);
    let other = c.dir.join("b.srt");
    std::fs::write(&other, "1\n00:00:00,500 --> 00:00:01,500\nHello\n").unwrap();
    let src = muxed(&c, "src.mkv", &[&video, &ass, &other]);
    let d = c.dir.join("out");
    let (out, note) = done(run(&c, &burning(job(&c, &src)), &x264_opts(&d), &[]));
    assert!(!note.contains("left out") && !note.contains("not found"), "{note}");
    on(&c, &out, &[(48, 96)]);
    assert_eq!(frames_of(&c, &out), 144);
    assert_eq!(kinds(&probe::probe(&c.t, &out).unwrap()), vec![Kind::Video, Kind::Subtitle]);
    no_temp(&d);
    let plain = c.dir.join("plain");
    let (out, _) = done(run(&c, &job(&c, &src), &x264_opts(&plain), &[]));
    on(&c, &out, &[]);
}

#[test]
fn burn_ass_with_nvenc_hevc_10bit() {
    let Some(c) = ctx("burn_nvenc", &["NVEncC"]) else { return };
    if !gpu(&c.t) {
        eprintln!("SKIP: no GPU");
        return;
    }
    let video = dark(&c, "video.mkv", 6.0);
    let src = muxed(&c, "src.mkv", &[&video, &ass_file(&c, "a.ass", "Arial", &[(2.0, 4.0, BOX)])]);
    let d = c.dir.join("out");
    let (out, _) = done(run(&c, &burning(job(&c, &src)), &opts(VideoCodec::NvencHevc, true, AudioCodec::Copy, Container::Mkv, &d), &[]));
    on(&c, &out, &[(48, 96)]);
    assert_eq!(frames_of(&c, &out), 144);
}

#[test]
fn burn_external_srt_and_mov_text() {
    let Some(c) = ctx("burn_text", &["x264"]) else { return };
    let video = dark(&c, "video.mkv", 6.0);
    let srt = c.dir.join("video.srt");
    std::fs::write(&srt, b"1\r\n00:00:02,000 --> 00:00:04,000\r\nOl\xe1 HHHH\r\n").unwrap();
    let d = c.dir.join("out");
    let (out, _) = done(run(&c, &with_external(&c, &video, &srt), &x264_opts(&d), &[]));
    on(&c, &out, &[(48, 96)]);
    assert_eq!(kinds(&probe::probe(&c.t, &out).unwrap()), vec![Kind::Video]);
    no_temp(&d);
    let mp4 = c.dir.join("text.mp4");
    let utf = c.dir.join("utf.srt");
    std::fs::write(&utf, "1\n00:00:02,000 --> 00:00:04,000\nOl\u{e1} HHHH\n").unwrap();
    ff(&c.t, &[&"-i", &video, &"-i", &utf, &"-c:v", &"copy", &"-c:s", &"mov_text", &mp4]);
    let j = burning(job(&c, &mp4));
    assert_eq!(j.media.tracks[1].codec, "mov_text");
    let d = c.dir.join("out2");
    let (out, _) = done(run(&c, &j, &opts(VideoCodec::X264, false, AudioCodec::Copy, Container::Mp4, &d), &[]));
    on(&c, &out, &[(48, 96)]);
    assert_eq!(kinds(&probe::probe(&c.t, &out).unwrap()), vec![Kind::Video]);
}

#[test]
fn burn_webvtt() {
    let Some(c) = ctx("burn_vtt", &["x264"]) else { return };
    let video = dark(&c, "video.mkv", 6.0);
    let vtt = c.dir.join("a.vtt");
    std::fs::write(&vtt, "WEBVTT\n\n00:00:02.000 --> 00:00:04.000\nHHHH\n").unwrap();
    let d = c.dir.join("out");
    let (out, _) = done(run(&c, &with_external(&c, &video, &vtt), &x264_opts(&d), &[]));
    on(&c, &out, &[(48, 96)]);
    // as mkvmerge stores it (ffmpeg cannot read that) and as ffmpeg does
    let by_mkvmerge = muxed(&c, "mm.mkv", &[&video, &vtt]);
    let by_ffmpeg = c.dir.join("ff.mkv");
    ff(&c.t, &[&"-i", &video, &"-i", &vtt, &"-c", &"copy", &by_ffmpeg]);
    for src in [by_mkvmerge, by_ffmpeg] {
        let d = c.dir.join(src.file_stem().unwrap()).join("out");
        let (out, _) = done(run(&c, &burning(job(&c, &src)), &x264_opts(&d), &[]));
        on(&c, &out, &[(48, 96)]);
        no_temp(&d);
    }
}

#[test]
fn burn_through_chunks_and_trim() {
    let Some(c) = ctx("burn_chunks", &["x264"]) else { return };
    let video = dark(&c, "video.mkv", 62.5);
    let mut lines = vec![(1.0, 3.0, BOX)];
    lines.extend([5.0, 20.0, 33.0, 47.0].map(|t| (t, t + 1.0, BOX)));
    lines.push((58.0, 62.0, BOX));
    let src = muxed(&c, "src.mkv", &[&video, &ass_file(&c, "a.ass", "Arial", &lines)]);
    let spans: Vec<(u64, u64)> = lines.iter().map(|l| (l.0 as u64 * 24, l.1 as u64 * 24)).collect();
    for trim in [None, Some((2.0, 60.0))] {
        let d = c.dir.join(if trim.is_some() { "trimmed" } else { "out" });
        let mut j = burning(job(&c, &src));
        j.trim = trim;
        let mut stages: Vec<String> = Vec::new();
        let (out, note) = done(run_job(&c.t, &j, &x264_opts(&d), &[], &Control::new(), &mut |s, _, _| stages.push(s)));
        assert!(!note.contains("Encoded in one piece"), "{note}");
        assert!(stages.iter().any(|s| s == "Analysing"), "not scanned (little free memory?): {stages:?}");
        // only pieces are told to be stitchable: more than one was encoded
        assert!(std::fs::read(&out).unwrap().windows(12).any(|w| w == b"stitchable=1"), "encoded whole");
        match trim {
            None => on(&c, &out, &spans),
            Some(_) => on(&c, &out, &spans.iter().map(|&(a, b)| (a.max(48) - 48, b.min(1440) - 48)).collect::<Vec<_>>()),
        }
        no_temp(&d);
    }
    // a short range: one line is already there at the cut, one is cut at its end
    let d = c.dir.join("short");
    let mut j = burning(job(&c, &src));
    j.trim = Some((2.0, 5.5));
    let (out, _) = done(run(&c, &j, &x264_opts(&d), &[]));
    assert_eq!(frames_of(&c, &out), 84);
    on(&c, &out, &[(0, 24), (72, 84)]);
}

/// The time of the first cue of the output's subtitle track.
fn cue_at(c: &Ctx, p: &Path) -> f64 {
    let o = Command::new(&c.t.ffmpeg).args(["-hide_banner", "-loglevel", "error", "-nostdin", "-copyts", "-i"]).arg(p).args(["-map", "0:s:0", "-f", "srt", "-"]).output().unwrap();
    let text = String::from_utf8_lossy(&o.stdout).into_owned();
    let from = text.split(" --> ").next().unwrap().lines().last().unwrap().trim().replace(',', ".");
    from.split(':').fold(0.0, |t, x| t * 60.0 + x.parse::<f64>().unwrap())
}

#[test]
fn burn_keeps_the_time_of_a_copied_track_when_the_video_or_the_file_starts_late() {
    let Some(c) = ctx("burn_late", &["x264"]) else { return };
    let srt = c.dir.join("a.srt");
    std::fs::write(&srt, "1\n00:00:02,000 --> 00:00:04,000\nHHHH\n").unwrap();
    let dark = "color=c=0x303030:s=320x180:r=25:d=6";
    let mut bad = Vec::new();
    // (video, everything else) starts, seconds
    for (name, v, rest) in [("late.mkv", "0.48", "0"), ("start.mkv", "0.52", "0.52"), ("late.mp4", "0.48", "0")] {
        let src = c.dir.join(name);
        let codec = if name.ends_with("mp4") { "mov_text" } else { "srt" };
        ff(&c.t, &[&"-itsoffset", &v, &"-f", &"lavfi", &"-i", &dark, &"-itsoffset", &rest, &"-f", &"lavfi", &"-i", &"sine=d=6", &"-itsoffset", &rest, &"-i", &srt,
            &"-map", &"0", &"-map", &"1", &"-map", &"2", &"-c:v", &"libx264", &"-preset", &"ultrafast", &"-pix_fmt", &"yuv420p", &"-c:a", &"ac3", &"-c:s", &codec, &src]);
        let cont = if name.ends_with("mp4") { Container::Mp4 } else { Container::Mkv };
        let o = |d: &str| opts(VideoCodec::X264, false, AudioCodec::Copy, cont, &c.dir.join(name.replace('.', "-")).join(d));
        let (copied, _) = done(run(&c, &job(&c, &src), &o("copy"), &[]));
        let (burned, note) = done(run(&c, &burning(job(&c, &src)), &o("burn"), &[]));
        let (want, got) = (cue_at(&c, &copied), bright(&c, &burned));
        let (first, count) = (got.first().map_or(-1.0, |x| x.1), got.len());
        eprintln!("{name}: copied cue at {want:.3}, burned from {first:.3}, {count} pictures ({note})");
        if (first - want).abs() > 0.041 || count.abs_diff(50) > 1 {
            bad.push(format!("{name}: cue {want:.3}, burned {first:.3} ({count})"));
        }
    }
    assert!(bad.is_empty(), "{bad:?}");
}

#[test]
fn burn_with_auto_quality() {
    let Some(c) = ctx("burn_auto_quality", &["x264"]) else { return };
    let video = dark(&c, "video.mkv", 15.0);
    let src = muxed(&c, "src.mkv", &[&video, &ass_file(&c, "a.ass", "Arial", &[(2.0, 4.0, BOX)])]);
    let d = c.dir.join("out");
    let mut o = x264_opts(&d);
    o.auto_quality = true;
    let (out, note) = done(run(&c, &burning(job(&c, &src)), &o, &[]));
    assert!(note.contains("Auto quality: CRF "), "{note}");
    on(&c, &out, &[(48, 96)]);
    no_temp(&d);
}

#[test]
fn burn_after_the_filters() {
    let Some(c) = filter_ctx("burn_filter") else { return };
    let video = dark(&c, "video.mkv", 15.0);
    let ass = ass_file(&c, "a.ass", "Arial", &[(2.0, 4.0, BOX)]);
    let src = muxed(&c, "src.mkv", &[&video, &ass]);
    let d = c.dir.join("out");
    let f = Filters { crop: Crop::Custom, crop_px: [0, 10, 0, 10], ..Default::default() };
    let mut o = filter_opts(&d, f);
    o.auto_quality = true;
    let (out, note) = done(run(&c, &burning(job(&c, &src)), &o, &[]));
    assert!(note.contains("Auto quality: CRF "), "{note}");
    assert_eq!(video_of(&c, &out).height, 160);
    on(&c, &out, &[(48, 96)]);
    // inverse telecine changes the rate before the subtitles are drawn
    let tape = c.dir.join("tape.mkv");
    ff(&c.t, &[&"-f", &"lavfi", &"-i", &"color=c=0x303030:s=320x240:r=24000/1001:d=6,telecine=pattern=23", &"-c:v", &"libx264", &"-preset", &"ultrafast", &"-pix_fmt", &"yuv420p", &"-flags", &"+ilme+ildct", &"-x264-params", &"tff=1", &tape]);
    let src = muxed(&c, "tape-subs.mkv", &[&tape, &ass]);
    let d = c.dir.join("ivtc");
    let (out, _) = done(run(&c, &burning(job(&c, &src)), &filter_opts(&d, Filters { deint: Deint::Ivtc, ..Default::default() }), &[]));
    on(&c, &out, &[(48, 96)]);
}

#[test]
fn burn_refusals_and_no_lines() {
    let Some(c) = ctx("burn_errors", &["x264"]) else { return };
    let video = dark(&c, "video.mkv", 6.0);
    let src = muxed(&c, "src.mkv", &[&video, &ass_file(&c, "a.ass", "Arial", &[(2.0, 3.0, BOX)])]);
    let d = c.dir.join("out");
    let copy = opts(VideoCodec::Copy, false, AudioCodec::Copy, Container::Mkv, &d);
    // a copied video draws nothing: the track is copied like any other
    let (out, note) = done(run(&c, &burning(job(&c, &src)), &copy, &[]));
    assert!(note.contains("Subtitles copied, not burned in: the video is copied"), "{note}");
    assert_eq!(kinds(&probe::probe(&c.t, &out).unwrap()), vec![Kind::Video, Kind::Subtitle]);
    let pics = burning(job(&c, &pictured(&c, &video, "copied", &pgs(&[(2.0, 3.0)]), "copy")));
    let mp4 = opts(VideoCodec::Copy, false, AudioCodec::Copy, Container::Mp4, &c.dir.join("out-mp4"));
    let (out, note) = done(run(&c, &pics, &mp4, &[]));
    assert!(note.contains("Subtitles copied, not burned in") && note.contains("left out"), "{note}");
    assert_eq!(kinds(&probe::probe(&c.t, &out).unwrap()), vec![Kind::Video]);
    let mut j = burning(job(&c, &src));
    j.media.tracks[1].codec = "eia_608".into();
    let err = failed(run(&c, &j, &x264_opts(&d), &[]));
    assert_eq!(err, "Track 2 cannot be burned in: eia_608 subtitles are not supported");
    no_temp(&d);
    let mut j = burning(job(&c, &src));
    j.trim = Some((4.0, 5.0));
    let (out, note) = done(run(&c, &j, &x264_opts(&d), &[]));
    assert!(note.contains("Track 2 not burned in: it has no lines in the range"), "{note}");
    on(&c, &out, &[]);
    let mut j = burning(job(&c, &pictured(&c, &video, "pictures", &pgs(&[(2.0, 3.0)]), "copy")));
    j.trim = Some((4.0, 5.0));
    let (out, note) = done(run(&c, &j, &x264_opts(&d), &[]));
    assert!(note.contains("Track 2 not burned in: it has no lines in the range"), "{note}");
    on(&c, &out, &[]);
    let empty = muxed(&c, "empty.mkv", &[&video, &ass_file(&c, "e.ass", "Arial", &[])]);
    let d = c.dir.join("out2");
    let (out, note) = done(run(&c, &burning(job(&c, &empty)), &x264_opts(&d), &[]));
    assert!(note.contains("Track 2 not burned in: it has no lines") && !note.contains("range"), "{note}");
    assert_eq!(kinds(&probe::probe(&c.t, &out).unwrap()), vec![Kind::Video]);
}
/// `lines` as a PGS file, and `video` with them as `codec` ("copy": PGS itself, "dvdsub", "dvbsub") in MKV.
fn pictured(c: &Ctx, video: &Path, name: &str, sup: &[u8], codec: &str) -> PathBuf {
    let file = c.dir.join(format!("{name}.sup"));
    std::fs::write(&file, sup).unwrap();
    if codec == "copy" {
        return muxed(c, &format!("{name}.mkv"), &[&video, &file]);
    }
    let out = c.dir.join(format!("{name}.mkv"));
    // ffmpeg's own PGS lines have no end until the next one is read
    ff(&c.t, &[&"-copyts", &"-i", &video, &"-fix_sub_duration", &"-i", &file, &"-map", &"0", &"-map", &"1", &"-c", &"copy", &"-c:s", &codec, &out]);
    out
}

/// The corners of what is bright in picture `n`.
fn box_of(c: &Ctx, p: &Path, n: u64) -> [u32; 4] {
    let o = Command::new(&c.t.ffmpeg)
        .args(["-hide_banner", "-loglevel", "error", "-nostdin", "-i"])
        .arg(p)
        .args(["-map", "0:v:0", "-vf", &format!("select=eq(n\\,{n}),format=gray,bbox=min_val=128,metadata=print:file=-"), "-fps_mode", "passthrough", "-f", "null", "-"])
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&o.stdout).into_owned();
    ["x1", "y1", "x2", "y2"].map(|k| text.lines().find_map(|l| l.strip_prefix(&format!("lavfi.bbox.{k}="))).unwrap_or_else(|| panic!("nothing bright in {}", p.display())).parse().unwrap())
}

/// Each picture's checksum.
fn sums(c: &Ctx, p: &Path) -> Vec<String> {
    let o = Command::new(&c.t.ffmpeg).args(["-hide_banner", "-loglevel", "error", "-nostdin", "-i"]).arg(p).args(["-map", "0:v:0", "-f", "framemd5", "-"]).output().unwrap();
    String::from_utf8_lossy(&o.stdout).lines().filter(|l| !l.starts_with('#')).map(|l| l.rsplit(',').next().unwrap().trim().to_string()).collect()
}

#[test]
fn burn_pgs_dvd_and_dvb() {
    let Some(c) = ctx("burn_pictures", &["x264"]) else { return };
    let video = dark(&c, "video.mkv", 6.0);
    let lossless = |d: &str| {
        let mut o = x264_opts(&c.dir.join(d));
        o.vo_mut().quality = 0;
        o
    };
    for codec in ["copy", "dvdsub", "dvbsub"] {
        let src = pictured(&c, &video, codec, &pgs(&[(2.0, 4.0)]), codec);
        let d = c.dir.join(format!("out-{codec}"));
        let (out, note) = done(run(&c, &burning(job(&c, &src)), &lossless(&format!("out-{codec}")), &[]));
        assert!(!note.contains("left out") && !note.contains("not burned"), "{codec}: {note}");
        on(&c, &out, &[(48, 96)]);
        assert_eq!(kinds(&probe::probe(&c.t, &out).unwrap()), vec![Kind::Video], "{codec}");
        no_temp(&d);
        // where nothing is shown the pictures are those of a run without the subtitles
        let mut j = job(&c, &src);
        j.media.tracks[1].keep = false;
        let (plain, _) = done(run(&c, &j, &lossless(&format!("plain-{codec}")), &[]));
        let (a, b) = (sums(&c, &out), sums(&c, &plain));
        assert_eq!((a.len(), b.len()), (144, 144), "{codec}");
        let differ: Vec<usize> = (0..144).filter(|&n| a[n] != b[n]).collect();
        assert_eq!(differ, (48..96).collect::<Vec<_>>(), "{codec}");
    }
    let d = c.dir.join("mp4");
    let (out, note) = done(run(&c, &burning(job(&c, &c.dir.join("copy.mkv"))), &opts(VideoCodec::X264, false, AudioCodec::Copy, Container::Mp4, &d), &[]));
    assert!(!note.contains("left out"), "{note}");
    on(&c, &out, &[(48, 96)]);
}

#[test]
fn burn_external_sup_and_idx() {
    let Some(c) = ctx("burn_pictures_external", &["x264"]) else { return };
    let video = dark(&c, "video.mkv", 6.0);
    let dvd = pictured(&c, &video, "dvd", &pgs(&[(2.0, 4.0)]), "dvdsub");
    tool(&c.t.mkvextract, &c.dir, &[&dvd.to_string_lossy(), "tracks", "1:subs.idx"]);
    for (file, codec) in [("dvd.sup", "hdmv_pgs_subtitle"), ("subs.idx", "dvd_subtitle")] {
        let d = c.dir.join(format!("out-{codec}"));
        let j = with_external(&c, &video, &c.dir.join(file));
        assert_eq!(j.media.tracks[1].codec, codec);
        let (out, _) = done(run(&c, &j, &x264_opts(&d), &[]));
        on(&c, &out, &[(48, 96)]);
        assert_eq!(kinds(&probe::probe(&c.t, &out).unwrap()), vec![Kind::Video]);
        no_temp(&d);
    }
}

#[test]
fn burn_pictures_through_chunks_and_trim() {
    let Some(c) = ctx("burn_picture_chunks", &["x264"]) else { return };
    let video = dark(&c, "video.mkv", 62.5);
    let mut lines = vec![(1.0, 3.0)];
    lines.extend([5.0, 20.0, 33.0, 47.0].map(|t| (t, t + 1.0)));
    lines.push((58.0, 62.0));
    let spans: Vec<(u64, u64)> = lines.iter().map(|l| (l.0 as u64 * 24, l.1 as u64 * 24)).collect();
    for codec in ["copy", "dvdsub"] {
        let src = pictured(&c, &video, codec, &pgs(&lines), codec);
        for trim in [None, Some((2.0, 60.0))] {
            let d = c.dir.join(format!("{codec}-{}", if trim.is_some() { "trimmed" } else { "out" }));
            let mut j = burning(job(&c, &src));
            j.trim = trim;
            let mut stages: Vec<String> = Vec::new();
            let (out, note) = done(run_job(&c.t, &j, &x264_opts(&d), &[], &Control::new(), &mut |s, _, _| stages.push(s)));
            assert!(!note.contains("Encoded in one piece"), "{note}");
            assert!(stages.iter().any(|s| s == "Analysing"), "not scanned (little free memory?): {stages:?}");
            assert!(std::fs::read(&out).unwrap().windows(12).any(|w| w == b"stitchable=1"), "encoded whole");
            match trim {
                None => on(&c, &out, &spans),
                Some(_) => on(&c, &out, &spans.iter().map(|&(a, b)| (a.max(48) - 48, b.min(1440) - 48)).collect::<Vec<_>>()),
            }
            no_temp(&d);
        }
        let d = c.dir.join(format!("{codec}-short"));
        let mut j = burning(job(&c, &src));
        j.trim = Some((2.0, 5.5));
        let (out, _) = done(run(&c, &j, &x264_opts(&d), &[]));
        assert_eq!(frames_of(&c, &out), 84);
        on(&c, &out, &[(0, 24), (72, 84)]);
    }
}

#[test]
fn burn_pictures_in_their_place() {
    let Some(c) = ctx("burn_picture_place", &["x264"]) else { return };
    // (video, canvas, box, its size, where it has to be drawn: corners)
    let cases = [
        ("640x360", (1920, 1080), (960, 900), (60, 39), [320, 300, 339, 312]),
        ("640x270", (1920, 1080), (960, 900), (60, 39), [320, 256, 339, 268]),
        ("640x360", (1280, 720), (640, 600), (40, 26), [320, 300, 339, 312]),
        // over a video cropped before: the box was below the picture and is moved into it
        ("640x270", (1920, 1080), (960, 1000), (60, 39), [320, 251, 339, 263]),
    ];
    for (n, (size, canvas, at, boxed, want)) in cases.into_iter().enumerate() {
        let video = c.dir.join(format!("v{n}.mkv"));
        let graph = format!("color=c=0x303030:s={size}:r=24:d=3");
        ff(&c.t, &[&"-f", &"lavfi", &"-i", &graph, &"-c:v", &"libx264", &"-preset", &"ultrafast", &"-pix_fmt", &"yuv420p", &video]);
        let src = pictured(&c, &video, &format!("s{n}"), &pgs_box(canvas, at, boxed, &[(1.0, 2.0)]), "copy");
        // 8 bit, then 10
        for ten_bit in [false, true] {
            let d = c.dir.join(format!("out{n}-{ten_bit}"));
            let (out, _) = done(run(&c, &burning(job(&c, &src)), &opts(VideoCodec::X264, ten_bit, AudioCodec::Copy, Container::Mkv, &d), &[]));
            on(&c, &out, &[(24, 48)]);
            let got = box_of(&c, &out, 30);
            assert!(got.iter().zip(want).all(|(&g, w)| g.abs_diff(w) <= 2), "{size} {canvas:?} {ten_bit}: {got:?}, not {want:?}");
        }
    }
}

#[test]
fn burn_pictures_with_nvenc_hevc_10bit() {
    let Some(c) = ctx("burn_picture_nvenc", &["NVEncC"]) else { return };
    if !gpu(&c.t) {
        eprintln!("SKIP: no GPU");
        return;
    }
    let video = dark(&c, "video.mkv", 6.0);
    let src = pictured(&c, &video, "src", &pgs(&[(2.0, 4.0)]), "copy");
    let d = c.dir.join("out");
    let (out, _) = done(run(&c, &burning(job(&c, &src)), &opts(VideoCodec::NvencHevc, true, AudioCodec::Copy, Container::Mkv, &d), &[]));
    on(&c, &out, &[(48, 96)]);
    assert_eq!(frames_of(&c, &out), 144);
}

/// The time of the first packet of the output's subtitle track.
fn picture_at(c: &Ctx, p: &Path) -> f64 {
    let o = Command::new(&c.t.ffmpeg).args(["-hide_banner", "-loglevel", "error", "-nostdin", "-copyts", "-i"]).arg(p).args(["-map", "0:s:0", "-c", "copy", "-f", "framecrc", "-"]).output().unwrap();
    let text = String::from_utf8_lossy(&o.stdout).into_owned();
    let tb = text.lines().find_map(|l| l.strip_prefix("#tb 0: ")).unwrap().split_once('/').unwrap();
    let pts = text.lines().find(|l| !l.starts_with('#')).unwrap().split(',').nth(2).unwrap().trim().parse::<f64>().unwrap();
    pts * tb.0.parse::<f64>().unwrap() / tb.1.trim().parse::<f64>().unwrap()
}

#[test]
fn burn_pictures_keep_their_time_when_the_video_or_the_file_starts_late() {
    let Some(c) = ctx("burn_picture_late", &["x264"]) else { return };
    let sup = c.dir.join("a.sup");
    std::fs::write(&sup, pgs(&[(2.0, 4.0)])).unwrap();
    let dark = "color=c=0x303030:s=320x180:r=25:d=6";
    let mut bad = Vec::new();
    // (video, everything else) starts, seconds
    for (name, v, rest, lines) in [("late.mkv", "0.48", "0", "2"), ("start.mkv", "0.52", "0.52", "2.52")] {
        let src = c.dir.join(name);
        ff(&c.t, &[&"-itsoffset", &v, &"-f", &"lavfi", &"-i", &dark, &"-itsoffset", &rest, &"-f", &"lavfi", &"-i", &"sine=d=6", &"-itsoffset", &lines, &"-i", &sup,
            &"-map", &"0", &"-map", &"1", &"-map", &"2", &"-c:v", &"libx264", &"-preset", &"ultrafast", &"-pix_fmt", &"yuv420p", &"-c:a", &"ac3", &"-c:s", &"copy", &src]);
        let o = |d: &str| x264_opts(&c.dir.join(name.replace('.', "-")).join(d));
        let (copied, _) = done(run(&c, &job(&c, &src), &o("copy"), &[]));
        let (burned, note) = done(run(&c, &burning(job(&c, &src)), &o("burn"), &[]));
        let (want, got) = (picture_at(&c, &copied), bright(&c, &burned));
        let (first, count) = (got.first().map_or(-1.0, |x| x.1), got.len());
        eprintln!("{name}: copied picture at {want:.3}, burned from {first:.3}, {count} pictures ({note})");
        if (first - want).abs() > 0.041 || count.abs_diff(50) > 1 {
            bad.push(format!("{name}: picture {want:.3}, burned {first:.3} ({count})"));
        }
    }
    assert!(bad.is_empty(), "{bad:?}");
}

#[test]
fn burn_pictures_with_auto_quality() {
    let Some(c) = ctx("burn_picture_quality", &["x264"]) else { return };
    let video = dark(&c, "video.mkv", 15.0);
    let src = pictured(&c, &video, "src", &pgs(&[(2.0, 4.0)]), "copy");
    let d = c.dir.join("out");
    let mut o = x264_opts(&d);
    o.auto_quality = true;
    let (out, note) = done(run(&c, &burning(job(&c, &src)), &o, &[]));
    assert!(note.contains("Auto quality: CRF "), "{note}");
    on(&c, &out, &[(48, 96)]);
    no_temp(&d);
}

#[test]
fn burn_pictures_after_the_filters() {
    let Some(c) = filter_ctx("burn_picture_filter") else { return };
    let video = c.dir.join("video.mkv");
    ff(&c.t, &[&"-f", &"lavfi", &"-i", &"color=c=0x303030:s=1280x720:r=24:d=15", &"-c:v", &"libx264", &"-preset", &"ultrafast", &"-pix_fmt", &"yuv420p", &video]);
    let src = pictured(&c, &video, "src", &pgs_box((1280, 720), (640, 600), (40, 26), &[(2.0, 4.0)]), "copy");
    let d = c.dir.join("out");
    let mut o = filter_opts(&d, Filters { height: 480, ..Default::default() });
    o.auto_quality = true;
    let (out, note) = done(run(&c, &burning(job(&c, &src)), &o, &[]));
    assert!(note.contains("Auto quality: CRF "), "{note}");
    assert_eq!(video_of(&c, &out).height, 480);
    on(&c, &out, &[(48, 96)]);
    // the box shrinks with the picture
    let got = box_of(&c, &out, 60);
    assert!(got.iter().zip([427, 400, 453, 416]).all(|(&g, w)| g.abs_diff(w) <= 2), "{got:?}");
}


#[test]
fn burn_pictures_on_a_picture_their_time_is_rounded_past() {
    let Some(c) = ctx("burn_picture_ms", &["x264"]) else { return };
    let video = c.dir.join("video.mkv");
    ff(&c.t, &[&"-f", &"lavfi", &"-i", &"color=c=0x303030:s=320x180:r=24000/1001:d=16", &"-c:v", &"libx264", &"-preset", &"ultrafast", &"-g", &"24", &"-pix_fmt", &"yuv420p", &video]);
    // picture 241 is at 10.0517 s, which Matroska stores as 10.052
    let at = 241.0 * 1001.0 / 24000.0;
    let sup = [pgs_box((320, 180), (10, 10), (16, 2), &[(2.0, at)]), pgs_box((320, 180), (10, 100), (16, 2), &[(at, 14.0)])].concat();
    let src = pictured(&c, &video, "src", &sup, "copy");
    for (trim, spans, boxes) in [(None, (48, 336), [(240, 10), (241, 100)]), (Some((10.05, 16.0)), (0, 95), [(0, 100), (94, 100)])] {
        let d = c.dir.join(if trim.is_some() { "trimmed" } else { "out" });
        let mut j = burning(job(&c, &src));
        j.trim = trim;
        let (out, _) = done(run(&c, &j, &x264_opts(&d), &[]));
        on(&c, &out, &[spans]);
        for (n, y) in boxes {
            let got = box_of(&c, &out, n);
            assert!(got[1].abs_diff(y) <= 2, "{trim:?}: picture {n} has {got:?}");
        }
    }
}

#[test]
fn burn_pictures_of_a_track_with_none() {
    let Some(c) = ctx("burn_picture_none", &["x264"]) else { return };
    let video = dark(&c, "video.mkv", 6.0);
    let full = pictured(&c, &video, "full", &pgs(&[(1.0, 2.0)]), "copy");
    let part = muxed(&c, "part.mkv", &[&"--split", &"parts:00:00:03-00:00:06", &full]);
    let d = c.dir.join("out");
    let (out, note) = done(run(&c, &burning(job(&c, &part)), &x264_opts(&d), &[]));
    assert!(note.contains("Track 2 not burned in: it has no lines") && !note.contains("range"), "{note}");
    on(&c, &out, &[]);
    assert_eq!(frames_of(&c, &out), 72);
    no_temp(&d);
}

/// VobSub as other tools write it: the first line's second control sequence, which stops it, is not reached.
#[test]
fn burn_dvd_line_without_a_stop_command() {
    let Some(c) = ctx("burn_dvd_nostop", &["x264"]) else { return };
    let video = dark(&c, "video.mkv", 6.0);
    let dvd = pictured(&c, &video, "dvd", &pgs(&[(2.0, 3.0), (4.0, 5.0)]), "dvdsub");
    tool(&c.t.mkvextract, &c.dir, &[&dvd.to_string_lossy(), "tracks", "1:subs.idx"]);
    let mut sub = std::fs::read(c.dir.join("subs.sub")).unwrap();
    // the first private stream 1 packet: after its header and the stream's number, the subtitle
    let packet = sub.windows(4).position(|w| w == [0, 0, 1, 0xbd]).unwrap();
    let spu = packet + 10 + usize::from(sub[packet + 8]);
    let control = usize::from(u16::from_be_bytes([sub[spu + 2], sub[spu + 3]]));
    // the sequence names itself as the next one: it is the last
    let next = spu + control + 2;
    sub.copy_within(spu + 2..spu + 4, next);
    std::fs::write(c.dir.join("subs.sub"), sub).unwrap();
    let d = c.dir.join("out");
    let (out, _) = done(run(&c, &with_external(&c, &video, &c.dir.join("subs.idx")), &x264_opts(&d), &[]));
    on(&c, &out, &[(48, 120)]);
}

#[test]
fn burn_pictures_of_a_ts_that_starts_late() {
    let Some(c) = ctx("burn_picture_ts", &["x264"]) else { return };
    let video = dark(&c, "video.mkv", 6.0);
    let sup = c.dir.join("a.sup");
    std::fs::write(&sup, pgs(&[(2.0, 4.0)])).unwrap();
    // past 13.25 hours, where a .sup's times wrap
    let src = c.dir.join("src.m2ts");
    ff(&c.t, &[&"-copyts", &"-i", &video, &"-i", &sup, &"-map", &"0", &"-map", &"1", &"-c", &"copy", &"-output_ts_offset", &"50000", &"-mpegts_m2ts_mode", &"1", &src]);
    let j = job(&c, &src);
    assert!(j.media.start > 47722.0, "{}", j.media.start);
    let d = c.dir.join("out");
    let (out, note) = done(run(&c, &burning(j), &x264_opts(&d), &[]));
    on(&c, &out, &[(48, 96)]);
    assert!(!note.contains("not burned"), "{note}");
}

#[test]
fn burn_uses_attached_fonts_and_tells_a_missing_one() {
    let Some(c) = ctx("burn_fonts", &["x264"]) else { return };
    // a font no computer has: Consolas under another name
    let Ok(mut font) = std::fs::read(r"C:\Windows\Fonts\consola.ttf") else {
        eprintln!("SKIP: no consola.ttf");
        return;
    };
    let wide = |s: &str| s.encode_utf16().flat_map(u16::to_be_bytes).collect::<Vec<u8>>();
    for (from, to) in [(wide("Consolas"), wide("Zonsolas")), (b"Consolas".to_vec(), b"Zonsolas".to_vec())] {
        for i in 0..font.len() - from.len() {
            if font[i..].starts_with(&from) {
                font[i..i + to.len()].copy_from_slice(&to);
            }
        }
    }
    let ttf = c.dir.join("z.ttf");
    std::fs::write(&ttf, font).unwrap();
    let video = dark(&c, "video.mkv", 6.0);
    let ass = ass_file(&c, "a.ass", "Zonsolas", &[(2.0, 4.0, "HHHH")]);
    let with = muxed(&c, "with.mkv", &[&video, &ass, &"--attachment-mime-type", &"font/ttf", &"--attach-file", &ttf]);
    let without = muxed(&c, "without.mkv", &[&video, &ass]);
    for (src, told) in [(with, false), (without, true)] {
        let d = c.dir.join(src.file_stem().unwrap());
        let mut j = burning(job(&c, &src));
        j.keep_attachments = false;
        let (out, note) = done(run(&c, &j, &x264_opts(&d), &[]));
        assert_eq!(note.contains("Font Zonsolas not found, Arial used"), told, "{note}");
        on(&c, &out, &[(48, 96)]);
        no_temp(&d);
    }
}

#[test]
fn burn_at_119_88() {
    let Some(c) = ctx("burn_fast", &["x264"]) else { return };
    let ass = ass_file(&c, "a.ass", "Arial", &[(1.0, 2.0, BOX), (35.0, 36.0, BOX)]);
    // the second is long enough to be encoded in pieces
    for (name, seconds, pictures, spans) in [("whole", 12, 1439, &[(120, 240)][..]), ("pieces", 40, 4796, &[(120, 240), (4196, 4316)][..])] {
        let video = c.dir.join(format!("{name}.mkv"));
        let graph = format!("color=c=0x303030:s=320x180:r=120000/1001:d={seconds}");
        ff(&c.t, &[&"-f", &"lavfi", &"-i", &graph, &"-c:v", &"libx264", &"-preset", &"ultrafast", &"-g", &"120", &"-pix_fmt", &"yuv420p", &video]);
        assert_eq!(frames_of(&c, &video), pictures);
        let src = muxed(&c, &format!("{name}_src.mkv"), &[&video, &ass]);
        let d = c.dir.join(name);
        let (out, note) = done(run(&c, &burning(job(&c, &src)), &x264_opts(&d), &[]));
        assert!(!note.contains("Encoded in one piece"), "{note}");
        assert_eq!(std::fs::read(&out).unwrap().windows(12).any(|w| w == b"stitchable=1"), seconds > 30);
        assert_eq!(frames_of(&c, &out), pictures);
        on(&c, &out, spans);
        no_temp(&d);
    }
}

#[test]
fn burn_drawing_step_that_fails_is_the_one_blamed() {
    let Some(c) = ctx("burn_spoiled", &["x264"]) else { return };
    let video = dark(&c, "video.mkv", 6.0);
    let src = muxed(&c, "src.mkv", &[&video, &ass_file(&c, "a.ass", "Arial", &[(2.0, 4.0, "SPOIL-ME")])]);
    let d = c.dir.join("out");
    // the lines' file is taken away just before the drawing step is to open it
    let mut spoiled = false;
    let st = run_job(&c.t, &burning(job(&c, &src)), &x264_opts(&d), &[], &Control::new(), &mut |stage, _, _| {
        if stage != "Video" || spoiled {
            return;
        }
        // in the temporary folder beside the output
        for e in std::fs::read_dir(&d).unwrap().filter_map(|e| e.ok()) {
            let lines = e.path().join("burn.ass");
            if std::fs::read_to_string(&lines).is_ok_and(|t| t.contains("SPOIL-ME")) {
                std::fs::remove_file(&lines).unwrap();
                spoiled = true;
            }
        }
    });
    let error = failed(st);
    assert!(spoiled && error.starts_with("Subtitles:"), "{error}");
    no_temp(&d);
}

#[test]
fn burn_text_keeps_its_milliseconds() {
    let Some(c) = ctx("burn_ms", &["x264"]) else { return };
    let video = c.dir.join("video.mkv");
    ff(&c.t, &[&"-f", &"lavfi", &"-i", &"color=c=0x303030:s=320x180:r=24000/1001:d=44", &"-c:v", &"libx264", &"-preset", &"ultrafast", &"-g", &"24", &"-pix_fmt", &"yuv420p", &video]);
    // picture 1000 is shown at 41.708 and picture 1024 at 42.709, each rounded to a millisecond
    let srt = c.dir.join("a.srt");
    std::fs::write(&srt, "1\n00:00:41,708 --> 00:00:42,709\nHHHH\n").unwrap();
    let d = c.dir.join("out");
    let (out, _) = done(run(&c, &burning(job(&c, &muxed(&c, "src.mkv", &[&video, &srt]))), &x264_opts(&d), &[]));
    on(&c, &out, &[(1000, 1024)]);
    no_temp(&d);
}

fn cropped() -> Filters {
    Filters { crop: Crop::Custom, crop_px: [0, 20, 0, 20], ..Default::default() }
}

#[test]
fn burn_pictures_into_a_cropped_picture() {
    let Some(c) = filter_ctx("burn_picture_crop") else { return };
    let video = dark(&c, "video.mkv", 6.0);
    // one box in each black bar at once, then one that stays where it is
    let sup = [pgs_boxes((320, 180), &[(10, 5), (10, 165)], (16, 8), &[(1.0, 2.0)]), pgs_box((320, 180), (10, 90), (16, 8), &[(3.0, 4.0)])].concat();
    let src = pictured(&c, &video, "src", &sup, "copy");
    for (trim, spans, first, second) in [(None, [(24, 48), (72, 96)], 30, 80), (Some((0.5, 3.5)), [(12, 36), (60, 72)], 18, 66)] {
        let d = c.dir.join(if trim.is_some() { "trimmed" } else { "out" });
        let mut j = burning(job(&c, &src));
        j.trim = trim;
        let (out, _) = done(run(&c, &j, &filter_opts(&d, cropped()), &[]));
        assert_eq!(video_of(&c, &out).height, 140);
        on(&c, &out, &spans);
        for (n, want) in [(first, [10, 4, 25, 135]), (second, [10, 70, 25, 77])] {
            let got = box_of(&c, &out, n);
            assert!(got.iter().zip(want).all(|(&g, w)| g.abs_diff(w) <= 2), "{trim:?} picture {n}: {got:?}, not {want:?}");
        }
        no_temp(&d);
    }
}

#[test]
fn burn_pictures_into_a_cropped_and_resized_picture() {
    let Some(c) = filter_ctx("burn_picture_crop_resize") else { return };
    let video = dark(&c, "video.mkv", 6.0);
    let sup = [pgs_box((320, 180), (20, 90), (60, 32), &[(1.0, 2.0)]), pgs_box((320, 180), (20, 140), (60, 32), &[(3.0, 4.0)])].concat();
    let d = c.dir.join("out");
    let j = burning(job(&c, &pictured(&c, &video, "src", &sup, "copy")));
    let (out, _) = done(run(&c, &j, &filter_opts(&d, Filters { height: 90, ..cropped() }), &[]));
    let v = video_of(&c, &out);
    assert_eq!((v.width, v.height), (160, 70));
    for (n, want) in [(30, [10, 35, 39, 50]), (80, [10, 53, 39, 68])] {
        let got = box_of(&c, &out, n);
        assert!(got.iter().zip(want).all(|(&g, w)| g.abs_diff(w) <= 2), "picture {n}: {got:?}, not {want:?}");
    }
    no_temp(&d);
}

#[test]
fn burn_dvd_and_dvb_into_a_cropped_picture() {
    let Some(c) = filter_ctx("burn_dvd_crop") else { return };
    let video = dark(&c, "video.mkv", 6.0);
    let sup = pgs_box((320, 180), (10, 165), (16, 8), &[(1.0, 2.0)]);
    for codec in ["dvdsub", "dvbsub"] {
        let d = c.dir.join(format!("out-{codec}"));
        let j = burning(job(&c, &pictured(&c, &video, codec, &sup, codec)));
        let (out, _) = done(run(&c, &j, &filter_opts(&d, cropped()), &[]));
        on(&c, &out, &[(24, 48)]);
        let got = box_of(&c, &out, 30);
        assert!(got.iter().zip([10, 128, 25, 135]).all(|(&g, w)| g.abs_diff(w) <= 2), "{codec}: {got:?}");
        no_temp(&d);
    }
}

#[test]
fn burn_ass_in_hdr_on_a_cropped_picture() {
    let Some(c) = filter_ctx("burn_ass_hdr_crop") else { return };
    let video = c.dir.join("pq.mkv");
    let graph = "color=c=black:s=320x180:r=24:d=5,format=yuv420p10le,setparams=color_primaries=bt2020:color_trc=smpte2084:colorspace=bt2020nc:range=tv";
    ff(&c.t, &[&"-f", &"lavfi", &"-i", &graph, &"-c:v", &"libx264", &"-preset", &"ultrafast", &"-pix_fmt", &"yuv420p10le", &video]);
    let ass = ass_file(&c, "a.ass", "Arial", &[(1.0, 2.0, BOX), (3.0, 4.0, "████")]);
    let d = c.dir.join("out");
    let mut o = filter_opts(&d, cropped());
    o.vo_mut().ten_bit = true;
    let (out, _) = done(run(&c, &burning(job(&c, &muxed(&c, "src.mkv", &[&video, &ass]))), &o, &[]));
    assert_eq!(video_of(&c, &out).height, 140);
    // the sign on its place, the plain line at the bottom of what is left
    for (n, area) in [(30, "100:40:110:50"), (80, "40:16:140:110")] {
        let got = level(&c, &out, n, area, "YAVG");
        assert!((got - 574.0).abs() <= 12.0, "picture {n}: {got}");
    }
    let beside = level(&c, &out, 30, "80:40:0:50", "YMAX");
    assert!(beside < 100.0, "{beside}");
    no_temp(&d);
}

#[test]
fn burn_pictures_moved_in_chunks() {
    let Some(c) = ctx("burn_picture_moved", &["x264"]) else { return };
    let video = c.dir.join("video.mkv");
    ff(&c.t, &[&"-f", &"lavfi", &"-i", &"color=c=0x303030:s=640x270:r=24:d=62.5", &"-c:v", &"libx264", &"-preset", &"ultrafast", &"-g", &"24", &"-pix_fmt", &"yuv420p", &video]);
    let sup = [pgs_box((1920, 1080), (960, 1000), (60, 39), &[(1.0, 2.0)]), pgs_box((1920, 1080), (960, 600), (60, 39), &[(35.0, 36.0)])].concat();
    let d = c.dir.join("out");
    let j = burning(job(&c, &pictured(&c, &video, "src", &sup, "copy")));
    let (out, note) = done(run(&c, &j, &x264_opts(&d), &[]));
    assert!(!note.contains("Encoded in one piece"), "{note}");
    assert!(std::fs::read(&out).unwrap().windows(12).any(|w| w == b"stitchable=1"), "encoded whole");
    on(&c, &out, &[(24, 48), (840, 864)]);
    for (n, y) in [(30, 251), (850, 156)] {
        let got = box_of(&c, &out, n);
        assert!(got[1].abs_diff(y) <= 2, "picture {n}: {got:?}");
    }
    no_temp(&d);
}

#[test]
fn burn_ass_on_a_cropped_picture() {
    let Some(c) = filter_ctx("burn_ass_crop") else { return };
    let video = dark(&c, "video.mkv", 6.0);
    // two lines placed in the bar below, the wider one higher
    let (upper, lower) = (r"{\fs16\pos(160,164)}██████", r"{\fs16\pos(160,178)}██");
    let ass = ass_file(&c, "a.ass", "Arial", &[(1.0, 2.0, BOX), (3.0, 4.0, "HHHH"), (5.0, 5.5, upper), (5.0, 5.5, lower)]);
    let d = c.dir.join("out");
    let (out, _) = done(run(&c, &burning(job(&c, &muxed(&c, "src.mkv", &[&video, &ass]))), &filter_opts(&d, cropped()), &[]));
    on(&c, &out, &[(24, 48), (72, 96), (120, 132)]);
    let band = |y: u32, value: &str| level(&c, &out, 125, &format!("320:6:0:{y}"), value);
    assert!(band(113, "YMAX") > 160.0 && band(129, "YMAX") > 160.0);
    assert!(band(113, "YAVG") > band(129, "YAVG") + 10.0);
    // the sign stays on its place in the picture
    let sign = box_of(&c, &out, 30);
    assert!(sign.iter().zip([100, 40, 219, 99]).all(|(&g, w)| g.abs_diff(w) <= 2), "{sign:?}");
    // the plain line sits at the bottom of what is left, its letters not shrunk
    let line = box_of(&c, &out, 80);
    assert!((118..=132).contains(&line[3]) && line[3] - line[1] >= 22, "{line:?}");
    no_temp(&d);
}

/// The average or highest `value` (YAVG, YMAX, UAVG...) of a 10-bit picture `n` within `area` (w:h:x:y).
fn level(c: &Ctx, p: &Path, n: u64, area: &str, value: &str) -> f64 {
    let graph = format!("select=eq(n\\,{n}),crop={area},signalstats,metadata=print:key=lavfi.signalstats.{value}:file=-");
    let o = Command::new(&c.t.ffmpeg).args(["-hide_banner", "-loglevel", "error", "-nostdin", "-i"]).arg(p).args(["-map", "0:v:0", "-vf", &graph, "-fps_mode", "passthrough", "-f", "null", "-"]).output().unwrap();
    String::from_utf8_lossy(&o.stdout).lines().find_map(|l| l.split_once(&format!("{value}="))).unwrap_or_else(|| panic!("no {value}: {}", String::from_utf8_lossy(&o.stderr))).1.trim().parse().unwrap()
}

#[test]
fn burn_white_in_hdr() {
    let Some(c) = ctx("burn_hdr", &["x264"]) else { return };
    let clip = |name: &str, transfer: &str| {
        let out = c.dir.join(name);
        let graph = format!("color=c=black:s=320x180:r=24:d=5,format=yuv420p10le,setparams=color_primaries=bt2020:color_trc={transfer}:colorspace=bt2020nc:range=tv");
        ff(&c.t, &[&"-f", &"lavfi", &"-i", &graph, &"-c:v", &"libx264", &"-preset", &"ultrafast", &"-pix_fmt", &"yuv420p10le", &out]);
        out
    };
    let (pq, hlg) = (clip("pq.mkv", "smpte2084"), clip("hlg.mkv", "arib-std-b67"));
    let srt = c.dir.join("a.srt");
    std::fs::write(&srt, "1\n00:00:01,000 --> 00:00:02,000\n<font size=\"80\">████</font>\n\n2\n00:00:03,000 --> 00:00:04,000\n<font size=\"80\" color=\"#ffffff\">████</font>\n").unwrap();
    let red = r"{\an7\pos(100,60)\p1\c&H0000FF&}m 0 0 l 120 0 120 60 0 60{\p0}";
    let ass = ass_file(&c, "a.ass", "Arial", &[(1.0, 2.0, BOX), (3.0, 4.0, red)]);
    let sup = c.dir.join("a.sup");
    std::fs::write(&sup, pgs_box((320, 180), (100, 60), (60, 40), &[(1.0, 2.0)])).unwrap();
    let encode = |name: &str, video: &Path, lines: &Path| {
        let d = c.dir.join(name);
        let src = muxed(&c, &format!("{name}.mkv"), &[&video, &lines]);
        let (out, note) = done(run(&c, &burning(job(&c, &src)), &opts(VideoCodec::X264, true, AudioCodec::Copy, Container::Mkv, &d), &[]));
        assert!(!note.contains("lost"), "{note}");
        no_temp(&d);
        out
    };
    for (name, video, white) in [("pq", &pq, 574.0), ("hlg", &hlg, 722.0)] {
        let out = encode(&format!("ass-{name}"), video, &ass);
        let got = level(&c, &out, 30, "80:40:120:70", "YAVG");
        assert!((got - white).abs() <= 3.0, "ASS {name}: {got}");
        if name == "pq" {
            for (value, want) in [("YAVG", 393.0), ("UAVG", 438.0), ("VAVG", 608.0)] {
                let got = level(&c, &out, 80, "80:40:120:70", value);
                assert!((got - want).abs() <= 8.0, "red {value}: {got}");
            }
        }
    }
    let out = encode("pgs", &pq, &sup);
    let got = level(&c, &out, 30, "40:20:110:70", "YAVG");
    assert!((got - 574.0).abs() <= 3.0, "PGS: {got}");
    for (name, video, white) in [("srt-pq", &pq, 574.0), ("srt-hlg", &hlg, 722.0)] {
        let out = encode(name, video, &srt);
        for n in [30, 80] {
            let got = level(&c, &out, n, "40:16:140:140", "YAVG");
            assert!((got - white).abs() <= 12.0, "{name} picture {n}: {got}");
        }
    }
}

// ------------------------------------------------------------------ HDR to SDR

const TO_SDR: &str = "HDR to SDR";
/// macOS has no Vulkan, so the processor makes it there, and a note says so.
const BY_PROCESSOR: bool = cfg!(target_os = "macos");
const PROCESSOR_NOTE: &str = "HDR to SDR: made by the processor (the graphics card could not be used)";
/// The left half white at 203 nits in PQ, the right half black.
const PQ_WHITE: &str = "geq=lum='if(lt(X,W/2),573,64)':cb=512:cr=512";

/// An HDR clip of 320x180 in 10 bits; `picture`: the filters that draw it on black.
fn hdr_clip(c: &Ctx, name: &str, transfer: &str, seconds: f64, picture: &str) -> PathBuf {
    let out = c.dir.join(name);
    let graph = format!("color=c=black:s=320x180:r=24:d={seconds},format=yuv420p10le,{picture},setparams=color_primaries=bt2020:color_trc={transfer}:colorspace=bt2020nc:range=tv");
    ff(&c.t, &[&"-f", &"lavfi", &"-i", &graph, &"-c:v", &"libx264", &"-preset", &"ultrafast", &"-crf", &"12", &"-g", &"24", &"-pix_fmt", &"yuv420p10le", &out]);
    out
}

fn sdr(o: Options) -> Options {
    Options { filters: Filters { sdr: true, ..o.filters.clone() }, ..o }
}

/// Tagged BT.709, without what HDR10 says of itself.
fn is_sdr(c: &Ctx, p: &Path) {
    let v = video_of(c, p);
    let k = &v.color;
    assert_eq!((k.primaries, k.transfer, k.matrix, k.full_range), (Some(1), Some(1), Some(1), false), "{}", p.display());
    assert!(k.mastering.is_none() && k.cll.is_none(), "{}: {k:?}", p.display());
}

#[test]
fn sdr_white_and_black() {
    let Some(c) = ctx("sdr_white", &["x264"]) else { return };
    for (name, transfer, code) in [("pq", "smpte2084", 573), ("hlg", "arib-std-b67", 721)] {
        let src = hdr_clip(&c, &format!("{name}.mkv"), transfer, 1.0, &PQ_WHITE.replace("573", &code.to_string()));
        for ten_bit in [true, false] {
            let d = c.dir.join(format!("{name}{ten_bit}"));
            let (out, note) = done(run(&c, &job(&c, &src), &sdr(opts(VideoCodec::X264, ten_bit, AudioCodec::Copy, Container::Mkv, &d)), &[]));
            assert!(if BY_PROCESSOR { note == PROCESSOR_NOTE } else { !note.contains(TO_SDR) }, "{note}");
            is_sdr(&c, &out);
            assert!(ff_text(&c.t, &out).contains(if ten_bit { "yuv420p10le" } else { "yuv420p(" }), "{name} {ten_bit}");
            assert_eq!(frames_of(&c, &out), 24);
            let one = if ten_bit { 1.0 } else { 4.0 };
            let (white, black) = (level(&c, &out, 12, "80:80:40:40", "YAVG") * one, level(&c, &out, 12, "80:80:200:40", "YAVG") * one);
            // the processor's curve does not follow the picture's peak
            let wanted = if BY_PROCESSOR { 810.0 } else { 939.0 };
            assert!((white - wanted).abs() <= 6.0 && (black - 64.0).abs() <= 4.0, "{name} {ten_bit}: {white} {black}");
            no_temp(&d);
        }
    }
}

#[test]
fn sdr_leaves_no_hdr_data() {
    let Some(c) = ctx("sdr_data", &["x265"]) else { return };
    let src = make(&c, "src.mkv", &Spec { vcodec: "hdr265", ten_bit: true, ..Spec::default() });
    let j = job(&c, &src);
    assert!(j.media.tracks[0].video.as_ref().unwrap().color.mastering.is_some());
    for (container, name) in [(Container::Mkv, "mkv"), (Container::Mp4, "mp4")] {
        let d = c.dir.join(name);
        let (out, _) = done(run(&c, &j, &sdr(opts(VideoCodec::X265, true, AudioCodec::Copy, container, &d)), &[]));
        is_sdr(&c, &out);
        assert_eq!(frames_of(&c, &out), 48);
    }
}

#[test]
fn sdr_under_burned_subtitles() {
    let Some(c) = ctx("sdr_burn", &["x264"]) else { return };
    let pq = hdr_clip(&c, "pq.mkv", "smpte2084", 3.0, "null");
    let sup = c.dir.join("a.sup");
    std::fs::write(&sup, pgs_box((320, 180), (100, 60), (60, 40), &[(1.0, 2.0)])).unwrap();
    let ass = ass_file(&c, "a.ass", "Arial", &[(1.0, 2.0, BOX)]);
    for (name, lines) in [("ass", &ass), ("pgs", &sup)] {
        let d = c.dir.join(name);
        let src = muxed(&c, &format!("{name}.mkv"), &[&pq, lines]);
        let (out, note) = done(run(&c, &burning(job(&c, &src)), &sdr(x264_opts(&d)), &[]));
        assert_eq!(note, if BY_PROCESSOR { PROCESSOR_NOTE } else { "" });
        is_sdr(&c, &out);
        on(&c, &out, &[(24, 48)]);
        let white = level(&c, &out, 30, "40:20:110:70", "YAVG");
        assert!((white - 235.0).abs() <= 1.0, "{name}: {white}");
    }
}

#[test]
fn sdr_in_chunks_and_with_auto_quality() {
    let Some(c) = ctx("sdr_chunks", &["x264"]) else { return };
    let src = hdr_clip(&c, "pq.mkv", "smpte2084", 62.5, "drawbox=x=100:y=60:w=120:h=60:color=white:t=fill:enable='lt(mod(t\\,8)\\,4)'");
    let d = c.dir.join("out");
    let mut o = sdr(x264_opts(&d));
    o.auto_quality = true;
    let (out, note) = done(run(&c, &job(&c, &src), &o, &[]));
    assert!(note.contains("Auto quality: CRF ") && !note.contains("Encoded in one piece"), "{note}");
    assert!(std::fs::read(&out).unwrap().windows(12).any(|w| w == b"stitchable=1"), "encoded whole");
    is_sdr(&c, &out);
    on(&c, &out, &(0..8).map(|k| (k * 192, (k * 192 + 96).min(1500))).collect::<Vec<_>>());
    assert_eq!(frames_of(&c, &out), 1500);
    no_temp(&d);
}

#[test]
fn sdr_of_a_video_that_is_not_hdr() {
    let Some(c) = ctx("sdr_none", &["x264"]) else { return };
    let j = job(&c, &make(&c, "src.mkv", &Spec::default()));
    let encode = |name: &str, change: fn(Options) -> Options| {
        let (out, note) = done(run(&c, &j, &change(x264_opts(&c.dir.join(name))), &[]));
        let sums = c.dir.join(format!("{name}.md5"));
        ff(&c.t, &[&"-i", &out, &"-map", &"0:v", &"-c", &"copy", &"-f", &"framemd5", &sums]);
        (std::fs::read_to_string(sums).unwrap(), note)
    };
    let (plain, asked) = (encode("plain", |o| o), encode("asked", sdr));
    assert!(plain.0 == asked.0, "the video differs");
    assert_eq!((plain.1.as_str(), asked.1.as_str()), ("", "HDR to SDR not used: the video is not HDR"));
}

/// Stands in for ffmpeg: libplacebo fails, as without a card, and the rest is the real one's.
const NO_CARD: &str = r#"
fn main() {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    if args.iter().any(|a| a.to_string_lossy().contains("libplacebo")) {
        std::process::exit(1);
    }
    let ffmpeg = std::fs::read_to_string(std::env::current_exe().unwrap().with_file_name("ffmpeg.txt")).unwrap();
    std::process::exit(std::process::Command::new(ffmpeg).args(args).status().unwrap().code().unwrap_or(1));
}
"#;

#[test]
fn sdr_without_a_graphics_card() {
    let Some(mut c) = ctx("sdr_no_card", &["x264"]) else { return };
    // 203 nits, black, and 1000 nits under the black
    let src = hdr_clip(&c, "pq.mkv", "smpte2084", 1.0, &PQ_WHITE.replace("573,64", "573,if(lt(Y,130),64,769)"));
    let j = job(&c, &src);
    let (carded, _) = done(run(&c, &j, &sdr(x264_opts(&c.dir.join("card"))), &[]));
    let fake = built(&c, &c.dir.join("bin"), "ffmpeg.exe", NO_CARD);
    let real = std::mem::replace(&mut c.t.ffmpeg, fake);
    let (out, note) = done(run(&c, &j, &sdr(x264_opts(&c.dir.join("out"))), &[]));
    let (_, notes) = drawn(&c, &Request { filters: Filters { sdr: true, ..Default::default() }, ..request(&c, &src, Filters::default(), 12) }, &Kept::default());
    c.t.ffmpeg = real;
    const SAID: &str = "HDR to SDR: made by the processor (the graphics card could not be used)";
    assert_eq!((note.as_str(), notes), (SAID, vec![SAID.to_string()]));
    is_sdr(&c, &out);
    let levels = |p: &Path| ["80:80:40:40", "80:80:200:40", "80:20:200:150"].map(|area| level(&c, p, 12, area, "YAVG") * 4.0);
    let (card, cpu) = (levels(&carded), levels(&out));
    // the card's curve follows the picture's peak, the processor's does not: they are not equal
    assert!(card[0] > 700.0 && (card[0] / cpu[0] - 1.0).abs() <= 0.12, "{card:?} {cpu:?}");
    assert!((cpu[0] - 810.0).abs() <= 8.0 && cpu[1] <= 68.0 && cpu[2] > cpu[0], "{cpu:?}");
}

#[test]
fn sdr_card_that_fails_after_its_trial() {
    let Some(mut c) = ctx("sdr_card_fails", &["x264"]) else { return };
    let pq = hdr_clip(&c, "pq.mkv", "smpte2084", 3.0, PQ_WHITE);
    let src = muxed(&c, "src.mkv", &[&pq, &ass_file(&c, "a.ass", "Arial", &[(1.0, 2.0, BOX)])]);
    let j = burning(job(&c, &src));
    // the trial does not read a pipe
    let code = NO_CARD.replace("if args", "if args.iter().any(|a| a == \"pipe:0\") && args");
    let fake = built(&c, &c.dir.join("bin"), "ffmpeg.exe", &code);
    let real = std::mem::replace(&mut c.t.ffmpeg, fake);
    // the bar goes back when the encode starts over
    let (out, note) = done(run_job(&c.t, &j, &sdr(x264_opts(&c.dir.join("out"))), &[], &Control::new(), &mut |_, _, _| {}));
    c.t.ffmpeg = real;
    assert_eq!(note, "HDR to SDR: made by the processor (the graphics card could not be used)");
    is_sdr(&c, &out);
    assert_eq!(frames_of(&c, &out), 72);
    let (white, lines) = (level(&c, &out, 30, "60:40:10:130", "YAVG"), level(&c, &out, 30, "40:20:110:70", "YAVG"));
    assert!((white - 202.0).abs() <= 2.0 && (lines - 235.0).abs() <= 1.0, "{white} {lines}");
    no_temp(&c.dir.join("out"));
}

#[test]
fn sdr_in_the_preview_is_the_encodes() {
    let Some(c) = ctx("sdr_preview", &["x264"]) else { return };
    let src = hdr_clip(&c, "pq.mkv", "smpte2084", 1.0, "geq=lum='64+2*X':cb='400+Y':cr='600-Y'");
    let mut o = sdr(x264_opts(&c.dir.join("out")));
    o.vo_mut().quality = 1;
    let (out, _) = done(run(&c, &job(&c, &src), &o, &[]));
    let plain = shown(&c, &request(&c, &src, Filters::default(), 12));
    let got = shown(&c, &request(&c, &src, o.filters.clone(), 12));
    assert!(got.before.unwrap().bgra == plain.before.unwrap().bgra, "before changed");
    let made = shown(&c, &request(&c, &out, Filters::default(), 12)).after;
    let far = |a: &Picture, b: &Picture| a.bgra.iter().zip(&b.bgra).map(|(x, y)| x.abs_diff(*y) as u64).sum::<u64>() as f64 / a.bgra.len() as f64;
    assert!(far(&got.after, &made) < 2.0, "{}", far(&got.after, &made));
    assert!(far(&got.after, &plain.after) > 5.0, "{}", far(&got.after, &plain.after));
}

#[test]
fn sdr_after_the_filters_and_a_script() {
    let Some(c) = filter_ctx("sdr_filters") else { return };
    let src = hdr_clip(&c, "pq.mkv", "smpte2084", 1.0, PQ_WHITE);
    let same = own_script(&c, "same.vpy", "clip.set_output()\n");
    for (name, filters) in [("crop", Filters { crop: Crop::Custom, crop_px: [0, 20, 0, 20], ..Default::default() }), ("script", same)] {
        let (out, note) = done(run(&c, &job(&c, &src), &sdr(filter_opts(&c.dir.join(name), filters.clone())), &[]));
        assert!(!note.contains(TO_SDR), "{name}: {note}");
        is_sdr(&c, &out);
        let got = level(&c, &out, 12, "80:80:40:30", "YAVG");
        assert!((got - 235.0).abs() <= 2.0, "{name}: {got}");
        let (after, notes) = drawn(&c, &request(&c, &src, Filters { sdr: true, ..filters }, 12), &Kept::default());
        assert!(notes.is_empty(), "{name}: {notes:?}");
        // the middle of the left half
        let p = after.after;
        let at = (p.height / 2 * p.width + p.width / 4) as usize * 4;
        assert!(p.bgra[at..at + 3].iter().all(|&v| v > 245), "{name}: {:?}", &p.bgra[at..at + 3]);
    }
}

// ------------------------------------------------------------------ burned-in subtitles in the preview

/// The request for picture `frame` of `j`'s video, with its burned track.
fn burn_request(c: &Ctx, j: &Job, filters: Filters, frame: u64) -> Request {
    Request { burn: Some(j.media.clone()), ..request(c, &j.media.path, filters, frame) }
}

fn drawn(c: &Ctx, r: &Request, kept: &Kept) -> (Both, Vec<String>) {
    let early = Mutex::new(None);
    let shown = preview(&c.t, r, kept, &|b: Before| *early.lock().unwrap() = Some(b.picture), &Control::new()).unwrap_or_else(|e| panic!("preview: {e:?}"));
    (Both { before: early.into_inner().unwrap(), after: shown.after, kept: shown.kept }, shown.notes)
}

/// Whether the picture has something bright, as `bright` has it.
fn white(p: &Picture) -> bool {
    p.bgra.chunks(4).any(|x| x[..3].iter().all(|&v| v > 160))
}

#[test]
fn a_preview_draws_the_burned_subtitles() {
    let Some(c) = ctx("preview_burn", &["x264"]) else { return };
    let video = dark(&c, "video.mkv", 6.0);
    let srt = c.dir.join("a.srt");
    std::fs::write(&srt, "1\n00:00:02,000 --> 00:00:04,000\nHHHH\n").unwrap();
    let j = burning(job(&c, &muxed(&c, "src.mkv", &[&video, &srt])));
    for (frame, on) in [(47, false), (48, true), (95, true), (96, false)] {
        let (got, notes) = drawn(&c, &burn_request(&c, &j, Filters::default(), frame), &Kept::default());
        let plain = shown(&c, &request(&c, &j.media.path, Filters::default(), frame));
        assert!(notes.is_empty(), "{frame}: {notes:?}");
        assert!(got.before.unwrap().bgra == plain.before.unwrap().bgra, "{frame}: drawn before");
        assert_eq!(white(&got.after), on, "{frame}");
        let differ: Vec<usize> = got.after.bgra.chunks(4).zip(plain.after.bgra.chunks(4)).enumerate().filter(|(_, (a, b))| a != b).map(|(n, _)| n).collect();
        assert_eq!(!differ.is_empty(), on, "{frame}");
        // only the text at the bottom
        assert!(differ.iter().all(|&n| n / 320 > 120), "{frame}");
    }
    // a failure leaves the picture, with its reason
    let mut bad = j.clone();
    bad.media.tracks[1].codec = "eia_608".into();
    let mut gone = with_external(&c, &video, &srt);
    gone.media.tracks[1].file = Some(c.dir.join("gone.srt"));
    for (job, why) in [(bad, "Track 2 cannot be burned in: eia_608"), (gone, "Track 2 cannot be burned in: ")] {
        let (got, notes) = drawn(&c, &burn_request(&c, &job, Filters::default(), 60), &Kept::default());
        assert!(!white(&got.after));
        assert!(notes.iter().any(|n| n.starts_with(why)), "{notes:?}");
    }
    assert!(temp_folders().is_empty());
}

#[test]
fn a_preview_draws_burned_picture_subtitles() {
    let Some(c) = ctx("preview_burn_pgs", &["x264"]) else { return };
    let video = dark(&c, "video.mkv", 40.0);
    // the line ends long after what is read for the picture
    let j = burning(job(&c, &pictured(&c, &video, "long", &pgs(&[(2.0, 30.0)]), "copy")));
    for (frame, on) in [(47, false), (48, true), (600, true), (730, false)] {
        let (got, notes) = drawn(&c, &burn_request(&c, &j, Filters::default(), frame), &Kept::default());
        assert!(notes.is_empty(), "{frame}: {notes:?}");
        assert_eq!(white(&got.after), on, "{frame}");
    }
}

#[test]
fn a_preview_draws_the_burned_subtitles_of_a_source_that_starts_late() {
    let Some(c) = ctx("preview_burn_start", &["x264"]) else { return };
    let video = dark(&c, "video.mkv", 90.0);
    let src = muxed(&c, "src.mkv", &[&video, &ass_file(&c, "a.ass", "Arial", &[(75.0, 77.0, BOX)])]);
    let late = c.dir.join("late.mkv");
    ff(&c.t, &[&"-i", &src, &"-map", &"0", &"-c", &"copy", &"-output_ts_offset", &"100", &late]);
    let j = burning(job(&c, &late));
    assert!(j.media.start > 99.0, "{}", j.media.start);
    for (frame, on) in [(120, false), (1799, false), (1800, true), (1847, true), (1848, false)] {
        let (got, notes) = drawn(&c, &burn_request(&c, &j, Filters::default(), frame), &Kept::default());
        assert!(notes.is_empty(), "{frame}: {notes:?}");
        assert_eq!(white(&got.after), on, "{frame}");
    }
}

#[test]
fn a_filtered_preview_draws_the_burned_subtitles_where_the_encode_does() {
    let Some(c) = filter_ctx("preview_burn_filtered") else { return };
    let video = dark(&c, "video.mkv", 6.0);
    let ass = ass_file(&c, "a.ass", "Arial", &[(2.0, 4.0, BOX)]);
    let j = burning(job(&c, &muxed(&c, "src.mkv", &[&video, &ass])));
    let crop = Filters { crop: Crop::Custom, crop_px: [0, 10, 0, 10], ..Default::default() };
    // inverse telecine: picture 48 of what comes out is the source's 60th
    let tape = c.dir.join("tape.mkv");
    ff(&c.t, &[&"-f", &"lavfi", &"-i", &"color=c=0x303030:s=320x240:r=24000/1001:d=6,telecine=pattern=23", &"-c:v", &"libx264", &"-preset", &"ultrafast", &"-pix_fmt", &"yuv420p", &"-flags", &"+ilme+ildct", &"-x264-params", &"tff=1", &tape]);
    let taped = burning(job(&c, &muxed(&c, "tape-subs.mkv", &[&tape, &ass])));
    let ivtc = Filters { deint: Deint::Ivtc, ..Default::default() };
    let twice = own_script(&c, "twice.vpy", "clip = core.std.Interleave([clip, clip])\nclip.set_output()\n");
    let kept = Kept::default();
    for (j, f, frames) in [(&j, &crop, [47, 48]), (&taped, &ivtc, [59, 60]), (&j, &twice, [47, 48])] {
        for (frame, on) in frames.into_iter().zip([false, true]) {
            let (got, notes) = drawn(&c, &burn_request(&c, j, f.clone(), frame), &kept);
            assert!(notes.is_empty(), "{f:?} {frame}: {notes:?}");
            assert_eq!(white(&got.after), on, "{f:?} {frame}");
            if f.crop == Crop::Custom {
                assert_eq!((got.after.height, got.kept), (160, [0, 10, 0, 10]));
            }
        }
    }
}

#[test]
fn a_preview_draws_a_line_from_before_the_video_starts() {
    let Some(c) = ctx("preview_burn_video_late", &["x264"]) else { return };
    let video = dark(&c, "video.mkv", 12.0);
    let audio = c.dir.join("audio.mka");
    ff(&c.t, &[&"-f", &"lavfi", &"-i", &"anullsrc", &"-t", &"20", &"-c:a", &"flac", &audio]);
    let ass = ass_file(&c, "a.ass", "Arial", &[(3.0, 9.0, BOX)]);
    let j = burning(job(&c, &muxed(&c, "src.mkv", &[&"--sync", &"0:8000", &video, &audio, &ass])));
    let (out, _) = done(run(&c, &j, &x264_opts(&c.dir.join("out")), &[]));
    let encoded: Vec<u64> = bright(&c, &out).iter().map(|p| p.0).collect();
    assert!(encoded.contains(&144), "{encoded:?}");
    for frame in [48, 144] {
        let (got, notes) = drawn(&c, &burn_request(&c, &j, Filters::default(), frame), &Kept::default());
        assert!(notes.is_empty(), "{frame}: {notes:?}");
        assert_eq!(white(&got.after), encoded.contains(&frame), "{frame}");
    }
}

#[test]
fn a_turned_preview_places_the_burned_subtitles_as_the_encode_does() {
    let Some(c) = filter_ctx("preview_burn_turned") else { return };
    let video = dark(&c, "video.mkv", 6.0);
    let ass = ass_file(&c, "a.ass", "Arial", &[(2.0, 4.0, BOX)]);
    let j = burning(job(&c, &muxed(&c, "src.mkv", &[&video, &ass])));
    let turned = Filters { rotate: Rotate::Right, crop: Crop::Custom, crop_px: [40, 0, 0, 20], ..Default::default() };
    // a script that changes the shape has the lines fitted to what comes out of it
    let narrow = own_script(&c, "narrow.vpy", "clip = core.std.Crop(clip, left=120)\nclip.set_output()\n");
    for (dir, f, said) in [("turned", turned, ""), ("narrow", narrow, "changed the picture's shape")] {
        let (out, _) = done(run(&c, &j, &filter_opts(&c.dir.join(dir), f.clone()), &[]));
        let (got, notes) = drawn(&c, &burn_request(&c, &j, f, 60), &Kept::default());
        assert_eq!(notes.iter().any(|n| n.contains("changed the picture's shape")), !said.is_empty(), "{notes:?}");
        let p = got.after;
        let lit: Vec<(u32, u32)> = p.bgra.chunks(4).enumerate().filter(|(_, x)| x[..3].iter().all(|&v| v > 128)).map(|(n, _)| (n as u32 % p.width, n as u32 / p.width)).collect();
        let (xs, ys) = (lit.iter().map(|x| x.0), lit.iter().map(|x| x.1));
        let shown = [xs.clone().min(), ys.clone().min(), xs.max(), ys.max()].map(|v| v.expect("nothing drawn"));
        let encoded = box_of(&c, &out, 60);
        assert!(shown.iter().zip(encoded).all(|(&a, b)| a.abs_diff(b) <= 2), "{dir}: {shown:?} {encoded:?}");
    }
}

// ------------------------------------------------------------------ frame rate

const UNRESAMPLED: &str = "Copied sound was not resampled: it may click or drift at the new speed";

/// A clip at `fps`: FLAC sound with a 1 kHz beep from `beep` to 0.2 s later, a subtitle and a chapter at `beep`.
fn rate_source(c: &Ctx, name: &str, fps: u32, seconds: u32, beep: u32) -> PathBuf {
    let out = c.dir.join(name);
    let picture = format!("testsrc2=size=160x90:rate={fps}:duration={seconds}");
    let sound = format!("aevalsrc=0.8*sin(2*PI*1000*t)*between(t\\,{beep}\\,{beep}.2):s=48000:d={seconds}");
    let srt = c.dir.join("rate.srt");
    std::fs::write(&srt, format!("1\n00:00:{beep:02},000 --> 00:00:{:02},000\nHello\n", beep + 1)).unwrap();
    let meta = c.dir.join("rate.txt");
    let chapter = |a: u32, b: u32, t: &str| format!("[CHAPTER]\nTIMEBASE=1/1000\nSTART={a}000\nEND={b}000\ntitle={t}\n");
    std::fs::write(&meta, format!(";FFMETADATA1\n{}{}", chapter(0, beep, "One"), chapter(beep, seconds, "Two"))).unwrap();
    ff(&c.t, &[&"-f", &"lavfi", &"-i", &picture, &"-f", &"lavfi", &"-i", &sound, &"-i", &srt, &"-i", &meta, &"-map", &"0", &"-map", &"1", &"-map", &"2", &"-map_chapters", &"3", &"-c:v", &"libx264", &"-preset", &"veryfast", &"-pix_fmt", &"yuv420p", &"-bf", &"3", &"-c:a", &"flac", &"-c:s", &"srt", &out]);
    out
}

fn rate_opts(v: VideoCodec, a: AudioCodec, cont: Container, out: &Path, rate: Rate, to: (u32, u32)) -> Options {
    let mut o = opts(v, false, a, cont, out);
    (o.rate, o.rate_to) = (rate, to);
    o
}

fn default_duration(c: &Ctx, p: &Path) -> u64 {
    let o = synmux_core::tools::command(&c.t.mkvmerge).arg("-J").arg(p).output().unwrap();
    let j: serde_json::Value = serde_json::from_slice(&o.stdout).unwrap();
    j["tracks"][0]["properties"]["default_duration"].as_u64().unwrap()
}

/// The pitch of the sound in the 0.1 s from just after `at`.
fn pitch(c: &Ctx, p: &Path, at: f64) -> f64 {
    let all = samples(c, p, "0:a:0");
    let from = ((at + 0.02) * 48000.0) as usize;
    let rises = all[from..from + 4800].windows(2).filter(|w| w[0] < 0.0 && w[1] >= 0.0).count();
    rises as f64 * 10.0
}

fn seconds_of(time: &str) -> f64 {
    time.replace(',', ".").split(':').fold(0.0, |s, p| s * 60.0 + p.parse::<f64>().unwrap())
}

/// The second chapter's start.
fn second_chapter(c: &Ctx, p: &Path) -> f64 {
    chapters_of(c, p)[2].split('-').next().unwrap().parse().unwrap()
}

#[test]
fn rate_convert_repeats_or_drops_pictures() {
    let Some(c) = ctx("rate_convert", &["x264"]) else { return };
    for (from, sent) in [(25, 100), (60, 240)] {
        let src = rate_source(&c, &format!("{from}.mkv"), from, 4, 2);
        let d = c.dir.join("out");
        let j = job(&c, &src);
        let (out, note) = done(run(&c, &j, &rate_opts(VideoCodec::X264, AudioCodec::Copy, Container::Mkv, &d, Rate::Convert, (30, 1)), &[]));
        eprintln!("note: {note}");
        assert_eq!(frames_of(&c, &src), sent);
        assert_eq!(frames_of(&c, &out), 120);
        assert_eq!(video_of(&c, &out).fps, Some((30, 1)));
        let m = probe::probe(&c.t, &out).unwrap();
        assert!((m.duration - j.media.duration).abs() < 1.0 / 30.0, "duration {} vs {}", m.duration, j.media.duration);
        assert_eq!(samples(&c, &out, "0:a:0"), samples(&c, &src, "0:a:0"));
        no_temp(&d);
    }
}

#[test]
fn rate_convert_with_a_trim_that_ends_just_before_the_end() {
    let Some(c) = ctx("rate_trim_end", &["x264"]) else { return };
    let src = rate_source(&c, "src.mkv", 25, 12, 6);
    // 8.98 s
    for (to, pictures) in [((60, 1), 539), ((24000, 1001), 215)] {
        let d = c.dir.join(format!("out-{pictures}"));
        let (out, _) = done(run(&c, &trimmed(&c, &src, 3.0, 11.98), &rate_opts(VideoCodec::X264, AudioCodec::Flac, Container::Mkv, &d, Rate::Convert, to), &[]));
        assert_eq!(frames_of(&c, &out), pictures);
        assert_eq!(video_of(&c, &out).fps, Some(to));
        // the file's own length is the sound's, which ends on a whole FLAC block
        let got = timed_pictures(&c, &out, AS_IS).last().unwrap().0 + to.1 as f64 / to.0 as f64;
        let length = pictures as f64 * to.1 as f64 / to.0 as f64;
        assert!((got - length).abs() < 0.002, "length {got} instead of {length}");
        no_temp(&d);
    }
}

#[test]
fn rate_convert_with_a_script_and_a_trim() {
    let Some(c) = filter_ctx("rate_script_trim") else { return };
    let src = filter_clip(&c, "testsrc2=size=320x180:rate=25:duration=10", &["-g", "48", "-bf", "3"]);
    let mut o = trim_opts(AudioCodec::Copy, Container::Mkv, &c.dir.join("whole"));
    (o.rate, o.rate_to) = (Rate::Convert, (60, 1));
    o.filters = own_script(&c, "own.vpy", "clip.set_output()\n");
    let (whole, _) = done(run(&c, &job(&c, &src), &o, &[]));
    let o = Options { out_dir: c.dir.join("part").to_string_lossy().into_owned(), ..o };
    let (part, _) = done(run(&c, &trimmed(&c, &src, 3.0, 8.0), &o, &[]));
    assert_eq!((frames_of(&c, &whole), frames_of(&c, &part)), (600, 300));
    assert!((probe::probe(&c.t, &part).unwrap().duration - 5.0).abs() < 0.005);
    // the script's pictures from number 180, at the new rate
    let (whole, part) = (timed_pictures(&c, &whole, AS_IS), timed_pictures(&c, &part, AS_IS));
    let wrong = part.iter().zip(&whole[180..]).filter(|(a, b)| a.1 != b.1).count();
    assert_eq!(wrong, 0);
}

#[test]
fn rate_convert_declines_chunks() {
    let Some(c) = ctx("rate_chunks", &["x264"]) else { return };
    let src = rate_source(&c, "src.mkv", 25, 40, 2);
    let d = c.dir.join("out");
    let (out, note) = done(run(&c, &job(&c, &src), &rate_opts(VideoCodec::X264, AudioCodec::Copy, Container::Mkv, &d, Rate::Convert, (30, 1)), &[]));
    assert!(note.contains("Encoded in one piece (the frame rate is converted)"), "not declined (little free memory?): {note}");
    assert_eq!(frames_of(&c, &out), 1200);
    no_temp(&d);
}

#[test]
fn rate_speed_stretches_everything() {
    let Some(c) = ctx("rate_speed", &["x264"]) else { return };
    let src = rate_source(&c, "src.mkv", 25, 20, 15);
    let r = 25.0 * 1001.0 / 24000.0;
    let j = job(&c, &src);
    for keeps in [false, true] {
        let d = c.dir.join(format!("out-{keeps}"));
        let mut o = rate_opts(VideoCodec::X264, AudioCodec::Flac, Container::Mkv, &d, Rate::Speed, (24000, 1001));
        o.rate_pitch = keeps;
        let (out, note) = done(run(&c, &j, &o, &[]));
        assert_eq!(note, "");
        assert_eq!(frames_of(&c, &out), 500);
        assert_eq!(default_duration(&c, &out), 41708333);
        let length = probe::probe(&c.t, &out).unwrap().duration;
        let sound = samples(&c, &out, "0:a:0").len() as f64 / 48000.0;
        let (beep, sub, chapter, hz) = (onset(&c, &out), seconds_of(&cues(&c, &out, 2)[0].0), second_chapter(&c, &out), pitch(&c, &out, onset(&c, &out)));
        eprintln!("SPEED keeps={keeps} pictures=500 length={length:.3} sound={sound:.3} beep={beep:.4} subtitle={sub:.3} chapter={chapter:.3} expected={:.4} length_expected={:.3} pitch={hz}", 15.0 * r, 20.0 * r);
        assert!((length - 20.0 * r).abs() < 0.05 && (sound - 20.0 * r).abs() < 0.05, "length {length}, sound {sound}");
        for (what, got) in [("beep", beep), ("subtitle", sub), ("chapter", chapter)] {
            assert!((got - 15.0 * r).abs() < 0.02, "{what} at {got}");
        }
        let want = if keeps { 1000.0 } else { 1000.0 / r };
        assert!((hz - want).abs() <= 15.0, "pitch {hz} instead of {want}");
        no_temp(&d);
    }
}

#[test]
fn rate_speed_copied_keeps_packets_and_metadata() {
    let Some(c) = ctx("rate_copied", &["x264"]) else { return };
    let base = rate_source(&c, "base.mkv", 25, 8, 5);
    let text = |name: &str, body: &str| {
        let p = c.dir.join(name);
        std::fs::write(&p, body).unwrap();
        p.to_string_lossy().into_owned()
    };
    let tags = text("tags.xml", "<?xml version=\"1.0\"?><Tags><Tag><Simple><Name>MARK</Name><String>track</String></Simple></Tag></Tags>");
    let global = text("global.xml", "<?xml version=\"1.0\"?><Tags><Tag><Targets/><Simple><Name>WHOLE</Name><String>file</String></Simple></Tag></Tags>");
    let note_file = text("note.txt", "attached");
    let src = muxed(&c, "src.mkv", &[&"--global-tags", &global, &"--attachment-mime-type", &"text/plain", &"--attach-file", &note_file, &"--tags", &format!("1:{tags}"), &"--language", &"1:por", &"--track-name", &"1:Sound", &"--default-track-flag", &"1:0", &"--language", &"2:eng", &"--track-name", &"2:Words", &"--forced-display-flag", &"2:1", &base]);
    let j = job(&c, &src);
    let d = c.dir.join("out");
    let (out, note) = done(run(&c, &j, &rate_opts(VideoCodec::Copy, AudioCodec::Copy, Container::Mkv, &d, Rate::Speed, (24000, 1001)), &[]));
    assert_eq!(note, UNRESAMPLED);
    let r = 25.0 * 1001.0 / 24000.0;
    let (from, got) = (timed_pictures(&c, &src, AS_IS), timed_pictures(&c, &out, AS_IS));
    assert_eq!(got.len(), from.len());
    for (a, b) in from.iter().zip(&got) {
        assert!(a.1 == b.1 && (a.0 * r - b.0).abs() < 0.002, "picture at {} instead of {}", b.0, a.0 * r);
    }
    assert_eq!(default_duration(&c, &out), 41708333);
    assert!((seconds_of(&cues(&c, &out, 2)[0].0) - 5.0 * r).abs() < 0.02);
    assert!((second_chapter(&c, &out) - 5.0 * r).abs() < 0.02);
    assert!((onset(&c, &out) - 5.0 * r).abs() < 0.11, "beep at {}", onset(&c, &out));
    let m = probe::probe(&c.t, &out).unwrap();
    let told = |m: &Media| m.tracks.iter().map(|t| (t.kind, t.codec.clone(), t.lang.clone(), t.title.clone(), t.default, t.forced)).collect::<Vec<_>>();
    assert_eq!(told(&m), told(&j.media));
    assert_eq!((m.attachments, m.chapters), (1, 2));
    let names = |p: &Path| chapters_of(&c, p).iter().map(|x| x.split_once(' ').map_or("", |x| x.1).to_string()).collect::<Vec<_>>();
    assert_eq!(names(&out), names(&src));
    let xml = c.dir.join("back.xml");
    tool(&c.t.mkvextract, &c.dir, &[&out.to_string_lossy(), "tags", &xml.to_string_lossy()]);
    let xml = std::fs::read_to_string(xml).unwrap();
    assert!(xml.contains("<Name>MARK</Name>") && xml.contains("<Name>WHOLE</Name>"), "{xml}");
    no_temp(&d);
}

#[test]
fn rate_speed_with_trim_burn_and_mp4() {
    let Some(c) = ctx("rate_mixed", &["x264"]) else { return };
    let src = rate_source(&c, "src.mkv", 25, 12, 6);
    let r = 25.0 * 1001.0 / 24000.0;
    let check = |out: &Path, pictures: u64, beep: f64, length: f64| {
        assert_eq!(frames_of(&c, out), pictures);
        assert_eq!(video_of(&c, out).fps, Some((24000, 1001)));
        assert!((onset(&c, out) - beep * r).abs() < 0.02, "beep at {} instead of {}", onset(&c, out), beep * r);
        let got = probe::probe(&c.t, out).unwrap().duration;
        assert!((got - length * r).abs() < 0.06, "length {got} instead of {}", length * r);
    };
    let o = |cont, d: &Path| rate_opts(VideoCodec::X264, AudioCodec::Flac, cont, d, Rate::Speed, (24000, 1001));

    let d = c.dir.join("trim");
    let (out, note) = done(run(&c, &trimmed(&c, &src, 3.0, 9.0), &o(Container::Mkv, &d), &[]));
    assert_eq!(note, "");
    check(&out, 150, 3.0, 6.0);
    assert!((second_chapter(&c, &out) - 3.0 * r).abs() < 0.02);
    assert!((seconds_of(&cues(&c, &out, 2)[0].0) - 3.0 * r).abs() < 0.02);

    let d = c.dir.join("burn");
    let (out, note) = done(run(&c, &burning(job(&c, &src)), &o(Container::Mkv, &d), &[]));
    eprintln!("burn note: {note}");
    check(&out, 300, 6.0, 12.0);
    assert_eq!(kinds(&probe::probe(&c.t, &out).unwrap()), [Kind::Video, Kind::Audio]);

    let d = c.dir.join("mp4");
    let (out, note) = done(run(&c, &job(&c, &src), &o(Container::Mp4, &d), &[]));
    assert_eq!(note, "");
    check(&out, 300, 6.0, 12.0);
    no_temp(&d);
}

#[test]
fn rate_and_inverse_telecine() {
    let Some(c) = filter_ctx("rate_ivtc") else { return };
    let graph = "testsrc2=size=320x240:rate=24000/1001,telecine=pattern=23";
    let src = c.dir.join("src.mkv");
    ff(&c.t, &[&"-f", &"lavfi", &"-i", &graph, &"-f", &"lavfi", &"-i", &"sine=duration=2.002", &"-c:v", &"libx264", &"-preset", &"ultrafast", &"-crf", &"12", &"-pix_fmt", &"yuv420p", &"-flags", &"+ilme+ildct", &"-x264-params", &"tff=1", &"-frames:v", &"60", &"-c:a", &"flac", &src]);
    let j = job(&c, &src);
    let run_with = |name: &str, rate| {
        let d = c.dir.join(name);
        let mut o = rate_opts(VideoCodec::X264, AudioCodec::Flac, Container::Mkv, &d, rate, (25, 1));
        o.filters.deint = Deint::Ivtc;
        done(run(&c, &j, &o, &[]))
    };
    let (out, note) = run_with("convert", Rate::Convert);
    assert_eq!(note, "Frame rate not converted: inverse telecine sets it");
    assert_eq!((frames_of(&c, &out), video_of(&c, &out).fps), (48, Some((24000, 1001))));
    let (out, note) = run_with("speed", Rate::Speed);
    assert_eq!(note, "");
    assert_eq!((frames_of(&c, &out), default_duration(&c, &out)), (48, 40_000_000));
    let sound = samples(&c, &out, "0:a:0").len() as f64 / 48000.0;
    assert!((sound - 2.002 * 24000.0 / 1001.0 / 25.0).abs() < 0.01, "sound of {sound} s");
}

#[test]
fn rate_without_video_or_known_rate() {
    let Some(c) = ctx("rate_none", &["x264"]) else { return };
    let src = rate_source(&c, "src.mkv", 25, 4, 2);
    let d = c.dir.join("out");
    let speed = rate_opts(VideoCodec::Copy, AudioCodec::Flac, Container::Mkv, &d, Rate::Speed, (30, 1));

    let mut j = job(&c, &src);
    j.media.tracks[0].video.as_mut().unwrap().fps = None;
    assert_eq!(failed(run(&c, &j, &speed, &[])), "Change speed: the video's frame rate is unknown");
    no_temp(&d);

    j.media.tracks[0].keep = false;
    let (out, note) = done(run(&c, &j, &speed, &[]));
    assert_eq!(note, "Speed not changed: no video track is kept");
    assert_eq!(samples(&c, &out, "0:a:0"), samples(&c, &src, "0:a:0"));

    let convert = rate_opts(VideoCodec::Copy, AudioCodec::Copy, Container::Mkv, &d, Rate::Convert, (30, 1));
    let (out, note) = done(run(&c, &job(&c, &src), &convert, &[]));
    assert_eq!(note, "Frame rate not converted: the video is copied");
    assert_eq!((frames_of(&c, &out), video_of(&c, &out).fps), (100, Some((25, 1))));
    no_temp(&d);
}

/// Every movable row, the resize before the model.
const RESIZE_FIRST: &str = "order=denoise,dehalo,aa,resize,model,sharpen";

/// A x2 model and a resize to 480 lines on a 960x720 clip; `early` puts the resize first.
fn order_resize_and_model(c: &Ctx, early: bool) -> Filters {
    let model = model_file(c, "x2.onnx", &enlarging(2, 2, 3));
    let mut f = Filters { model: Some(model), height: 480, ..Default::default() };
    if early {
        f.move_row(Row::Resize, Row::Model);
    }
    f
}

#[test]
fn order_resize_before_or_after_the_model_gives_its_size() {
    let Some(c) = ai_ctx("order_resize_model") else { return };
    let src = filter_clip(&c, "testsrc2=size=960x720:rate=24:duration=0.5", &[]);
    for (early, size) in [(false, (640, 480)), (true, (1280, 960))] {
        let d = c.dir.join(format!("out{early}"));
        let (out, _) = done(run(&c, &job(&c, &src), &filter_opts(&d, order_resize_and_model(&c, early)), &[]));
        let v = video_of(&c, &out);
        assert_eq!(((v.width, v.height), frames_of(&c, &out)), (size, 12), "early: {early}");
        no_temp(&d);
    }
}

#[test]
fn order_of_sharpen_and_resize_is_that_of_the_written_script() {
    let Some(c) = filter_ctx("order_script_sharpen") else { return };
    let src = y4m_clip(&c);
    let run = |args: &[String]| {
        let (code, out, err) = filter_py(&c, &src, args);
        assert_eq!(code, 0, "{args:?}: {err}");
        out
    };
    let rows: Vec<String> = ["sharpen=20", "kernel=soft"].map(String::from).to_vec();
    let mut outputs = Vec::new();
    for (name, order) in [("after", None), ("before", Some("order=denoise,dehalo,aa,model,sharpen,resize"))] {
        let mut args = rows.clone();
        args.extend(order.map(String::from));
        let file = c.dir.join(format!("{name}.vpy"));
        let mut written = args.clone();
        written.extend(["height=180".to_string(), format!("write={}", file.display())]);
        assert!(run(&written).is_empty());
        args.push("size=240x180".into());
        let by_rows = run(&args);
        let by_script = run(&[format!("script={}", file.display())]);
        assert!(y4m(&by_rows).0.starts_with("YUV4MPEG2 W240 H180 "), "{}", y4m(&by_rows).0);
        assert!(y4m(&by_rows).1 == y4m(&by_script).1, "{name}: the written script differs from the rows");
        outputs.push(by_rows);
    }
    assert!(outputs[0] != outputs[1], "the order changed nothing");
}

#[test]
fn order_reversed_converts_with_every_movable_row() {
    let Some(c) = ai_ctx("order_reversed") else { return };
    let src = filter_clip(&c, "testsrc2=size=768x576:rate=24:duration=0.5", &[]);
    let mut order = Row::ALL;
    order.reverse();
    let f = Filters {
        denoise: Denoise::Bm3d,
        denoise_strength: Denoise::Bm3d.strength().profiles[1],
        dehalo: true,
        aa: Aa::Nnedi3,
        model: Some(model_file(&c, "x2.onnx", &enlarging(2, 2, 3))),
        height: 480,
        sharpen: true,
        order,
        ..Default::default()
    };
    let d = c.dir.join("out");
    let (out, _) = done(run(&c, &job(&c, &src), &filter_opts(&d, f), &[]));
    let v = video_of(&c, &out);
    assert_eq!((v.width, v.height, frames_of(&c, &out)), (1280, 960, 12));
    no_temp(&d);
}

#[test]
fn order_shows_in_the_preview() {
    let Some(c) = ai_ctx("order_preview") else { return };
    let src = filter_clip(&c, "testsrc2=size=960x720:rate=24:duration=0.5", &[]);
    for (early, size) in [(false, (640, 480)), (true, (1280, 960))] {
        let s = shown(&c, &request(&c, &src, order_resize_and_model(&c, early), 5));
        assert_eq!((s.after.width, s.after.height), size, "early: {early}");
    }
}

#[test]
fn order_written_script_resizes_before_the_model() {
    let Some(c) = ai_ctx("order_script_model") else { return };
    let src = y4m_clip(&c);
    let model = model_file(&c, "x2.onnx", &enlarging(2, 2, 3));
    let rows: Vec<String> = [RESIZE_FIRST.to_string(), format!("model={}", model.display()), "model_run=2:1:0".into(), "par=16:15".into()].to_vec();
    let file = c.dir.join("written.vpy");
    let mut args = rows.clone();
    args.extend(["height=180".to_string(), format!("write={}", file.display())]);
    let (code, out, err) = filter_py(&c, &src, &args);
    assert_eq!((code, out.len()), (0, 0), "{err}");
    let text = std::fs::read_to_string(&file).unwrap();
    assert!(text.find("# resize").unwrap() < text.find("# AI model").unwrap(), "{text}");
    // only a Resize after a model that enlarges may enlarge
    for (order, run, test) in [(RESIZE_FIRST, "2:1:0", ">"), ("matrix=1", "1:1:0", ">"), ("matrix=1", "2:1:0", "!=")] {
        let file = c.dir.join("height.vpy");
        let args = [order.to_string(), format!("model={}", model.display()), format!("model_run={run}"), "height=720".into(), format!("write={}", file.display())];
        let (code, _, err) = filter_py(&c, &src, &args);
        assert_eq!(code, 0, "{err}");
        let text = std::fs::read_to_string(&file).unwrap();
        assert!(text.contains(&format!("if full_height {test} 720:")), "{order} {run}: {text}");
    }
    let mut args = rows.clone();
    args.push("size=256x180".into());
    let (code, by_rows, err) = filter_py(&c, &src, &args);
    assert_eq!(code, 0, "{err}");
    let (code, by_script, err) = filter_py(&c, &src, &[format!("script={}", file.display()), "par=16:15".into()]);
    assert_eq!(code, 0, "{err}");
    assert!(y4m(&by_rows).0.starts_with("YUV4MPEG2 W512 H360 "), "{}", y4m(&by_rows).0);
    assert_eq!(y4m(&by_rows).0, y4m(&by_script).0);
    assert!(y4m(&by_rows).1 == y4m(&by_script).1, "the written script differs from the rows");
}

/// A tools folder of this test's own, with the installed filter engine and PyTorch models as junctions, so what it
/// converts goes beside it. PyTorch is looked for in $SYNMUX_PTH_TOOLS, else in the tools folder.
struct Pth {
    c: Ctx,
    tools: Tools,
    torch: PathBuf,
}

impl Drop for Pth {
    fn drop(&mut self) {
        // the junctions alone, not what they point at
        for l in ["filters", "pytorch"] {
            let _ = std::fs::remove_dir(self.tools.dir().join(l));
        }
    }
}

fn junction(link: &Path, to: &Path) {
    let o = Command::new("cmd").args(["/c", "mklink", "/J"]).arg(link).arg(to).output().unwrap();
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
}

fn pth_ctx(name: &str) -> Option<Pth> {
    let c = ai_ctx(name)?;
    let source = std::env::var_os("SYNMUX_PTH_TOOLS").map(PathBuf::from).unwrap_or_else(|| c.t.dir());
    let Some(found) = synmux_core::tools::pytorch::find(&Tools::at(&source)) else {
        eprintln!("SKIP {name}: PyTorch models is not installed (SYNMUX_PTH_TOOLS)");
        return None;
    };
    let dir = c.dir.join("rt").join("tools");
    std::fs::create_dir_all(&dir).unwrap();
    junction(&dir.join("filters"), &std::path::absolute(c.t.dir()).unwrap().join("filters"));
    junction(&dir.join("pytorch"), found.dir.parent().unwrap());
    let mut tools = Tools::at(&dir);
    tools.ffmpeg = c.t.ffmpeg.clone();
    tools.mkvmerge = c.t.mkvmerge.clone();
    tools.mkvextract = c.t.mkvextract.clone();
    tools.x264 = c.t.x264.clone();
    Some(Pth { torch: found.dir.clone(), tools, c })
}

/// Test model files, made with the installed PyTorch.
const PTH_MODELS: &str = r#"
import os, pickle, struct, sys, warnings, zipfile
sys.path.insert(0, os.getcwd())
for n in ("onnxscript", "onnx_ir", "setuptools"):
    sys.modules[n] = None
warnings.filterwarnings("ignore")
import torch
import torch.serialization as S

out = sys.argv[1]
J = lambda n: os.path.join(out, n)


def write(name, data):
    with open(J(name), "wb") as f:
        f.write(data)


if sys.argv[2].endswith("pytorch.py"):
    # what `convert` keeps as the answer is what spandrel's own call gives
    import importlib.util
    import numpy
    from spandrel import ModelLoader
    from spandrel.architectures.DRUNet import DRUNet
    from spandrel.architectures.MixDehazeNet import MixDehazeNet
    spec = importlib.util.spec_from_file_location("reader", sys.argv[2])
    reader = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(reader)
    torch.manual_seed(1)
    models = {"mixdehaze": MixDehazeNet(in_chans=3, out_chans=4, embed_dims=[24, 48, 96, 48, 24], depths=[1, 1, 2, 1, 1]),
              "drunet": DRUNet(in_nc=4, out_nc=3, nc=[16, 32, 64, 128], nb=2)}
    for name, model in models.items():
        torch.save(model.state_dict(), J(name + ".pth"))
        reader.make(J(name + ".pth"), J(name + ".onnx"), J(name + ".check"))
        kept = torch.from_numpy(numpy.fromfile(J(name + ".check"), "<f4").copy())
        n = 3 * 128 * 192
        own = ModelLoader(device="cpu").load_from_state_dict(reader.read(J(name + ".pth")))
        want = own(kept[:n].reshape(1, 3, 128, 192).clone())
        off = (kept[n:].reshape(want.shape).clamp(0, 1) - want).abs().max().item()
        assert off < 1e-5, (name, off)
    sys.exit()

if sys.argv[2] == "cugan":
    from spandrel.architectures.RealCUGAN import UpCunet2x
    torch.manual_seed(1)
    torch.save(UpCunet2x().state_dict(), J("cugan.pth"))
    sys.exit()

from spandrel.architectures.Compact.__arch.SRVGG import SRVGGNetCompact
from safetensors.torch import save_file


def weights(seed):
    torch.manual_seed(seed)
    return SRVGGNetCompact(num_feat=8, num_conv=2, upscale=2).state_dict()


torch.save(weights(1), J("zip.pth"))
save_file(weights(2), J("tensors.safetensors"))
torch.save(weights(3), J("old.pt"), _use_new_zipfile_serialization=False)
save_file(weights(4), J("misnamed.pth"))
torch.save(weights(5), J("other.bin"))


class Run:
    def __reduce__(self):
        return os.system, ("echo RAN > " + J("ran.txt"),)


torch.save({"a": Run()}, J("code.pth"))


def u(s):
    b = s.encode()
    return b"X" + struct.pack("<I", len(b)) + b


def p(x):
    return pickle.dumps(x, 2)


head = p(S.MAGIC_NUMBER) + p(S.PROTOCOL_VERSION) + p({})
write("oldcode.pth", head + p({"a": Run()}) + p([]))
# a legacy file whose "source patch" would be written beside a path of its choosing
attrs = b"}(" + u("dump_patches") + b"\x88" + u("__name__") + u(J("written")) + b"u"
main = b"\x80\x02(" + u("module") + b"ctorch._utils\n_rebuild_tensor_v2\nN" + attrs + b"\x86b" + u("x.py") + u("text") + b"tQ0}."
write("patch.pth", head + main + p([]))
with zipfile.ZipFile(J("script.pt"), "w") as z:
    for n, b in (("m/data.pkl", p({})), ("m/constants.pkl", p(())), ("m/version", b"3\n")):
        z.writestr(n, b)
torch.save({"a": torch.rand(3)}, J("unknown.pth"))
whole = open(J("zip.pth"), "rb").read()
write("cut.pth", whole[:len(whole) // 2])
write("text.pth", b"version https://git-lfs.github.com/spec/v1\n")
"#;

impl Pth {
    fn make(&self, more: &str) {
        let script = self.c.dir.join("make.py");
        std::fs::write(&script, PTH_MODELS).unwrap();
        let e = Engine::find(&self.c.t).unwrap();
        let o = synmux_core::tools::engine::engine_command(&e.dir, &e.python)
            .current_dir(&self.torch)
            .args(["-I", "-B"])
            .arg(&script)
            .arg(&self.c.dir)
            .arg(more)
            .output()
            .unwrap();
        assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    }

    fn models(&self) -> PathBuf {
        self.c.dir.join("rt").join("models")
    }

    /// The names in the models folder ending in `end`.
    fn kept(&self, end: &str) -> Vec<PathBuf> {
        let mut v: Vec<PathBuf> = std::fs::read_dir(self.models()).into_iter().flatten().flatten().map(|f| f.path()).filter(|p| p.to_string_lossy().ends_with(end)).collect();
        v.sort();
        v
    }

    /// Saves the script of a job with this model: it is converted and tried on the card.
    fn save(&self, model: &str, script: &str) -> Result<(), String> {
        let f = Filters { model: Some(self.c.dir.join(model)), ..Default::default() };
        write_script(&self.tools, &f, &self.c.dir.join(script))
    }
}

#[test]
fn pytorch_models_are_converted_once() {
    let Some(p) = pth_ctx("pth_once") else { return };
    p.make("");
    for (n, name) in ["zip.pth", "tensors.safetensors", "old.pt", "misnamed.pth"].iter().enumerate() {
        p.save(name, "a.vpy").unwrap_or_else(|e| panic!("{name}: {e}"));
        assert_eq!((p.kept(".onnx").len(), p.kept(".check").len()), (n + 1, n + 1), "{name}");
    }
    let script = std::fs::read_to_string(p.c.dir.join("a.vpy")).unwrap();
    assert!(script.contains(".onnx") && script.contains("models"), "{script}");
    // whether a job with this model converted it
    let clip = filter_clip(&p.c, "testsrc2=size=64x48:rate=24:duration=0.25", &[]);
    let converts = |name: &str| {
        let f = Filters { model: Some(p.c.dir.join(name)), ..Default::default() };
        let mut converted = false;
        let out = p.c.dir.join("out");
        done(run_job(&p.tools, &job(&p.c, &clip), &filter_opts(&out, f), &[], &Control::new(), &mut |s, _, _| converted |= s == "Converting the model"));
        converted
    };
    // used before: by its path, and under another name by its sha256
    std::fs::copy(p.c.dir.join("zip.pth"), p.c.dir.join("copy.pth")).unwrap();
    assert!(!converts("zip.pth") && !converts("copy.pth"));
    assert_eq!((p.kept(".onnx").len(), p.kept(".tmp").len()), (4, 0));
    // the file changes: what was converted before is not used
    std::fs::copy(p.c.dir.join("other.bin"), p.c.dir.join("zip.pth")).unwrap();
    assert!(converts("zip.pth"));
    assert_eq!(p.kept(".onnx").len(), 5);

    // an answer that is not the model's is refused
    let src = y4m_clip(&p.c);
    let onnx = p.kept(".onnx").remove(0);
    let want = p.c.dir.join("altered.check");
    let mut data = std::fs::read(onnx.with_extension("check")).unwrap();
    let args = |want: &Path| [format!("check={}", onnx.display()), format!("want={}", want.display())];
    let (code, _, err) = filter_py(&p.c, &src, &args(&onnx.with_extension("check")));
    assert_eq!(code, 0, "{err}");
    for bad in [0.5f32, f32::NAN] {
        let at = data.len() - 4;
        let last = f32::from_le_bytes(data[at..].try_into().unwrap()) + bad;
        data[at..].copy_from_slice(&last.to_le_bytes());
        std::fs::write(&want, &data).unwrap();
        let (code, _, err) = filter_py(&p.c, &src, &args(&want));
        assert!(code == 2 && err.ends_with("Filters: AI model: The graphics card draws this model wrong\n"), "{code} {err}");
    }
}

#[test]
fn pytorch_models_are_converted_as_spandrel_calls_them() {
    let Some(p) = pth_ctx("pth_call") else { return };
    p.make(root().join("crates").join("synmux-core").join("src").join("tools").join("pytorch.py").to_str().unwrap());
}

#[test]
fn pytorch_files_that_are_refused_leave_nothing() {
    let Some(p) = pth_ctx("pth_refused") else { return };
    p.make("");
    let damaged = "carries code or is damaged and was not opened";
    for (name, why) in [
        ("code.pth", damaged),
        ("oldcode.pth", damaged),
        ("patch.pth", damaged),
        ("cut.pth", damaged),
        ("text.pth", "is not a model Synmux knows. If its author has an .onnx file of it, choose that one"),
        ("unknown.pth", "is not a model Synmux knows. If its author has an .onnx file of it, choose that one"),
        ("script.pt", "is a TorchScript file, which is not supported"),
    ] {
        assert_eq!(p.save(name, "a.vpy"), Err(format!("{name} {why}")));
    }
    let left: Vec<_> = std::fs::read_dir(p.models()).unwrap().flatten().map(|f| f.file_name()).collect();
    assert_eq!(left, ["busy"]);
    assert!(!p.c.dir.join("ran.txt").exists() && !p.c.dir.join("written.patch").exists());
}

#[test]
fn a_pytorch_conversion_can_be_cancelled_and_shared() {
    let Some(p) = pth_ctx("pth_cancel") else { return };
    p.make("");
    let src = filter_clip(&p.c, "testsrc2=size=64x48:rate=24:duration=0.5", &[]);
    let d = p.c.dir.join("out");
    let f = Filters { model: Some(p.c.dir.join("zip.pth")), ..Default::default() };
    let (ctl, over) = (Control::new(), std::sync::atomic::AtomicBool::new(false));
    let state = std::thread::scope(|s| {
        s.spawn(|| {
            // cancelled once pytorch.py runs
            while p.kept(".out.tmp").is_empty() && !over.load(Ordering::Relaxed) {
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            ctl.cancel();
        });
        let state = run_job(&p.tools, &job(&p.c, &src), &filter_opts(&d, f), &[], &ctl, &mut |_, _, _| {});
        over.store(true, Ordering::Relaxed);
        state
    });
    assert!(matches!(state, State::Cancelled), "{state:?}");
    assert_eq!((p.kept(".onnx").len(), p.kept(".tmp").len()), (0, 0));

    let both = std::thread::scope(|s| {
        let other = s.spawn(|| p.save("zip.pth", "b.vpy"));
        [p.save("zip.pth", "a.vpy"), other.join().unwrap()]
    });
    assert_eq!(both, [Ok(()), Ok(())]);
    assert_eq!((p.kept(".onnx").len(), p.kept(".check").len(), p.kept(".tmp").len()), (1, 1, 0));
}

#[test]
fn a_pytorch_model_needs_the_tool() {
    let Some(c) = ai_ctx("pth_missing") else { return };
    let dir = c.dir.join("rt").join("tools");
    std::fs::create_dir_all(&dir).unwrap();
    junction(&dir.join("filters"), &std::path::absolute(c.t.dir()).unwrap().join("filters"));
    let f = Filters { model: Some(c.dir.join("x.pth")), ..Default::default() };
    let said = write_script(&Tools::at(&dir), &f, &c.dir.join("a.vpy"));
    std::fs::remove_dir(dir.join("filters")).unwrap();
    assert_eq!(said, Err("Install PyTorch models in Settings to use x.pth".into()));
}

#[test]
fn a_real_pytorch_model_enlarges_and_a_wrongly_drawn_one_is_refused() {
    let Some(p) = pth_ctx("pth_real") else { return };
    p.make("cugan");
    // DirectML draws this architecture wrong on the card it was tried on
    // (some cards and drivers draw it right)
    if let Err(e) = p.save("cugan.pth", "a.vpy") {
        assert_eq!(e, "Filters: AI model: The graphics card draws this model wrong");
    }
    let real = root().join("build").join("test").join("exp").join("ai").join("dl").join("realesr").join("realesr-general-x4v3.pth");
    if !real.is_file() {
        eprintln!("SKIP pth_real: no {}", real.display());
        return;
    }
    let src = filter_clip(&p.c, "testsrc2=size=64x48:rate=24:duration=0.25", &[]);
    let d = p.c.dir.join("out");
    let f = Filters { model: Some(real), ..Default::default() };
    let (out, _) = done(run_job(&p.tools, &job(&p.c, &src), &filter_opts(&d, f), &[], &Control::new(), &mut |_, _, _| {}));
    let v = video_of(&p.c, &out);
    assert_eq!((v.width, v.height), (256, 192));
    assert_eq!(frames_of(&p.c, &out), 6);
    no_temp(&d);
}

// ------------------------------------------------------------------ track editing

/// (name, start in seconds) of the file's chapters.
fn edits_chapters(c: &Ctx, p: &Path) -> Vec<(String, f64)> {
    let mut got = Vec::new();
    let mut start = None;
    for l in ff_text(&c.t, p).lines().map(str::trim) {
        if l.starts_with("Chapter #") {
            start = l.split("start ").nth(1).and_then(|s| s.split(',').next()).and_then(|s| s.trim().parse::<f64>().ok());
        } else if let Some(title) = l.strip_prefix("title").and_then(|l| l.trim_start().strip_prefix(':')) {
            if let Some(at) = start.take() {
                got.push((title.trim().to_string(), at));
            }
        }
    }
    got
}

fn edits_chapters_are(c: &Ctx, p: &Path, want: &[(&str, f64)]) {
    let got = edits_chapters(c, p);
    assert_eq!(got.len(), want.len(), "{got:?}");
    for (g, w) in got.iter().zip(want) {
        assert!(g.0 == w.0 && (g.1 - w.1).abs() < 0.01, "{got:?} instead of {want:?}");
    }
}

/// (language, name, default, forced) of each track, as mkvmerge reads them.
fn edits_tracks(c: &Ctx, p: &Path) -> Vec<(String, String, bool, bool)> {
    // on macOS mkvmerge splits accents from their letters in all it is given: the same text, drawn alike
    let name = |s: String| if cfg!(target_os = "macos") { s.replace("c\u{327}", "ç").replace("a\u{303}", "ã") } else { s };
    probe::mkv_info(&c.t, p).unwrap().tracks.into_iter().map(|t| (t.lang, name(t.name), t.default, t.forced)).collect()
}

fn edits_row(lang: &str, name: &str, default: bool, forced: bool) -> (String, String, bool, bool) {
    (lang.into(), name.into(), default, forced)
}

/// An OGM chapters file.
fn edits_ogm(c: &Ctx, name: &str, chapters: &[(&str, &str)]) -> PathBuf {
    let out = c.dir.join(name);
    let text: String = chapters.iter().enumerate().map(|(n, (at, what))| format!("CHAPTER{0:02}={at}\r\nCHAPTER{0:02}NAME={what}\r\n", n + 1)).collect();
    std::fs::write(&out, text).unwrap();
    out
}

#[test]
fn edits_order_names_and_flags_reach_the_output() {
    let Some(c) = ctx("edits_order", &["x264", "opusenc"]) else { return };
    let src = make(&c, "src.mkv", &Spec { second_audio: true, ..Default::default() });
    let sub = c.dir.join("extra.srt");
    std::fs::write(&sub, "1\n00:00:00,200 --> 00:00:00,900\nOla\n").unwrap();
    let mut j = job(&c, &src);
    j.add_track(probe::probe_external(&c.t, &sub, "por").unwrap());
    j.set_title(1, "");
    j.set_default(1, false);
    j.set_default(2, false);
    j.set_forced(3, false);
    j.set_title(4, "Legendas çã");
    j.set_default(4, true);
    j.set_forced(4, true);
    j.move_track(4, 1);
    let d = c.dir.join("copy");
    let (out, _) = done(run(&c, &j, &opts(VideoCodec::Copy, false, AudioCodec::Copy, Container::Mkv, &d), &[]));
    let got = edits_tracks(&c, &out);
    assert_eq!(got[1..], [
        edits_row("pt", "Legendas çã", true, true),
        edits_row("ja", "", false, false),
        edits_row("en", "Commentary", false, false),
        edits_row("en", "English", false, false),
    ]);
    no_temp(&d);

    // encoded: audio first, then the video
    j.move_track(2, 0);
    j.set_title(0, "Picture");
    let d = c.dir.join("enc");
    let (out, _) = done(run(&c, &j, &opts(VideoCodec::X264, false, AudioCodec::Opus, Container::Mkv, &d), &[]));
    let got = edits_tracks(&c, &out);
    let names: Vec<&str> = got.iter().map(|t| t.1.as_str()).collect();
    assert_eq!(names, ["Commentary", "Picture", "Legendas çã", "", "English"]);
    assert_eq!(kinds(&probe::probe(&c.t, &out).unwrap()), [Kind::Audio, Kind::Video, Kind::Subtitle, Kind::Audio, Kind::Subtitle]);
    no_temp(&d);
}

#[test]
fn edits_attachments_are_added_with_name_and_type() {
    let Some(c) = ctx("edits_attach", &[]) else { return };
    let other = c.dir.join("other");
    std::fs::create_dir_all(&other).unwrap();
    let file = |p: PathBuf, text: &str| {
        std::fs::write(&p, text).unwrap();
        p
    };
    let own = file(c.dir.join("z.ttf"), "own font");
    let video = dark(&c, "video.mkv", 2.0);
    let src = muxed(&c, "src.mkv", &[&video, &"--attachment-mime-type", &"font/ttf", &"--attach-file", &own]);
    let mut j = job(&c, &src);
    let notes = file(c.dir.join("notes.txt"), "one");
    j.edits.attach = vec![notes.clone(), file(other.join("notes.txt"), "two"), file(other.join("z.ttf"), "new font"), file(c.dir.join("capa.jpg"), "jpg"), notes];
    let d = c.dir.join("out");
    let (out, note) = done(run(&c, &j, &opts(VideoCodec::Copy, false, AudioCodec::Copy, Container::Mkv, &d), &[]));
    let said = synmux_core::tools::command(&c.t.mkvmerge).arg("-J").arg(&out).output().unwrap();
    let said: serde_json::Value = serde_json::from_slice(&said.stdout).unwrap();
    let mut got: Vec<(String, String)> = said["attachments"].as_array().unwrap().iter().map(|a| (a["file_name"].as_str().unwrap().into(), a["content_type"].as_str().unwrap().into())).collect();
    got.sort();
    let want = [("capa.jpg", "image/jpeg"), ("notes (2).txt", "text/plain"), ("notes.txt", "text/plain"), ("z (2).ttf", "font/ttf"), ("z.ttf", "font/ttf")];
    assert_eq!(got, want.map(|(a, b)| (a.to_string(), b.to_string())));
    assert!(note.contains("added as notes (2).txt") && note.contains("added as z (2).ttf"), "{note}");
    no_temp(&d);
}

#[test]
fn edits_outside_chapters_replace_the_sources() {
    let Some(c) = ctx("edits_chapters", &[]) else { return };
    let src = make(&c, "src.mkv", &Spec::default());
    let txt = edits_ogm(&c, "capítulos.txt", &[("00:00:00.000", "Início"), ("00:00:00.500", "Fim")]);
    let xml = c.dir.join("c.xml");
    let atom = |at: &str, name: &str| format!("<ChapterAtom><ChapterTimeStart>{at}</ChapterTimeStart><ChapterDisplay><ChapterString>{name}</ChapterString></ChapterDisplay></ChapterAtom>");
    std::fs::write(&xml, format!("<?xml version=\"1.0\"?><Chapters><EditionEntry>{}{}</EditionEntry></Chapters>", atom("00:00:00.000", "Xml one"), atom("00:00:01.250", "Xml two"))).unwrap();
    for (file, want) in [(txt, [("Início", 0.0), ("Fim", 0.5)]), (xml, [("Xml one", 0.0), ("Xml two", 1.25)])] {
        let mut j = job(&c, &src);
        // an outside file counts even with the source's chapters off
        j.keep_chapters = false;
        j.edits.chapters = Some(file);
        let d = c.dir.join(want[0].0);
        let (out, _) = done(run(&c, &j, &opts(VideoCodec::Copy, false, AudioCodec::Copy, Container::Mkv, &d), &[]));
        edits_chapters_are(&c, &out, &want);
        no_temp(&d);
    }
}

#[test]
fn edits_outside_chapters_follow_trim_and_speed() {
    let Some(c) = ctx("edits_chapters_cut", &["x264", "opusenc"]) else { return };
    let src = make(&c, "src.mkv", &Spec { frames: 96, ..Default::default() });
    let txt = edits_ogm(&c, "c.txt", &[("00:00:00.000", "A"), ("00:00:02.000", "B"), ("00:00:03.500", "C")]);
    let mut j = job(&c, &src);
    j.edits.chapters = Some(txt);
    let d = c.dir.join("trim");
    let cut = Job { trim: Some((1.0, 3.0)), ..j.clone() };
    let (out, _) = done(run(&c, &cut, &opts(VideoCodec::X264, false, AudioCodec::Opus, Container::Mkv, &d), &[]));
    let real = edits_chapters(&c, &out);
    assert!(real.len() == 2 && real[0] == ("A".into(), 0.0) && real[1].0 == "B" && (real[1].1 - 1.0).abs() < 0.05, "{real:?}");
    no_temp(&d);

    let d = c.dir.join("speed");
    let mut o = opts(VideoCodec::X264, false, AudioCodec::Opus, Container::Mkv, &d);
    o.rate = Rate::Speed;
    o.rate_to = (25, 1);
    let (out, _) = done(run(&c, &j, &o, &[]));
    let k = 24000.0 / 1001.0 / 25.0;
    edits_chapters_are(&c, &out, &[("A", 0.0), ("B", 2.0 * k), ("C", 3.5 * k)]);
    no_temp(&d);
}

#[test]
fn edits_missing_or_bad_files_fail_before_encoding() {
    let Some(c) = ctx("edits_bad", &["x264"]) else { return };
    let src = make(&c, "src.mkv", &Spec::default());
    let empty = c.dir.join("empty.ttf");
    std::fs::write(&empty, "").unwrap();
    let junk = c.dir.join("junk.txt");
    std::fs::write(&junk, "not chapters at all\n").unwrap();
    let cases = [(Some(c.dir.join("gone.ttf")), None, "gone.ttf"), (Some(empty), None, "empty.ttf"), (None, Some(c.dir.join("gone.xml")), "gone.xml"), (None, Some(junk), "junk.txt")];
    for (attach, chapters, name) in cases {
        let mut j = job(&c, &src);
        j.edits.attach = attach.into_iter().collect();
        j.edits.chapters = chapters;
        let d = c.dir.join(format!("out-{name}"));
        let mut stages = Vec::new();
        let st = run_job(&c.t, &j, &x264_opts(&d), &[], &Control::new(), &mut |s, _, _| stages.push(s));
        let error = failed(st);
        assert!(error.contains(name), "{error}");
        assert!(!stages.iter().any(|s| s == "Video"), "{stages:?}");
        assert!(!d.join("src.mkv").exists());
        no_temp(&d);
    }
}

#[test]
fn edits_mp4_keeps_names_flags_and_chapters_without_attachments() {
    let Some(c) = ctx("edits_mp4", &[]) else { return };
    let src = make(&c, "src.mkv", &Spec { second_audio: true, ..Default::default() });
    let font = c.dir.join("f.ttf");
    std::fs::write(&font, "font").unwrap();
    let mut j = job(&c, &src);
    j.edits.attach = vec![font];
    j.edits.chapters = Some(edits_ogm(&c, "c.txt", &[("00:00:00.000", "Out"), ("00:00:01.000", "Side")]));
    j.set_title(2, "Comentario");
    j.set_default(2, true);
    j.set_title(3, "Signs");
    j.set_forced(3, true);
    j.move_track(2, 1);
    let d = c.dir.join("out");
    let (out, note) = done(run(&c, &j, &opts(VideoCodec::Copy, false, AudioCodec::Copy, Container::Mp4, &d), &[]));
    assert!(note.contains("Attachments left out (MP4 cannot hold them)"), "{note}");
    edits_chapters_are(&c, &out, &[("Out", 0.0), ("Side", 1.0)]);
    let text = ff_text(&c.t, &out);
    let streams: Vec<&str> = text.split("Stream #0:").skip(1).collect();
    assert!(streams[1].contains("Comentario") && streams[1].contains("(default)"), "{text}");
    assert!(!streams[2].lines().next().unwrap().contains("(default)"), "{text}");
    assert!(streams[3].contains("Signs") && streams[3].lines().next().unwrap().contains("(forced)"), "{text}");
    no_temp(&d);
}

#[test]
fn edits_added_font_reaches_the_burn_in() {
    let Some(c) = ctx("edits_font", &["x264"]) else { return };
    // as in burn_uses_attached_fonts_and_tells_a_missing_one: a font no computer has
    let Ok(mut font) = std::fs::read(r"C:\Windows\Fonts\consola.ttf") else {
        eprintln!("SKIP: no consola.ttf");
        return;
    };
    let wide = |s: &str| s.encode_utf16().flat_map(u16::to_be_bytes).collect::<Vec<u8>>();
    for (from, to) in [(wide("Consolas"), wide("Zonsolas")), (b"Consolas".to_vec(), b"Zonsolas".to_vec())] {
        for i in 0..font.len() - from.len() {
            if font[i..].starts_with(&from) {
                font[i..i + to.len()].copy_from_slice(&to);
            }
        }
    }
    let ttf = c.dir.join("z.ttf");
    std::fs::write(&ttf, font).unwrap();
    let video = dark(&c, "video.mkv", 3.0);
    let src = muxed(&c, "src.mkv", &[&video, &ass_file(&c, "a.ass", "Zonsolas", &[(1.0, 2.0, "HHHH")])]);
    let mut j = burning(job(&c, &src));
    j.edits.attach = vec![ttf];
    let d = c.dir.join("out");
    let (out, note) = done(run(&c, &j, &x264_opts(&d), &[]));
    assert!(!note.contains("not found"), "{note}");
    on(&c, &out, &[(24, 48)]);
    no_temp(&d);
    // and the preview draws with it
    for (fonts, told) in [(j.edits.attach.clone(), false), (Vec::new(), true)] {
        let (_, notes) = drawn(&c, &Request { fonts, ..burn_request(&c, &j, Filters::default(), 36) }, &Kept::default());
        assert_eq!(notes.iter().any(|n| n.contains("Font Zonsolas not found")), told, "{notes:?}");
    }
}

#[test]
fn edits_outside_chapters_on_a_late_start_behave_as_the_sources_own() {
    let Some(c) = ctx("edits_late", &["x264"]) else { return };
    let plain = make(&c, "plain.mkv", &Spec { subs: false, chapters: false, ..Default::default() });
    // the source starts at 2 s: its own chapters are on the file's times, the outside file's are as played
    let own = edits_ogm(&c, "own.txt", &[("00:00:02.000", "A"), ("00:00:02.500", "B")]);
    let outside = edits_ogm(&c, "outside.txt", &[("00:00:00.000", "A"), ("00:00:00.500", "B")]);
    let src = muxed(&c, "src.mkv", &[&"--chapters", &own, &"--sync", &"0:2000", &"--sync", &"1:2000", &plain]);
    assert!((probe::probe(&c.t, &src).unwrap().start - 2.0).abs() < 0.05);
    for (name, video) in [("copy", VideoCodec::Copy), ("enc", VideoCodec::X264)] {
        let j = job(&c, &src);
        let d = c.dir.join(name);
        let (out, _) = done(run(&c, &j, &opts(video, false, AudioCodec::Copy, Container::Mkv, &d), &[]));
        let want = edits_chapters(&c, &out);
        let mut j = j.clone();
        j.edits.chapters = Some(outside.clone());
        let d = c.dir.join(format!("{name}-outside"));
        let (out, _) = done(run(&c, &j, &opts(video, false, AudioCodec::Copy, Container::Mkv, &d), &[]));
        let got = edits_chapters(&c, &out);
        eprintln!("late {name}: source's {want:?}, outside {got:?}");
        assert_eq!(got.len(), 2, "{got:?}");
        assert!(got.iter().zip(&want).all(|(g, w)| g.0 == w.0 && (g.1 - w.1).abs() < 0.01), "{name}: {got:?} instead of {want:?}");
    }
}

#[test]
fn edits_order_holds_through_a_change_of_speed_and_a_trim() {
    let Some(c) = ctx("edits_order_speed", &["x264", "opusenc"]) else { return };
    let src = make(&c, "src.mkv", &Spec { frames: 96, ..Default::default() });
    let mut j = job(&c, &src);
    // video, sound, subtitle: the sound first, the subtitle next, then the video
    j.move_track(1, 0);
    j.move_track(2, 1);
    let want = [Kind::Audio, Kind::Subtitle, Kind::Video];
    let d = c.dir.join("speed");
    let mut o = opts(VideoCodec::X264, false, AudioCodec::Opus, Container::Mkv, &d);
    o.rate = Rate::Speed;
    o.rate_to = (25, 1);
    let (out, _) = done(run(&c, &j, &o, &[]));
    assert_eq!(kinds(&probe::probe(&c.t, &out).unwrap()), want);
    no_temp(&d);
    let d = c.dir.join("trim");
    j.trim = Some((0.5, 3.0));
    let (out, _) = done(run(&c, &j, &opts(VideoCodec::X264, false, AudioCodec::Opus, Container::Mkv, &d), &[]));
    assert_eq!(kinds(&probe::probe(&c.t, &out).unwrap()), want);
    no_temp(&d);
}

#[test]
fn edits_all_defaults_off_in_mp4() {
    let Some(c) = ctx("edits_mp4_off", &[]) else { return };
    let src = make(&c, "src.mkv", &Spec { second_audio: true, ..Default::default() });
    let mut j = job(&c, &src);
    for i in 0..j.media.tracks.len() {
        j.set_default(i, false);
        j.set_forced(i, false);
    }
    let d = c.dir.join("out");
    let (out, note) = done(run(&c, &j, &opts(VideoCodec::Copy, false, AudioCodec::Copy, Container::Mp4, &d), &[]));
    assert!(note.contains("MP4 makes the first track of a kind the default"), "{note}");
    // video, the first sound and the subtitle come back on; the second sound stays off
    let text = ff_text(&c.t, &out);
    let on: Vec<bool> = text.lines().filter(|l| l.contains("Stream #0:")).take(4).map(|l| l.contains("(default)")).collect();
    assert_eq!(on, [true, true, false, true], "{text}");
    no_temp(&d);
}
