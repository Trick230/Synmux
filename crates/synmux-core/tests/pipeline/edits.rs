use std::path::{Path, PathBuf};

use synmux_core::media::model::*;
use synmux_core::filters::preview::Request;
use synmux_core::media::probe;
use synmux_core::convert::run::{run_job, Control, Kept};

use crate::support::*;

/// (name, start in seconds) of the file's chapters.
pub fn edits_chapters(c: &Ctx, p: &Path) -> Vec<(String, f64)> {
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
