use std::path::Path;

use synmux_core::media::model::*;
use synmux_core::media::probe;
use synmux_core::convert::run::{run_job, Control};

use crate::burn::cue_at;
use crate::edits::edits_chapters;
use crate::support::*;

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

/// The AAC priming an MP4 hides must not put the copied sound after the new video.
#[test]
fn mp4_with_copied_aac() {
    for (name, cont) in [("plain_mp4_mkv", Container::Mkv), ("plain_mp4_mp4", Container::Mp4)] {
        let spec = Spec { container: "mp4", subs: false, chapters: false, ..Default::default() };
        sync_case(name, spec, VideoCodec::X264, AudioCodec::Copy, cont, &["x264"]);
    }
}

/// Sound a little late, and an MP4 cut without re-encoding: more is hidden, or the next packet is not at zero.
#[test]
fn mp4_with_more_or_less_hidden_sound() {
    for (name, a_offset) in [("mp4_5ms", 0.005), ("mp4_15ms", 0.015), ("mp4_40ms", 0.04)] {
        let spec = Spec { container: "mp4", a_offset, subs: false, chapters: false, ..Default::default() };
        sync_case(name, spec, VideoCodec::X264, AudioCodec::Copy, Container::Mkv, &["x264"]);
    }
    let Some(c) = ctx("mp4_cut", &["x264"]) else { return };
    let whole = make(&c, "whole.mp4", &Spec { container: "mp4", subs: false, chapters: false, ..Default::default() });
    let src = c.dir.join("cut.mp4");
    ff(&c.t, &[&"-ss", &"0.19", &"-i", &whole, &"-c", &"copy", &src]);
    let (out, _) = done(run(&c, &job(&c, &src), &opts(VideoCodec::X264, false, AudioCodec::Copy, Container::Mkv, &c.dir.join("out")), &[]));
    let (want, got) = (onset(&c, &src), onset(&c, &out));
    assert!(want < 0.05 && (got - want).abs() < 0.005, "beep at {got} instead of {want}");
}

/// The same for sound added from another file, beside new or copied video, whole or trimmed. A Matroska file is
/// right as it is.
#[test]
fn added_aac_keeps_its_place() {
    let Some(c) = ctx("added_aac", &["x264"]) else { return };
    let src = make(&c, "src.mp4", &Spec { container: "mp4", frames: 120, subs: false, chapters: false, ..Default::default() });
    let late = make(&c, "late.mp4", &Spec { container: "mp4", frames: 120, a_offset: 0.3, subs: false, chapters: false, ..Default::default() });
    let (m4a, silent, mka) = (c.dir.join("a.m4a"), c.dir.join("silent.m4a"), c.dir.join("a.mka"));
    // the second is silent for longer than the packets compared
    for (file, at) in [(&m4a, 1.0), (&silent, 1.7)] {
        let sound = format!("aevalsrc=(0.05*(2*random(0)-1)+0.8*sin(2*PI*1000*t))*gte(t\\,{at}):s=48000:d=4");
        ff(&c.t, &[&"-f", &"lavfi", &"-i", &sound, &"-c:a", &"aac", file]);
    }
    ff(&c.t, &[&"-i", &m4a, &"-c", &"copy", &mka]);
    // AC-3 from another MP4, delayed too, and AAC in a file whose times start later as a whole
    let (ac3, ts) = (c.dir.join("ac3.mp4"), c.dir.join("a.ts"));
    ff(&c.t, &[&"-i", &late, &"-map", &"0", &"-c:v", &"copy", &"-c:a", &"ac3", &ac3]);
    ff(&c.t, &[&"-i", &m4a, &"-c", &"copy", &ts]);
    let mut bad = Vec::new();
    for file in [&m4a, &silent, &late, &ac3, &mka, &ts] {
        let want = onset(&c, file);
        // from the tenth picture on
        for trim in [None, Some((10.0 * 1001.0 / 24000.0, 3.0))] {
            for (video, own) in [(VideoCodec::X264, false), (VideoCodec::Copy, false), (VideoCodec::X264, true), (VideoCodec::Copy, true)] {
                let mut j = job(&c, &src);
                j.media.tracks[1].keep = own;
                j.media.tracks.push(probe::probe_external(&c.t, file, "eng").unwrap());
                // the added sound first: `onset` hears the first one
                if own {
                    j.media.tracks.swap(1, 2);
                }
                j.trim = trim;
                let (out, note) = done(run(&c, &j, &opts(video, false, AudioCodec::Copy, Container::Mkv, &c.dir.join("out")), &[]));
                // copied video is cut at its key picture
                let from = trim.map_or(0.0, |t| if video == VideoCodec::Copy { 0.0 } else { t.0 });
                let got = onset(&c, &out) + from;
                let line = format!("{} {trim:?} {video:?} own {own}: beep at {got:.4} instead of {want:.4} ({note})", file.file_name().unwrap().to_string_lossy());
                eprintln!("{line}");
                if (got - want).abs() > 0.005 || (video == VideoCodec::Copy && pictures(&c, &out).len() != 120) {
                    bad.push(line);
                }
            }
        }
    }
    assert!(bad.is_empty(), "{}", bad.join("\n"));
}

