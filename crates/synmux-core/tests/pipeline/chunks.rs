use std::process::Command;

use synmux_core::media::model::*;
use synmux_core::media::probe;
use synmux_core::convert::run::{run_job, Control};

use crate::support::*;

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
