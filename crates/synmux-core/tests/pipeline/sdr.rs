use std::path::{Path, PathBuf};

use synmux_core::media::model::*;
use synmux_core::filters::preview::{Picture, Request};
use synmux_core::convert::run::{run_job, Control, Kept};

use crate::support::*;

const TO_SDR: &str = "HDR to SDR";
/// macOS has no Vulkan and the tests hide it on Linux, so the processor makes it there, and a note says so.
const BY_PROCESSOR: bool = cfg!(any(target_os = "macos", target_os = "linux"));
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
        assert!(if BY_PROCESSOR { note.contains(PROCESSOR_NOTE) } else { !note.contains(TO_SDR) }, "{name}: {note}");
        is_sdr(&c, &out);
        let got = level(&c, &out, 12, "80:80:40:30", "YAVG");
        // the processor makes this white darker, as in sdr_white_and_black
        let (wanted, shown) = if BY_PROCESSOR { (202.5, 205..=229) } else { (235.0, 246..=255) };
        assert!((got - wanted).abs() <= 2.0, "{name}: {got}");
        let (after, notes) = drawn(&c, &request(&c, &src, Filters { sdr: true, ..filters }, 12), &Kept::default());
        assert!(if BY_PROCESSOR { notes == [PROCESSOR_NOTE] } else { notes.is_empty() }, "{name}: {notes:?}");
        // the middle of the left half
        let p = after.after;
        let at = (p.height / 2 * p.width + p.width / 4) as usize * 4;
        assert!(p.bgra[at..at + 3].iter().all(|v| shown.contains(v)), "{name}: {:?}", &p.bgra[at..at + 3]);
    }
}