/// Copied video moves with the copied sound beside it and loses no picture. ffmpeg remuxes MPEG-4 first, and that
/// has the priming right already.
#[test]
fn mp4_with_copied_video_and_aac_keeps_its_first_picture() {
    let Some(c) = ctx("mp4_asp", &["opusenc"]) else { return };
    let h264 = make(&c, "h264.mp4", &Spec { container: "mp4", second_audio: true, subs: false, chapters: false, ..Default::default() });
    let mpeg4 = c.dir.join("mpeg4.mp4");
    ff(&c.t, &[&"-i", &h264, &"-map", &"0", &"-c", &"copy", &"-c:v", &"mpeg4", &mpeg4]);
    for src in [&h264, &mpeg4] {
        let mut j = job(&c, src);
        j.media.tracks[2].audio = Some(AudioPick { codec: AudioCodec::Opus, rate: Some(RateMode::Vbr), number: 128, bits: 0 });
        let (out, _) = done(run(&c, &j, &opts(VideoCodec::Copy, false, AudioCodec::Copy, Container::Mkv, &c.dir.join("out")), &[]));
        assert_eq!(pictures(&c, &out), pictures(&c, src), "{}", src.display());
        let (want, got) = (onset(&c, src), onset(&c, &out));
        assert!((got - want).abs() < 0.005, "{}: beep at {got} instead of {want}", src.display());
    }
}

/// More hidden than ffmpeg lists, silence that tells no packets apart, and both in a trimmed job.
#[test]
fn mp4_with_much_hidden_or_silent_sound() {
    let Some(c) = ctx("mp4_long", &["x264"]) else { return };
    let srt = c.dir.join("cues.srt");
    std::fs::write(&srt, "1\n00:00:00,100 --> 00:00:01,000\nHello\n").unwrap();
    // one key picture, quiet noise until `noise`, a beep from 3 s on
    let clip = |name: &str, noise: f64, late: &str| {
        let sound = format!("aevalsrc=0.05*(2*random(0)-1)*lt(t\\,{noise})+0.8*sin(2*PI*1000*t)*gte(t\\,3):s=48000:d=5");
        let out = c.dir.join(name);
        ff(&c.t, &[&"-f", &"lavfi", &"-i", &"testsrc2=size=320x180:rate=25:duration=5", &"-itsoffset", &late, &"-f", &"lavfi", &"-i", &sound, &"-i", &srt, &"-map", &"0:v", &"-map", &"1:a", &"-map", &"2:s", &"-c:v", &"libx264", &"-preset", &"ultrafast", &"-g", &"250", &"-c:a", &"aac", &"-c:s", &"mov_text", &out]);
        out
    };
    let cut = |name: &str, from: &Path, at: &str| {
        let out = c.dir.join(name);
        ff(&c.t, &[&"-ss", &at, &"-i", &from, &"-map", &"0:v", &"-map", &"0:a", &"-c", &"copy", &out]);
        out
    };
    let noisy = cut("noisy.mp4", &clip("a.mp4", 9.0, "0"), "1.5");
    let silent = clip("silent.mp4", 0.0, "0.03");
    let ends = cut("ends.mp4", &clip("b.mp4", 2.0, "0"), "2.1");
    let mut bad = Vec::new();
    for (src, trim) in [(&noisy, None), (&silent, None), (&ends, Some((0.0, 1.6)))] {
        let mut j = job(&c, src);
        j.trim = trim;
        let (out, _) = done(run(&c, &j, &opts(VideoCodec::X264, false, AudioCodec::Copy, Container::Mkv, &c.dir.join("out")), &[]));
        let (want, got) = (onset(&c, src), onset(&c, &out));
        if (got - want).abs() > 0.005 {
            bad.push(format!("{}: beep at {got} instead of {want}", src.display()));
        }
    }
    assert!(bad.is_empty(), "{}", bad.join("\n"));
}

