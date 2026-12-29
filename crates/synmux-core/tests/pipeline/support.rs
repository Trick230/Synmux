use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Mutex, MutexGuard};

use synmux_core::tools::engine::Engine;
use synmux_core::media::model::*;
use synmux_core::filters::preview::{Before, Picture, Request};
use synmux_core::media::probe;
use synmux_core::convert::run::{preview, read_script, run_job, write_script, Control, Kept};
use synmux_core::tools::Tools;

pub static LOCK: Mutex<()> = Mutex::new(());
pub static N: AtomicU32 = AtomicU32::new(0);

pub struct Ctx {
    pub t: Tools,
    pub dir: PathBuf,
    pub _g: MutexGuard<'static, ()>,
}

pub fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).ancestors().nth(2).unwrap().to_path_buf()
}

/// Takes the lock, makes a fresh folder under build/test, and returns None (after saying so) when a tool is missing.
pub fn ctx(name: &str, need: &[&str]) -> Option<Ctx> {
    // no test reaches this PC's graphics card: set once, before any thread of this process starts a child
    #[cfg(target_os = "linux")]
    {
        static NO_VULKAN: std::sync::Once = std::sync::Once::new();
        NO_VULKAN.call_once(|| {
            for (name, value) in NO_CARD {
                std::env::set_var(name, value);
            }
            std::env::remove_var("NCNN_VULKAN_DRIVER");
        });
    }
    let g = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let t = Tools::find();
    // `missing` leaves NVEncC out, and the others on Linux
    let linux = [&t.svtav1, &t.qaac].into_iter().filter(|_| !cfg!(windows));
    let quiet = [&t.nvencc].into_iter().chain(linux).filter(|p| !p.exists());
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

pub fn gpu(t: &Tools) -> bool {
    Command::new(&t.nvencc).arg("--check-device").output().map(|o| o.status.success() && String::from_utf8_lossy(&o.stdout).contains("DeviceId")).unwrap_or(false)
}

pub fn ff(t: &Tools, args: &[&dyn AsRef<OsStr>]) -> String {
    let o = Command::new(&t.ffmpeg).args(["-y", "-hide_banner", "-loglevel", "error", "-nostdin"]).args(args.iter().map(|a| a.as_ref())).output().unwrap();
    assert!(o.status.success(), "ffmpeg failed: {}", String::from_utf8_lossy(&o.stderr));
    String::from_utf8_lossy(&o.stderr).into_owned()
}

/// What `ffmpeg -i` says about a file (stderr).
pub fn ff_text(t: &Tools, p: &Path) -> String {
    let o = Command::new(&t.ffmpeg).args(["-hide_banner", "-i"]).arg(p).output().unwrap();
    String::from_utf8_lossy(&o.stderr).into_owned()
}

#[derive(Clone)]
pub struct Spec {
    pub container: &'static str, // mkv mp4 ts
    pub vcodec: &'static str,    // x264 x265 hdr265
    pub ten_bit: bool,
    pub channels: u32,
    pub acodec: &'static str,
    pub v_offset: f64,
    pub a_offset: f64,
    pub subs: bool,
    pub second_audio: bool,
    pub interlaced: bool,
    pub frames: u32,
    pub size: (u32, u32),
    pub chapters: bool,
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

pub const BEEP_AT: f64 = 0.2;

/// A clip: testsrc2 at 24000/1001, a 1 kHz beep that starts abruptly at 0.2 s, subtitles, chapters.
pub fn make(c: &Ctx, name: &str, s: &Spec) -> PathBuf {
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

pub fn job(c: &Ctx, p: &Path) -> Job {
    Job { media: probe::probe(&c.t, p).unwrap_or_else(|e| panic!("probe {}: {e}", p.display())), keep_chapters: true, keep_attachments: true, trim: None, edits: Default::default() }
}

pub fn opts(v: VideoCodec, ten_bit: bool, a: AudioCodec, cont: Container, out: &Path) -> Options {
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

pub fn run(c: &Ctx, j: &Job, o: &Options, taken: &[PathBuf]) -> State {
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

pub fn done(s: State) -> (PathBuf, String) {
    match s {
        State::Done { output, note, .. } => (output, note),
        State::Failed { error } => panic!("job failed: {error}"),
        other => panic!("job did not finish: {other:?}"),
    }
}

pub fn failed(s: State) -> String {
    match s {
        State::Failed { error } => error,
        other => panic!("expected a failure, got {other:?}"),
    }
}

pub fn no_temp(dir: &Path) {
    let left: Vec<_> = std::fs::read_dir(dir).unwrap().filter_map(|e| e.ok()).filter(|e| e.file_name().to_string_lossy().starts_with(".synmux-")).collect();
    assert!(left.is_empty(), "temp folder left behind: {left:?}");
}

pub fn frames_of(c: &Ctx, p: &Path) -> u64 {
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
pub fn onset(c: &Ctx, p: &Path) -> f64 {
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

pub fn kinds(m: &Media) -> Vec<Kind> {
    m.tracks.iter().map(|t| t.kind).collect()
}

/// Builds a stand-in for a tool in `dir`, where ffmpeg.txt says which ffmpeg is the real one.
pub fn built(c: &Ctx, dir: &Path, name: &str, code: &str) -> PathBuf {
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

pub fn audio_bytes(c: &Ctx, p: &Path, args: &[&str]) -> Vec<u8> {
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
pub fn peak(c: &Ctx, p: &Path) -> f64 {
    let pcm = audio_bytes(c, p, &["-f", "f32le"]);
    let top = pcm.chunks_exact(4).map(|b| f32::from_le_bytes([b[0], b[1], b[2], b[3]]).abs()).fold(0.0f32, f32::max);
    20.0 * f64::from(top).log10()
}

pub fn tool(exe: &Path, dir: &Path, args: &[&str]) {
    let o = synmux_core::tools::command(exe).args(args).current_dir(dir).output().unwrap();
    assert!(o.status.success(), "{} failed: {}{}", exe.display(), String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr));
}

/// A context for a test that runs the filter engine; None (after saying so) without one.
pub fn filter_ctx(name: &str) -> Option<Ctx> {
    let c = ctx(name, &["x264"])?;
    if Engine::find(&c.t).is_none() || !c.t.avisynth.is_file() {
        eprintln!("SKIP {name}: the filter engine or AviSynth+ is not installed");
        return None;
    }
    Some(c)
}

/// A video-only clip from a lavfi graph.
pub fn filter_clip(c: &Ctx, graph: &str, extra: &[&str]) -> PathBuf {
    let out = c.dir.join("src.mkv");
    let mut a = vec!["-f", "lavfi", "-i", graph, "-c:v", "libx264", "-preset", "ultrafast", "-crf", "12", "-pix_fmt", "yuv420p"];
    a.extend_from_slice(extra);
    let mut r: Vec<&dyn AsRef<OsStr>> = a.iter().map(|s| s as &dyn AsRef<OsStr>).collect();
    r.push(&out);
    ff(&c.t, &r);
    out
}

pub fn filter_opts(out: &Path, filters: Filters) -> Options {
    let mut o = opts(VideoCodec::X264, false, AudioCodec::Copy, Container::Mkv, out);
    o.filters = filters;
    o
}

pub fn video_of(c: &Ctx, p: &Path) -> VideoInfo {
    probe::probe(&c.t, p).unwrap().tracks[0].video.clone().unwrap()
}

/// The processes whose command line names `what`.
#[cfg(not(windows))]
pub fn processes_naming(what: &str) -> String {
    ids_naming(what).into_iter().map(|(_, name)| name).collect::<Vec<_>>().join("\n")
}

/// The pythons, ffmpegs and x264s with `what` in their command line, named as on Windows.
#[cfg(not(windows))]
pub fn ids_naming(what: &str) -> Vec<(u32, String)> {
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
pub fn processes_naming(what: &str) -> String {
    let script = format!(
        "Get-CimInstance Win32_Process | Where-Object {{ $_.Name -match '^(python|ffmpeg|x264)\\.exe$' -and $_.CommandLine -like '*{what}*' }} | ForEach-Object Name"
    );
    let o = Command::new("powershell").args(["-NoProfile", "-Command", &script]).output().unwrap();
    assert!(o.status.success());
    String::from_utf8_lossy(&o.stdout).trim().to_string()
}

/// filter.py as Synmux writes it, guard.py in front, in the test's folder.
pub fn filter_file(c: &Ctx) -> PathBuf {
    let file = c.dir.join("filter.py");
    std::fs::write(&file, concat!(include_str!("../../src/filters/guard.py"), "\n", include_str!("../../src/filters/filter.py"))).unwrap();
    file
}

/// No engine that a test starts finds a graphics card on Linux: the Vulkan loader gets a driver file that is not there.
pub const NO_CARD: &[(&str, &str)] = if cfg!(target_os = "linux") {
    &[("VK_DRIVER_FILES", "/nonexistent/none.json"), ("VK_ICD_FILENAMES", "/nonexistent/none.json")]
} else {
    &[]
};

/// filter.py run by the engine's Python on a y4m file: exit code, standard output and standard error.
pub fn filter_py(c: &Ctx, src: &Path, args: &[String]) -> (i32, Vec<u8>, String) {
    let e = Engine::find(&c.t).unwrap();
    let o = synmux_core::tools::engine::engine_command(&e.dir, &e.python)
        .envs(NO_CARD.iter().copied())
        .arg(filter_file(c))
        .args(args)
        .stdin(std::fs::File::open(src).unwrap())
        .output()
        .unwrap();
    (o.status.code().unwrap(), o.stdout, String::from_utf8_lossy(&o.stderr).replace('\r', ""))
}

/// The header line and the pictures of a y4m stream of 8-bit 4:2:0.
pub fn y4m(data: &[u8]) -> (String, Vec<&[u8]>) {
    let end = data.iter().position(|b| *b == b'\n').expect("no header");
    let head = String::from_utf8_lossy(&data[..end]).into_owned();
    let of = |t: &str| head.split(' ').find_map(|p| p.strip_prefix(t)).unwrap().parse::<usize>().unwrap();
    let size = of("W") * of("H") * 3 / 2 + "FRAME\n".len();
    let rest = &data[end + 1..];
    assert_eq!(rest.len() % size, 0, "a picture is cut short");
    (head, rest.chunks(size).collect())
}

/// 30 noisy pictures of 320x240 at 29.97 fps.
pub fn y4m_clip(c: &Ctx) -> PathBuf {
    let out = c.dir.join("src.y4m");
    ff(&c.t, &[&"-f", &"lavfi", &"-i", &"testsrc2=size=320x240:rate=30000/1001:duration=1,noise=alls=12:allf=t", &"-pix_fmt", &"yuv420p", &"-f", &"yuv4mpegpipe", &out]);
    out
}

/// Filters with a script written for this test, its text read as Start does.
pub fn own_script(c: &Ctx, name: &str, text: &str) -> Filters {
    let p = c.dir.join(name);
    std::fs::write(&p, text).unwrap();
    Filters { script_text: Some(read_script(&p).unwrap()), script: Some(p), ..Default::default() }
}

pub fn request(c: &Ctx, src: &Path, filters: Filters, frame: u64) -> Request {
    let m = job(c, src).media;
    let t = &m.tracks[0];
    let duration = if t.duration > 0.0 { t.duration } else { m.duration };
    let video = t.video.clone().unwrap();
    Request { path: src.to_path_buf(), index: t.index, video, duration, filters, ten_bit: false, frame, crop: None, before: true, burn: None, fonts: Vec::new() }
}

pub struct Both {
    pub before: Option<Picture>,
    pub after: Picture,
    pub kept: [u32; 4],
}

pub fn with(c: &Ctx, r: &Request, kept: &Kept, ctl: &Control) -> Result<Both, synmux_core::filters::preview::Error> {
    let early = Mutex::new(None);
    let shown = preview(&c.t, r, kept, &|b: Before| *early.lock().unwrap() = Some(b.picture), ctl)?;
    Ok(Both { before: early.into_inner().unwrap(), after: shown.after, kept: shown.kept })
}

/// Runs a preview and checks that its temporary folders went with it.
pub fn previewed(c: &Ctx, r: &Request, ctl: &Control) -> Result<Both, synmux_core::filters::preview::Error> {
    let shown = with(c, r, &Kept::default(), ctl);
    let left = temp_folders();
    assert!(left.is_empty(), "temp folder left behind: {left:?}");
    shown
}

pub fn temp_folders() -> Vec<String> {
    let ours = format!(".synmux-{}-", std::process::id());
    std::fs::read_dir(std::env::temp_dir())
        .unwrap()
        .filter_map(|e| Some(e.ok()?.file_name().to_string_lossy().into_owned()))
        .filter(|n| n.starts_with(&ours))
        .collect()
}

pub fn shown(c: &Ctx, r: &Request) -> Both {
    previewed(c, r, &Control::new()).unwrap_or_else(|e| panic!("preview: {e:?}"))
}

pub const PREVIEW_CLIP: &str = "testsrc2=size=320x180:rate=24000/1001:duration=2";

/// The same filters through a process of their own, as a script of the user's is.
pub fn one_shot(c: &Ctx, f: &Filters) -> Filters {
    let p = c.dir.join("rows.vpy");
    write_script(&c.t, f, &p).unwrap();
    Filters { script_text: Some(read_script(&p).unwrap()), script: Some(p), ..f.clone() }
}

/// The junction to the live filter engine; removing it leaves what it points to.
#[cfg(windows)]
pub struct Link(pub PathBuf);

#[cfg(windows)]
impl Drop for Link {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir(&self.0);
    }
}

/// The hash of every decoded picture.
pub fn pictures(c: &Ctx, p: &Path) -> Vec<String> {
    let o = Command::new(&c.t.ffmpeg)
        .args(["-hide_banner", "-loglevel", "error", "-nostdin", "-i"])
        .arg(p)
        .args(["-map", "0:v:0", "-f", "framemd5", "-"])
        .output()
        .unwrap();
    assert!(o.status.success(), "decode failed: {}", String::from_utf8_lossy(&o.stderr));
    String::from_utf8_lossy(&o.stdout).lines().filter(|l| !l.starts_with('#')).map(|l| l.rsplit(',').next().unwrap().trim().to_string()).collect()
}

pub fn pb_number(mut n: u64, out: &mut Vec<u8>) {
    while n > 127 {
        out.push(n as u8 | 128);
        n >>= 7;
    }
    out.push(n as u8);
}

pub fn pb_int(field: u64, n: u64) -> Vec<u8> {
    let mut out = Vec::new();
    pb_number(field << 3, &mut out);
    pb_number(n, &mut out);
    out
}

pub fn pb(field: u64, data: impl AsRef<[u8]>) -> Vec<u8> {
    let mut out = Vec::new();
    pb_number(field << 3 | 2, &mut out);
    pb_number(data.as_ref().len() as u64, &mut out);
    out.extend_from_slice(data.as_ref());
    out
}

/// A picture of 1 x `channels` x the two `sides` (0: any).
pub fn pb_picture(name: &str, channels: u64, sides: [u64; 2]) -> Vec<u8> {
    let dim = |n: u64, any: &str| pb(1, if n > 0 { pb_int(1, n) } else { pb(2, any) });
    let shape = [dim(1, ""), dim(channels, ""), dim(sides[0], "h"), dim(sides[1], "w")].concat();
    [pb(1, name), pb(2, pb(1, [pb_int(1, 1), pb(2, shape)].concat()))].concat()
}

pub fn pb_node(op: &str, inputs: &[&str], output: &str, attributes: &[u8]) -> Vec<u8> {
    let inputs: Vec<u8> = inputs.iter().flat_map(|i| pb(1, i)).collect();
    [inputs, pb(2, output), pb(4, op), attributes.to_vec()].concat()
}

pub fn pb_floats(name: &str, data: &[f32]) -> Vec<u8> {
    let raw: Vec<u8> = data.iter().flat_map(|x| x.to_le_bytes()).collect();
    [pb_int(1, data.len() as u64), pb_int(2, 1), pb(8, name), pb(9, raw)].concat()
}

/// A model from `x` to `y`.
pub fn onnx(nodes: &[Vec<u8>], weights: &[Vec<u8>], input: (u64, [u64; 2]), output: (u64, [u64; 2])) -> Vec<u8> {
    let mut graph: Vec<u8> = nodes.iter().flat_map(|n| pb(1, n)).collect();
    graph.extend(pb(2, "g"));
    graph.extend(weights.iter().flat_map(|w| pb(5, w)));
    graph.extend(pb(11, pb_picture("x", input.0, input.1)));
    graph.extend(pb(12, pb_picture("y", output.0, output.1)));
    [pb_int(1, 8), pb(7, graph), pb(8, pb_int(2, 13))].concat()
}

/// Nearest neighbour, `h` by `w` times.
pub fn resize_node(from: &str) -> Vec<u8> {
    let mode = pb(5, [pb(1, "mode"), pb(4, "nearest"), pb_int(20, 3)].concat());
    pb_node("Resize", &[from, "", "s"], "y", &mode)
}

pub fn enlarging(h: u32, w: u32, channels: u64) -> Vec<u8> {
    let scales = pb_floats("s", &[1.0, 1.0, h as f32, w as f32]);
    onnx(&[resize_node("x")], &[scales], (channels, [0, 0]), (channels, [0, 0]))
}

/// Its weight is said to be in the file `place`.
pub fn outside_model(place: &str) -> Vec<u8> {
    let entry = pb(13, [pb(1, "location"), pb(2, place)].concat());
    let weight = [pb_int(1, 1), pb_int(2, 1), pb(8, "w"), entry, pb_int(14, 1)].concat();
    onnx(&[pb_node("Mul", &["x", "w"], "y", &[])], &[weight], (3, [0, 0]), (3, [0, 0]))
}

pub fn model_file(c: &Ctx, name: &str, data: &[u8]) -> PathBuf {
    let p = c.dir.join(name);
    std::fs::write(&p, data).unwrap();
    p
}

pub fn ai_ctx(name: &str) -> Option<Ctx> {
    // the models do not use AviSynth+, which the Mac that runs these tests and Linux have not
    let c = if cfg!(not(windows)) { ctx(name, &["x264"])? } else { filter_ctx(name)? };
    if !Engine::find(&c.t).is_some_and(|e| e.ort) {
        eprintln!("SKIP {name}: the filter engine has no AI model plugin (update it in Settings)");
        return None;
    }
    Some(c)
}

/// `c` with a tools folder of its own that has the real engine, and nowhere TensorRT.
#[cfg(windows)]
pub fn own_tools(c: &mut Ctx) -> Link {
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

/// `run` without its check of the bar, which goes back when the filters start again.
pub fn rerun(c: &Ctx, j: &Job, o: &Options) -> State {
    run_job(&c.t, j, o, &[], &Control::new(), &mut |_, _, _| {})
}

/// Pictures and a mono sound, `seconds` long: a sweep that is nowhere the same twice, and a beep at `beep`.
/// `video` are extra output arguments; `late` delays the sound.
pub fn trim_source(c: &Ctx, name: &str, seconds: u32, beep: f64, late: f64, video: &[&str]) -> PathBuf {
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
pub fn timed_pictures(c: &Ctx, p: &Path, sync: &[&str]) -> Vec<(f64, String)> {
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

pub const AS_IS: &[&str] = &["-enc_time_base", "demux", "-fps_mode", "passthrough"];

/// The output's pictures are those of a decode of the source from its start, from `start` (the picture there, when
/// one is within a picture of it) up to `end`. Returns where they start.
pub fn same_pictures(c: &Ctx, src: &Path, out: &Path, start: f64, end: f64) -> f64 {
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

pub fn samples(c: &Ctx, p: &Path, map: &str) -> Vec<f32> {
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
pub fn same_sound(c: &Ctx, src: &Path, out: &Path, from: f64, to: f64) {
    let (all, got) = (samples(c, src, "0:a:0"), samples(c, out, "0:a:0"));
    let first = (from * 48000.0).round() as usize;
    let want = ((to * 48000.0).round() as usize).min(all.len()) - first;
    assert!(got.len().abs_diff(want) <= 2, "{} samples instead of {want}", got.len());
    let fits = |at: usize| got.iter().zip(&all[at..]).all(|(a, b)| (a - b).abs() < 0.001);
    assert!((first.saturating_sub(2)..=first + 2).any(|at| fits(at)), "the sound is out of place");
}

pub fn trim_opts(a: AudioCodec, cont: Container, out: &Path) -> Options {
    let mut o = opts(VideoCodec::X264, false, a, cont, out);
    o.vo_mut().quality = 0; // lossless: the pictures can be compared
    o
}

pub fn trimmed(c: &Ctx, src: &Path, start: f64, end: f64) -> Job {
    Job { trim: Some((start, end)), ..job(c, src) }
}

pub fn length_of_sound(c: &Ctx, p: &Path) -> f64 {
    samples(c, p, "0:a:0").len() as f64 / 48000.0
}

/// The text cues of the output's subtitle track `id`: start, end and first line.
pub fn cues(c: &Ctx, p: &Path, id: u32) -> Vec<(String, String, String)> {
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
pub fn pgs(shown: &[(f64, f64)]) -> Vec<u8> {
    pgs_box((320, 180), (10, 10), (16, 2), shown)
}

/// The same made for a `canvas`, the box `size` (under 64 wide) put `at`.
pub fn pgs_box(canvas: (u16, u16), at: (u16, u16), size: (u8, u16), shown: &[(f64, f64)]) -> Vec<u8> {
    pgs_boxes(canvas, &[at], size, shown)
}

/// The same with a box in each place, all at once.
pub fn pgs_boxes(canvas: (u16, u16), places: &[(u16, u16)], size: (u8, u16), shown: &[(f64, f64)]) -> Vec<u8> {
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

/// The output's chapters as "start-end name" in the order of the file, editions apart.
pub fn chapters_of(c: &Ctx, p: &Path) -> Vec<String> {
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

/// Black with a beep's twin: the picture turns white at 0.2 s as the sound starts; one of the two starts `late`.
pub fn late_source(c: &Ctx, ext: &str, (v, a): (f64, f64), frames: u32) -> PathBuf {
    let out = c.dir.join(format!("{}{}.{ext}", (v * 10.0) as u32, (a * 10.0) as u32));
    let (v, a, n) = (v.to_string(), a.to_string(), frames.to_string());
    let d = (frames / 25).to_string();
    let flash = "color=black:s=160x90:r=25,drawbox=c=white:t=fill:enable='gte(t,0.2)'";
    let beep = format!("aevalsrc=0.8*sin(2*PI*1000*t)*gte(t\\,{BEEP_AT}):s=48000:d={d}");
    ff(&c.t, &[&"-itsoffset", &v, &"-f", &"lavfi", &"-i", &flash, &"-itsoffset", &a, &"-f", &"lavfi", &"-i", &beep, &"-frames:v", &n, &"-c:v", &"libx264", &"-preset", &"ultrafast", &"-bf", &"2", &"-pix_fmt", &"yuv420p", &"-c:a", &"ac3", &out]);
    out
}

/// When the picture turns white, after the sound starts.
pub fn flash_after_beep(c: &Ctx, p: &Path) -> f64 {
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

/// A white box, drawn by ASS itself.
pub const BOX: &str = r"{\an7\pos(100,60)\p1}m 0 0 l 120 0 120 60 0 60{\p0}";

/// A dark still picture at 24 fps, without sound.
pub fn dark(c: &Ctx, name: &str, seconds: f64) -> PathBuf {
    let out = c.dir.join(name);
    let graph = format!("color=c=0x303030:s=320x180:r=24:d={seconds}");
    ff(&c.t, &[&"-f", &"lavfi", &"-i", &graph, &"-c:v", &"libx264", &"-preset", &"ultrafast", &"-g", &"24", &"-pix_fmt", &"yuv420p", &out]);
    out
}

pub fn ass_file(c: &Ctx, name: &str, font: &str, lines: &[(f64, f64, &str)]) -> PathBuf {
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

pub fn muxed(c: &Ctx, name: &str, args: &[&dyn AsRef<OsStr>]) -> PathBuf {
    let out = c.dir.join(name);
    let o = synmux_core::tools::command(&c.t.mkvmerge).arg("-o").arg(&out).args(args.iter().map(|a| a.as_ref())).output().unwrap();
    assert!(matches!(o.status.code(), Some(0 | 1)), "mkvmerge failed: {}", String::from_utf8_lossy(&o.stdout));
    out
}

/// The job with its first subtitle track burned in.
pub fn burning(mut j: Job) -> Job {
    j.media.tracks.iter_mut().find(|t| t.kind == Kind::Subtitle).unwrap().burn = true;
    j
}

pub fn with_external(c: &Ctx, src: &Path, sub: &Path) -> Job {
    let mut j = job(c, src);
    j.media.tracks.push(probe::probe_external(&c.t, sub, "eng").unwrap());
    burning(j)
}

/// The numbers and times of the pictures that have something bright.
pub fn bright(c: &Ctx, p: &Path) -> Vec<(u64, f64)> {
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

pub fn on(c: &Ctx, p: &Path, spans: &[(u64, u64)]) {
    let got: Vec<u64> = bright(c, p).iter().map(|x| x.0).collect();
    let want: Vec<u64> = spans.iter().flat_map(|&(a, b)| a..b).collect();
    assert_eq!(got, want, "{}", p.display());
}

pub fn x264_opts(out: &Path) -> Options {
    opts(VideoCodec::X264, false, AudioCodec::Copy, Container::Mkv, out)
}

/// `lines` as a PGS file, and `video` with them as `codec` ("copy": PGS itself, "dvdsub", "dvbsub") in MKV.
pub fn pictured(c: &Ctx, video: &Path, name: &str, sup: &[u8], codec: &str) -> PathBuf {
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
pub fn box_of(c: &Ctx, p: &Path, n: u64) -> [u32; 4] {
    let o = Command::new(&c.t.ffmpeg)
        .args(["-hide_banner", "-loglevel", "error", "-nostdin", "-i"])
        .arg(p)
        .args(["-map", "0:v:0", "-vf", &format!("select=eq(n\\,{n}),format=gray,bbox=min_val=128,metadata=print:file=-"), "-fps_mode", "passthrough", "-f", "null", "-"])
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&o.stdout).into_owned();
    ["x1", "y1", "x2", "y2"].map(|k| text.lines().find_map(|l| l.strip_prefix(&format!("lavfi.bbox.{k}="))).unwrap_or_else(|| panic!("nothing bright in {}", p.display())).parse().unwrap())
}

/// The average or highest `value` (YAVG, YMAX, UAVG...) of a 10-bit picture `n` within `area` (w:h:x:y).
pub fn level(c: &Ctx, p: &Path, n: u64, area: &str, value: &str) -> f64 {
    let graph = format!("select=eq(n\\,{n}),crop={area},signalstats,metadata=print:key=lavfi.signalstats.{value}:file=-");
    let o = Command::new(&c.t.ffmpeg).args(["-hide_banner", "-loglevel", "error", "-nostdin", "-i"]).arg(p).args(["-map", "0:v:0", "-vf", &graph, "-fps_mode", "passthrough", "-f", "null", "-"]).output().unwrap();
    String::from_utf8_lossy(&o.stdout).lines().find_map(|l| l.split_once(&format!("{value}="))).unwrap_or_else(|| panic!("no {value}: {}", String::from_utf8_lossy(&o.stderr))).1.trim().parse().unwrap()
}

/// The request for picture `frame` of `j`'s video, with its burned track.
pub fn burn_request(c: &Ctx, j: &Job, filters: Filters, frame: u64) -> Request {
    Request { burn: Some(j.media.clone()), ..request(c, &j.media.path, filters, frame) }
}

pub fn drawn(c: &Ctx, r: &Request, kept: &Kept) -> (Both, Vec<String>) {
    let early = Mutex::new(None);
    let shown = preview(&c.t, r, kept, &|b: Before| *early.lock().unwrap() = Some(b.picture), &Control::new()).unwrap_or_else(|e| panic!("preview: {e:?}"));
    (Both { before: early.into_inner().unwrap(), after: shown.after, kept: shown.kept }, shown.notes)
}
