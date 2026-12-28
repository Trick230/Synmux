use std::path::{Path, PathBuf};
use std::process::Command;

use synmux_core::tools::engine::Engine;
use synmux_core::media::model::*;
use synmux_core::media::probe;
use synmux_core::convert::run::{run_job, Control};

use crate::support::*;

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

fn hdr_ctx(name: &str, need: &[&str]) -> Option<Ctx> {
    let c = ctx(name, need)?;
    if !c.t.dovi_tool.is_file() || !c.t.hdr10plus_tool.is_file() {
        eprintln!("SKIP {name}: dovi_tool or hdr10plus_tool is not installed");
        return None;
    }
    Some(c)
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
