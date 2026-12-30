use std::path::{Path, PathBuf};

use synmux_core::media::model::*;
use synmux_core::media::probe;
use synmux_core::tools::updates::{cpu, Cpu};
use synmux_core::convert::run::{encoder_works, hardware_encoders, nvenc_encoders, Control};

use crate::support::*;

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
    assert!(encoder.starts_with(start) && (encoder.contains(":[Windows][") || encoder.contains(":[Linux][")) && encoder.ends_with("[64 bit] 10bit"), "{encoder}");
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

/// Converts and checks the codec, the pictures and the depth, and of an HDR source (`m0`) the colours and its data.
fn converted(c: &Ctx, j: &Job, src: &Path, o: &Options, codec: &str, m0: Option<&Mastering>, name: &str) -> (PathBuf, String) {
    let (out, note) = done(run(c, j, o, &[]));
    let m = probe::probe(&c.t, &out).unwrap();
    assert_eq!(m.tracks[0].codec, codec, "{name}");
    assert_eq!(frames_of(c, &out), frames_of(c, src), "{name}");
    let text = ff_text(&c.t, &out);
    assert_eq!(text.contains("10le"), o.vo().ten_bit, "{name}: {text}");
    if let Some(m0) = m0 {
        let vi = m.tracks[0].video.as_ref().unwrap();
        assert_eq!((vi.color.primaries, vi.color.transfer, vi.color.matrix), (Some(9), Some(16), Some(9)), "{name}");
        let got = vi.color.mastering.clone().unwrap_or_else(|| panic!("{name}: mastering data lost"));
        for (a, b) in [(got.r, m0.r), (got.g, m0.g), (got.b, m0.b), (got.white, m0.white)] {
            assert!((a.0 - b.0).abs() < 0.001 && (a.1 - b.1).abs() < 0.001, "{name}: {got:?} vs {m0:?}");
        }
        assert!((got.max - m0.max).abs() < 1.0 && (got.min - m0.min).abs() < 0.001, "{name}: {got:?}");
        assert_eq!(vi.color.cll, Some((1000, 400)), "{name}");
    }
    no_temp(Path::new(&o.out_dir));
    (out, note)
}