#[test]
fn mp4_with_copied_aac_trimmed() {
    let Some(c) = ctx("plain_mp4_trim", &["x264"]) else { return };
    let src = make(&c, "src.mp4", &Spec { container: "mp4", a_offset: 0.015, subs: false, chapters: false, ..Default::default() });
    let mut j = job(&c, &src);
    j.trim = Some((0.0, 1.5));
    let (out, _) = done(run(&c, &j, &opts(VideoCodec::X264, false, AudioCodec::Copy, Container::Mkv, &c.dir.join("out")), &[]));
    let (want, got) = (onset(&c, &src), onset(&c, &out));
    assert!((got - want).abs() < 0.005, "beep at {got} instead of {want}");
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
    // H.264 with B pictures has decoding times only: copied at a constant rate, with the pictures in their order
    let pictures = |p: &std::path::Path| -> Vec<String> {
        let text = c.dir.join("pictures.md5");
        ff(&c.t, &[&"-copyts", &"-i", &p, &"-map", &"0:v:0", &"-fps_mode", &"passthrough", &"-f", &"framemd5", &text]);
        std::fs::read_to_string(text).unwrap().lines().filter(|l| !l.starts_with('#')).map(|l| l.rsplit(',').next().unwrap().trim().to_string()).collect()
    };
    for (name, late, bf) in [("h.wmv", (0.0, 0.0), "2"), ("h3.wmv", (0.0, 0.0), "3"), ("hv.wmv", (0.48, 0.0), "2"), ("ha.wmv", (0.0, 0.48), "2"), ("ma.wmv", (0.0, 0.48), "2")] {
        let src = make(name, late, if name == "ma.wmv" { "mpeg4" } else { "libx264" }, bf);
        let j = job(&c, &src);
        let (want, shown) = (late.0 - late.1, pictures(&src));
        for (v, a, cont) in [
            (copy, AudioCodec::Copy, Container::Mkv),
            (copy, AudioCodec::Opus, Container::Mkv),
            (copy, AudioCodec::Copy, Container::Mp4),
            (copy, AudioCodec::Opus, Container::Mp4),
            (x, AudioCodec::Copy, Container::Mkv),
            (x, AudioCodec::Opus, Container::Mkv),
        ] {
            // MP4 cannot hold WMA
            if cont == Container::Mp4 && a == AudioCodec::Copy {
                continue;
            }
            let (out, note) = done(run(&c, &j, &opts(v, false, a, cont, &c.dir.join("out")), &[]));
            let (got, frames) = (flash_after_beep(&c, &out), frames_of(&c, &out));
            let line = format!("{name} {v:?}+{a:?} {cont:?}: {got:.3} for {want:.3}, {frames} frames ({note})");
            // none of the pictures from before the sound is lost
            if (got - want).abs() > 0.025 || shown.len() < 50 || frames < shown.len() as u64 || (v == copy && pictures(&out) != shown) {
                bad.push(line);
            }
        }
    }
    assert!(bad.is_empty(), "{}", bad.join("\n"));
    // at a variable rate the order cannot be told
    let uneven = c.dir.join("u.wmv");
    let mkv = late_source(&c, "mkv", (0.0, 0.0), 50);
    ff(&c.t, &[&"-i", &mkv, &"-vf", &"select=mod(n\\,5)", &"-fps_mode", &"vfr", &"-c:v", &"libx264", &"-bf", &"2", &"-c:a", &"wmav2", &"-f", &"asf", &uneven]);
    let e = failed(run(&c, &job(&c, &uneven), &opts(copy, false, AudioCodec::Copy, Container::Mkv, &c.dir.join("out")), &[]));
    assert!(e.contains("cannot be copied; re-encode it"), "{e}");
    // but it can be trimmed when it is re-encoded
    let mut j = job(&c, &uneven);
    j.trim = Some((0.4, 1.8));
    let (out, _) = done(run(&c, &j, &opts(x, false, AudioCodec::Copy, Container::Mkv, &c.dir.join("out")), &[]));
    // 1.4 s, with every fifth picture gone or filled in
    assert!((27..=36).contains(&frames_of(&c, &out)), "{}", frames_of(&c, &out));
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

/// With B pictures H.264 in WMV has no time a cut could use, and MPEG-4 lacks some: they are cut in an MKV that has them.
#[test]
fn wmv_with_b_pictures_is_trimmed() {
    let Some(c) = ctx("wmv_trims", &["x264", "opusenc"]) else { return };
    let mut bad = Vec::new();
    // the picture turns white at 2.6 s as the sound starts, `late` later
    for (name, late, codec) in [("t.wmv", 0.0, "libx264"), ("ta.wmv", 0.48, "libx264"), ("m.wmv", 0.0, "mpeg4"), ("ma.wmv", 0.48, "mpeg4")] {
        let src = c.dir.join(name);
        let flash = "color=black:s=160x90:r=25:d=6,drawbox=c=white:t=fill:enable='gte(t,2.6)'";
        let beep = "aevalsrc=0.8*sin(2*PI*1000*t)*gte(t\\,2.6):s=48000:d=6";
        ff(&c.t, &[&"-f", &"lavfi", &"-i", &flash, &"-itsoffset", &late.to_string(), &"-f", &"lavfi", &"-i", &beep, &"-c:v", &codec, &"-g", &"25", &"-bf", &"2", &"-pix_fmt", &"yuv420p", &"-c:a", &"wmav2", &"-f", &"asf", &src]);
        // the range is in the file's own times, where the video may start before 0; from 0 it is all there
        let white = flash_after_beep(&c, &src) + onset(&c, &src);
        let early = (2.6 - white).max(0.0);
        for trim in [(0.0, 4.0), (0.2, 4.0), (0.8, 4.0), (2.0, 5.0)] {
            for v in [VideoCodec::X264, VideoCodec::Copy] {
                for a in [AudioCodec::Opus, AudioCodec::Copy] {
                    let mut j = job(&c, &src);
                    j.trim = Some(trim);
                    let (out, note) = done(run(&c, &j, &opts(v, false, a, Container::Mkv, &c.dir.join("out")), &[]));
                    let (got, frames) = (flash_after_beep(&c, &out), frames_of(&c, &out));
                    let from = if trim.0 > 0.0 { trim.0 } else { -early };
                    let want = ((trim.1 - from) * 25.0_f64).round() as u64;
                    let flash = got + onset(&c, &out);
                    let line = format!("{name} {trim:?} {v:?}+{a:?}: {got:.3} for {:.3}, {frames} frames for {want}, white at {flash:.3} for {:.3} ({note})", -late, white - from);
                    eprintln!("{line}");
                    // a copy goes from key picture to key picture, at most 25 apart
                    let right = if v == VideoCodec::Copy { (want..=want + 50).contains(&frames) } else { frames.abs_diff(want) <= 2 && (flash - (white - from)).abs() < 0.045 };
                    if (got + late).abs() > 0.025 || !right || !out.file_name().unwrap().to_string_lossy().starts_with(name.trim_end_matches(".wmv")) {
                        bad.push(line);
                    }
                }
            }
        }
    }
    assert!(bad.is_empty(), "{}", bad.join("\n"));
}

/// What comes from other files keeps its place on the source's clock when a WMV's video starts before its sound, or after 0.
#[test]
fn wmv_with_b_pictures_keeps_outside_tracks_in_place() {
    let Some(c) = ctx("wmv_outside", &["x264", "opusenc"]) else { return };
    let (srt, wav, ogm) = (c.dir.join("a.srt"), c.dir.join("a.wav"), c.dir.join("a.txt"));
    let mut bad = Vec::new();
    for (name, codec, video, sound) in [("early264", "libx264", "0", "0.48"), ("early4", "mpeg4", "0", "0.48"), ("late264", "libx264", "0.48", "0"), ("late4", "mpeg4", "0.48", "0")] {
        let src = c.dir.join(format!("{name}.wmv"));
        let flash = "color=c=0x303030:s=320x180:r=25:d=6,drawbox=c=white:t=fill:enable='gte(t,2.6)'";
        ff(&c.t, &[&"-itsoffset", &video, &"-f", &"lavfi", &"-i", &flash, &"-itsoffset", &sound, &"-f", &"lavfi", &"-i", &"sine=d=6", &"-c:v", &codec, &"-g", &"25", &"-bf", &"2", &"-pix_fmt", &"yuv420p", &"-c:a", &"wmav2", &"-f", &"asf", &src]);
        let white = bright(&c, &src).iter().find(|x| x.0 > 60).unwrap().1 - job(&c, &src).media.start;
        // all of them 1 s before the picture turns white
        let at = white - 1.0;
        std::fs::write(&srt, format!("1\n00:00:{at:06.3} --> 00:00:{:06.3}\nHHHH\n", at + 0.6).replace('.', ",")).unwrap();
        std::fs::write(&ogm, format!("CHAPTER01=00:00:{at:06.3}\r\nCHAPTER01NAME=One\r\n")).unwrap();
        ff(&c.t, &[&"-f", &"lavfi", &"-i", &format!("aevalsrc=0.8*sin(2*PI*1000*t)*gte(t\\,{at:.3}):s=48000:d=5.5"), &wav]);
        for trim in [None, Some((0.0, 4.0)), Some((0.8, 4.0))] {
            for (v, a) in [(VideoCodec::X264, AudioCodec::Opus), (VideoCodec::X264, AudioCodec::Copy), (VideoCodec::Copy, AudioCodec::Copy), (VideoCodec::Copy, AudioCodec::Opus)] {
                let mut j = job(&c, &src);
                j.media.tracks.iter_mut().filter(|t| t.kind == Kind::Audio).for_each(|t| t.keep = false);
                j.media.tracks.push(probe::probe_external(&c.t, &wav, "eng").unwrap());
                j.media.tracks.push(probe::probe_external(&c.t, &srt, "eng").unwrap());
                j.edits.chapters = Some(ogm.clone());
                j.trim = trim;
                let (out, note) = done(run(&c, &j, &opts(v, false, a, Container::Mkv, &c.dir.join("out")), &[]));
                let beep = -flash_after_beep(&c, &out);
                let white = onset(&c, &out) - beep;
                let (cue, chapter) = (cue_at(&c, &out) - white, edits_chapters(&c, &out).last().map_or(f64::NAN, |x| x.1) - white);
                let line = format!("{name} {trim:?} {v:?}+{a:?}: from the white, sound {beep:.3}, line {cue:.3}, chapter {chapter:.3} ({note})");
                eprintln!("{line}");
                if ![beep, cue, chapter].iter().all(|x| (x + 1.0).abs() < 0.045) {
                    bad.push(line);
                }
            }
            let mut j = with_external(&c, &src, &srt);
            j.trim = trim;
            let (out, note) = done(run(&c, &j, &opts(VideoCodec::X264, false, AudioCodec::Copy, Container::Mkv, &c.dir.join("burn")), &[]));
            let lit = bright(&c, &out);
            // the line, then the white
            let white = lit.windows(2).find(|w| w[1].1 - w[0].1 > 0.1).map_or(f64::NAN, |w| w[1].1);
            let line = format!("{name} {trim:?} burned: from the white {:.3} ({note})", lit[0].1 - white);
            eprintln!("{line}");
            if !((lit[0].1 - white + 1.0).abs() < 0.045) {
                bad.push(line);
            }
        }
        if codec == "libx264" {
            let mut j = job(&c, &src);
            j.media.tracks.iter_mut().filter(|t| t.kind == Kind::Audio).for_each(|t| t.keep = false);
            let mut o = Options::default();
            o.mode = Mode::Extract;
            let to = c.dir.join(format!("{name} extracted"));
            o.out_dir = to.to_string_lossy().into_owned();
            done(run(&c, &j, &o, &[]));
            let raw = std::fs::read_dir(&to).unwrap().map(|e| e.unwrap().path()).find(|p| p.extension().is_some_and(|e| e == "264")).unwrap();
            assert_eq!(frames_of(&c, &raw), frames_of(&c, &src), "{name}");
        }
    }
    assert!(bad.is_empty(), "{}", bad.join("\n"));
}

/// A copied video that starts late, by a time that is not a whole number of milliseconds, keeps its first key picture when trimmed.
#[test]
fn trimmed_late_copy_keeps_its_key_picture() {
    let Some(c) = ctx("late_key", &["x264"]) else { return };
    for off in [0.0, 0.5, 0.52, 7.0] {
        let src = make(&c, "late.mkv", &Spec { frames: 120, v_offset: off, a_offset: off, subs: false, chapters: false, ..Default::default() });
        let mut j = job(&c, &src);
        for trim in [Some((0.4, 3.5)), Some((0.0, 3.5)), Some((0.0, 60.0))] {
            j.trim = trim;
            let (out, note) = done(run(&c, &j, &opts(VideoCodec::Copy, false, AudioCodec::Copy, Container::Mkv, &c.dir.join("out")), &[]));
            assert_eq!(pictures(&c, &out).len(), 120, "start {off} {trim:?} ({note})");
        }
    }
}
