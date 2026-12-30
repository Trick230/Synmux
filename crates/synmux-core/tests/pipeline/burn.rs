use std::path::Path;
use std::process::Command;

use synmux_core::media::model::*;
use synmux_core::media::probe;
use synmux_core::convert::run::{run_job, Control};

use crate::support::*;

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
pub fn cue_at(c: &Ctx, p: &Path) -> f64 {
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