/// Stands in for VCEEncC: logs each call and does what `mode.txt` says; to work, it has ffmpeg encode with x264.
const FAKE_VCEENCC: &str = r#"
use std::io::Write;
fn main() {
    let dir = std::env::current_exe().unwrap().parent().unwrap().to_path_buf();
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mut log = std::fs::OpenOptions::new().create(true).append(true).open(dir.join("calls.txt")).unwrap();
    writeln!(log, "{}", args.join(" ")).unwrap();
    let mut mode = std::fs::read_to_string(dir.join("mode.txt")).unwrap();
    // "fail2": the first part works
    if let Some(later) = mode.strip_suffix('2') {
        let calls = std::fs::read_to_string(dir.join("calls.txt")).unwrap();
        mode = if calls.lines().filter(|l| l.contains("-i - ")).count() < 2 { "work" } else { later }.to_string();
    }
    let value = |name: &str| &args[args.iter().position(|a| a == name).unwrap() + 1];
    if mode == "work" || mode == "pad" || mode == "other" {
        let ffmpeg = std::fs::read_to_string(dir.join("ffmpeg.txt")).unwrap();
        // "pad": like some AMD cards in AV1, which leave added rows in the picture
        let (pad, encoder, preset) = if mode == "pad" { ("pad=iw:ih+8,format=yuv420p", "libsvtav1", "12") } else { ("null", if args.iter().any(|a| a == "hevc") { "libx265" } else { "libx264" }, if mode == "other" { "medium" } else { "ultrafast" }) };
        let s = std::process::Command::new(ffmpeg)
            .args(["-v", "error", "-y", "-f", "yuv4mpegpipe", "-i", value("-i").as_str(), "-vf", pad, "-c:v", encoder, "-preset", preset, value("-o").as_str()])
            .status()
            .unwrap();
        std::process::exit(s.code().unwrap_or(1));
    }
    if mode == "stall" {
        std::thread::sleep(std::time::Duration::from_secs(120));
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

#[test]
fn a_stand_in_vceencc_is_used_and_stopped() {
    let Some(mut c) = ctx("vceencc_stand_in", &[]) else { return };
    let dir = c.dir.join("vce");
    let exe = built(&c, &dir, if cfg!(windows) { "VCEEncC64.exe" } else { "vceencc" }, FAKE_VCEENCC);

    let src = make(&c, "src.mkv", &Spec::default());
    let j = job(&c, &src);
    c.t.vceencc = exe.clone();
    let go = |c: &Ctx, mode: &str, extra: &str| {
        std::fs::write(dir.join("mode.txt"), mode).unwrap();
        let _ = std::fs::remove_file(dir.join("calls.txt"));
        let out_dir = c.dir.join(format!("{mode}{extra}"));
        let codec = if mode == "pad" { VideoCodec::AmfAv1 } else { VideoCodec::AmfH264 };
        let mut o = opts(codec, false, AudioCodec::Copy, Container::Mkv, &out_dir);
        o.vo_mut().extra = extra.into();
        let st = run(c, &j, &o, &[]);
        if out_dir.exists() {
            no_temp(&out_dir);
        }
        (st, std::fs::read_to_string(dir.join("calls.txt")).unwrap_or_default())
    };

    // no trial before it: the encode, then its version, for the name written into the MKV
    let (st, calls) = go(&c, "work", "");
    let (out, note) = done(st);
    assert_eq!(frames_of(&c, &out), frames_of(&c, &src));
    assert!(!note.contains("enlarged the picture"), "{note}");
    let calls: Vec<&str> = calls.lines().collect();
    assert_eq!(calls.len(), 2, "{calls:?}");
    assert!(calls[0].contains("-i - ") && calls[1] == "--version", "{calls:?}");

    let (_, note) = done(go(&c, "pad", "").0);
    assert!(note.contains("The AMD encoder enlarged the picture to "), "{note}");

    // it cannot: its own error, and nothing takes its place
    let (st, calls) = go(&c, "fail", "");
    assert_eq!(calls.lines().count(), 1, "{calls}");
    let error = failed(st);
    assert!(error.contains("Failed to allocate the surfaces."), "{error}");

    // it says its error and never exits
    let started = std::time::Instant::now();
    let error = failed(go(&c, "hang", "--pa").0);
    assert!(!error.contains('\x1b') && error.contains("Failed to allocate the surfaces.") && !error.contains("Finished with error"), "{error}");
    assert!(started.elapsed().as_secs() < 30, "{:?}", started.elapsed());

    c.t.vceencc = c.dir.join("none.exe");
    let want = if cfg!(target_os = "macos") { "No AMD graphics card or driver that can encode was found" } else { "VCEEncC not found: install it in Settings" };
    assert_eq!(failed(go(&c, "gone", "").0), want);
}

/// Runs itself again with parts of 24 pictures: the variable is the whole process's.
#[cfg(target_os = "linux")]
#[test]
fn a_stand_in_vceencc_encodes_in_parts() {
    const SIZE: &str = "SYNMUX_PART_MB";
    if std::env::var_os(SIZE).is_none() {
        let _g = LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let mut again = std::process::Command::new(std::env::current_exe().unwrap());
        let o = again.args(["--exact", "encoders::a_stand_in_vceencc_encodes_in_parts", "--nocapture"]).env(SIZE, "0").output().unwrap();
        let said = String::from_utf8_lossy(&o.stdout);
        eprint!("{}", String::from_utf8_lossy(&o.stderr));
        assert!(o.status.success() && said.contains("1 passed"), "{said}");
        return;
    }
    let Some(mut c) = ctx("vceencc_parts", &[]) else { return };
    let dir = c.dir.join("vce");
    let exe = built(&c, &dir, "vceencc", FAKE_VCEENCC);
    let plain = make(&c, "plain.mkv", &Spec { frames: 100, ..Default::default() });
    let src = c.dir.join("src.mkv");
    let tags = "h264_metadata=colour_primaries=1:transfer_characteristics=1:matrix_coefficients=1";
    ff(&c.t, &[&"-i", &plain, &"-map", &"0", &"-c", &"copy", &"-bsf:v", &tags, &src]);
    let j = job(&c, &src);
    c.t.vceencc = exe;
    let calls = || std::fs::read_to_string(dir.join("calls.txt")).unwrap_or_default().lines().filter(|l| l.contains("-i - ")).count();
    // each ends in time, and leaves no program and no folder
    let go = |mode: &str, codec: VideoCodec| {
        std::fs::write(dir.join("mode.txt"), mode).unwrap();
        let _ = std::fs::remove_file(dir.join("calls.txt"));
        let out_dir = c.dir.join(format!("{mode}{codec:?}"));
        let (ctl, started, held) = (Control::new(), std::time::Instant::now(), std::cell::Cell::new(false));
        let st = synmux_core::convert::run::run_job(&c.t, &j, &opts(codec, false, AudioCodec::Copy, Container::Mkv, &out_dir), &[], &ctl, &mut |_, _, _| {
            if mode == "stall2" && calls() == 2 {
                ctl.cancel();
            }
            // once, between two parts or in one
            if mode == "work" && calls() == 2 && !held.replace(true) {
                ctl.pause().unwrap();
                let ctl = ctl.clone();
                std::thread::spawn(move || {
                    std::thread::sleep(std::time::Duration::from_millis(400));
                    ctl.resume();
                });
            }
        });
        assert!(started.elapsed().as_secs() < 30, "{mode}: {:?}", started.elapsed());
        if out_dir.exists() {
            no_temp(&out_dir);
        }
        // all of them run in the job's folder
        let left = std::fs::read_dir("/proc").unwrap().flatten().filter(|p| std::fs::read_link(p.path().join("cwd")).is_ok_and(|d| d.starts_with(&out_dir)));
        assert_eq!(left.count(), 0, "{mode}");
        st
    };

    for codec in [VideoCodec::AmfH264, VideoCodec::AmfHevc] {
        let (out, note) = done(go("work", codec));
        assert_eq!((calls(), note.as_str()), (5, ""), "{codec:?}");
        let times: Vec<f64> = timed_pictures(&c, &out, AS_IS).iter().map(|p| p.0).collect();
        assert_eq!(times.len(), 100);
        assert!(times.iter().enumerate().all(|(k, t)| (t - k as f64 * 1001.0 / 24000.0).abs() < 0.002), "{times:?}");
        // the encoder leaves the colours out of the stream itself
        let raw = c.dir.join(if codec == VideoCodec::AmfH264 { "raw.h264" } else { "raw.hevc" });
        ff(&c.t, &[&"-i", &out, &"-map", &"0:v:0", &"-c", &"copy", &raw]);
        assert!(ff_text(&c.t, &raw).contains("bt709"), "{codec:?}: {}", ff_text(&c.t, &raw));
    }

    let (_, note) = done(go("pad", VideoCodec::AmfAv1));
    assert!(calls() == 1 && note.contains("Encoded in one piece (AV1)"), "{note}");

    for mode in ["fail2", "hang2"] {
        let error = failed(go(mode, VideoCodec::AmfH264));
        assert!(calls() == 2 && error.contains("Failed to allocate the surfaces."), "{mode}: {error}");
    }
    let error = failed(go("other2", VideoCodec::AmfH264));
    assert!(error.contains("the parts' stream headers differ"), "{error}");
    let st = go("stall2", VideoCodec::AmfH264);
    assert!(matches!(st, State::Cancelled), "{st:?}");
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
#[cfg_attr(target_os = "macos", ignore = "Settings has no AMD or Intel programs there")]
fn a_missing_encoder_fails_by_its_name_and_none_takes_its_place() {
    let Some(mut c) = ctx("encoder_missing", &[]) else { return };
    let src = make(&c, "src.mkv", &Spec::default());
    let j = job(&c, &src);
    // every encoder's program is gone; ffmpeg is there
    let none = c.dir.join("none");
    for exe in [&mut c.t.x264, &mut c.t.x265, &mut c.t.svtav1, &mut c.t.nvencc, &mut c.t.vceencc, &mut c.t.qsvencc] {
        *exe = none.join(exe.file_name().unwrap());
    }
    for (i, v) in VideoCodec::ALL.into_iter().filter(|v| *v != VideoCodec::Copy && !v.apple()).enumerate() {
        let name = |exe: &Path| format!("{} not found", exe.file_name().unwrap().to_string_lossy());
        let want = match v {
            VideoCodec::X264 => name(&c.t.x264),
            VideoCodec::X265 => name(&c.t.x265),
            VideoCodec::SvtAv1 if cpu() != Cpu::Avx2 => "SVT-AV1 needs a processor with AVX2".into(),
            VideoCodec::SvtAv1 => name(&c.t.svtav1),
            v if v.nvenc() => name(&c.t.nvencc),
            VideoCodec::AmfAv1 | VideoCodec::AmfHevc | VideoCodec::AmfH264 => "VCEEncC not found: install it in Settings".into(),
            _ => "QSVEncC not found: install it in Settings".into(),
        };
        for auto in [false, true] {
            let out_dir = c.dir.join(format!("{auto}-{i}"));
            let mut o = opts(v, v.ten_bit_ok(), AudioCodec::Copy, Container::Mkv, &out_dir);
            o.auto_quality = auto;
            assert_eq!(failed(run(&c, &j, &o, &[])), want, "{v:?} auto={auto}");
            assert!(!out_dir.join("src.mkv").exists(), "{v:?}");
        }
    }
}

const APPLE: [VideoCodec; 2] = [VideoCodec::VtH264, VideoCodec::VtHevc];

#[test]
#[cfg_attr(target_os = "macos", ignore = "a Mac has Apple's chip")]
fn apple_without_a_mac_fails_with_a_plain_sentence() {
    let Some(c) = ctx("apple_missing", &[]) else { return };
    let src = make(&c, "src.mkv", &Spec::default());
    let j = job(&c, &src);
    for (i, v) in APPLE.into_iter().enumerate() {
        for auto in [false, true] {
            let out_dir = c.dir.join(format!("{auto}-{i}"));
            let mut o = opts(v, v.ten_bit_ok(), AudioCodec::Copy, Container::Mkv, &out_dir);
            o.auto_quality = auto;
            assert_eq!(failed(run(&c, &j, &o, &[])), "No Apple chip that can encode this was found", "{v:?} auto={auto}");
            if out_dir.exists() {
                assert!(!out_dir.join("src.mkv").exists(), "{v:?}");
                no_temp(&out_dir);
            }
        }
    }
}

/// The real encoders: an HDR source with the speed preset, then Auto quality with the other one (it skips HDR).
#[test]
#[cfg_attr(not(target_os = "macos"), ignore = "needs Apple's chip")]
fn apple_encoders_on_this_mac() {
    let Some(c) = ctx("apple", &[]) else { return };
    let ffmpeg = |args: &[&str]| {
        let r = synmux_core::tools::command(&c.t.ffmpeg).args(["-hide_banner", "-nostdin"]).args(args).output().unwrap();
        String::from_utf8_lossy(&r.stdout).into_owned() + &String::from_utf8_lossy(&r.stderr)
    };
    let vmaf = !ffmpeg(&["-h", "filter=libvmaf"]).contains("Unknown filter");
    let found = hardware_encoders(&c.t, &Control::new());
    for (v, codec, plain, profile) in [(VideoCodec::VtH264, "h264", "x264", "(High)"), (VideoCodec::VtHevc, "hevc", "x265", "(Main 10)")] {
        if !found.contains(&v) {
            eprintln!("SKIP {v:?}: not on this machine");
            continue;
        }
        let ten_bit = v.ten_bit_ok();
        for auto in [false, true] {
            let name = format!("{v:?} auto={auto}");
            let vcodec = if ten_bit && !auto { "hdr265" } else { plain };
            let src = make(&c, &format!("{codec}-{auto}.mkv"), &Spec { vcodec, ten_bit, frames: 264, size: (1280, 720), ..Default::default() });
            let j = job(&c, &src);
            let m0 = (vcodec == "hdr265").then(|| j.media.tracks[0].video.as_ref().unwrap().color.mastering.clone().expect("source mastering data"));
            let mut o = opts(v, ten_bit, AudioCodec::Copy, Container::Mkv, &c.dir.join(format!("out-{codec}-{auto}")));
            o.auto_quality = auto;
            o.vo_mut().preset = auto as usize;
            let (out, note) = converted(&c, &j, &src, &o, codec, m0.as_ref(), &name);
            if auto && vmaf {
                assert!(note.contains("Auto quality: quality "), "{name}: {note}");
            } else if auto {
                eprintln!("SKIP {name}: this ffmpeg has no libvmaf");
            }
            let text = ff_text(&c.t, &out);
            assert!(text.contains(profile), "{name}: {text}");
            let shown = ffmpeg(&["-i", &out.to_string_lossy(), "-map", "0:v:0", "-vf", "showinfo", "-f", "null", "-"]);
            let pictures: Vec<&str> = shown.lines().filter(|l| l.contains("iskey:")).collect();
            let keys = pictures.iter().filter(|l| l.contains("iskey:1")).count();
            // ffmpeg's own default would put one every 12 pictures
            assert!(keys > 0 && keys * 24 < pictures.len(), "{name}: {keys} key pictures of {}", pictures.len());
            // whether to use them is the chip's choice
            eprintln!("{name}: {} B-frames of {}", pictures.iter().filter(|l| l.contains("type:B")).count(), pictures.len());
        }
    }
}

/// The whole path, with a software encoder in the extra arguments doing the work.
#[test]
#[cfg_attr(not(target_os = "macos"), ignore = "only a Mac takes Apple's encoders")]
fn apple_paths_with_a_software_encoder_in_their_place() {
    let Some(c) = ctx("apple_stand_in", &[]) else { return };
    let src = make(&c, "src.mkv", &Spec { vcodec: "hdr265", ten_bit: true, ..Default::default() });
    let j = job(&c, &src);
    let m0 = j.media.tracks[0].video.as_ref().unwrap().color.mastering.clone().expect("source mastering data");
    for cont in [Container::Mkv, Container::Mp4] {
        for (i, v) in APPLE.into_iter().enumerate() {
            let (extra, codec) = match v {
                VideoCodec::VtHevc => ("-c:v libx265 -preset ultrafast -x265-params log-level=none", "hevc"),
                _ => ("-c:v libx264 -preset ultrafast", "h264"),
            };
            let out_dir = c.dir.join(format!("{}-{i}", cont == Container::Mp4));
            let mut o = opts(v, v.ten_bit_ok(), AudioCodec::Copy, cont, &out_dir);
            o.vo_mut().extra = extra.into();
            converted(&c, &j, &src, &o, codec, Some(&m0), &format!("{v:?} {cont:?}"));
        }
    }
}
