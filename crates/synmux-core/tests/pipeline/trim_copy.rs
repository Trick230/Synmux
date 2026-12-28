use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::process::Command;

use synmux_core::media::model::*;
use synmux_core::media::probe;
use synmux_core::convert::run::{real_range, Control};

use crate::support::*;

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

/// Chapter XML of one edition per entry: (start, end, English and Portuguese name, inner atoms).
fn chapter_xml(editions: &[&str]) -> String {
    let e: String = editions.iter().map(|a| format!("<EditionEntry>{a}</EditionEntry>")).collect();
    format!("<?xml version=\"1.0\"?><Chapters>{e}</Chapters>")
}

fn atom(start: u32, end: u32, name: &str, inner: &str) -> String {
    let display = |n: String, l: &str| format!("<ChapterDisplay><ChapterString>{n}</ChapterString><ChapterLanguage>{l}</ChapterLanguage></ChapterDisplay>");
    format!("<ChapterAtom><ChapterTimeStart>00:00:{start:02}.000</ChapterTimeStart><ChapterTimeEnd>00:00:{end:02}.000</ChapterTimeEnd>{}{}{inner}</ChapterAtom>", display(name.into(), "eng"), display(format!("{name} pt"), "por"))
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
