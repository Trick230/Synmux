use std::path::{Path, PathBuf};

use synmux_core::media::model::*;
use synmux_core::media::probe;

use crate::support::*;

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

/// Gives a WMV of ffmpeg's a cover, as WM/Picture: ffmpeg itself writes one as an ordinary stream.
fn add_cover(wmv: &Path, jpeg: &[u8]) {
    const HEADER_END: usize = 30;
    const EXTENDED: [u8; 16] = [0x40, 0xA4, 0xD0, 0xD2, 0x07, 0xE3, 0xD2, 0x11, 0x97, 0xF0, 0x00, 0xA0, 0xC9, 0x5E, 0xA8, 0x50];
    const PROPERTIES: [u8; 16] = [0xA1, 0xDC, 0xAB, 0x8C, 0x47, 0xA9, 0xCF, 0x11, 0x8E, 0xE4, 0x00, 0xC0, 0x0C, 0x20, 0x53, 0x65];
    let utf16 = |s: &str| -> Vec<u8> { s.encode_utf16().chain([0]).flat_map(u16::to_le_bytes).collect() };
    let mut b = std::fs::read(wmv).unwrap();
    let u64_at = |b: &[u8], at: usize| u64::from_le_bytes(b[at..at + 8].try_into().unwrap());
    let header = u64_at(&b, 16) as usize;
    let (mut at, mut extended, mut properties) = (HEADER_END, None, None);
    while at < header {
        if b[at..at + 16] == EXTENDED {
            extended = Some(at);
        } else if b[at..at + 16] == PROPERTIES {
            properties = Some(at);
        }
        at += u64_at(&b, at + 16) as usize;
    }
    // a front cover
    let mut value = vec![3u8];
    value.extend((jpeg.len() as u32).to_le_bytes());
    value.extend([utf16("image/jpeg"), utf16("")].concat());
    value.extend(jpeg);
    let name = utf16("WM/Picture");
    let mut descriptor = (name.len() as u16).to_le_bytes().to_vec();
    descriptor.extend(name);
    descriptor.extend(1u16.to_le_bytes());
    descriptor.extend(u16::try_from(value.len()).unwrap().to_le_bytes());
    descriptor.extend(value);
    let added = if let Some(at) = extended {
        let (size, count) = (u64_at(&b, at + 16), u16::from_le_bytes([b[at + 24], b[at + 25]]));
        b[at + 16..at + 24].copy_from_slice(&(size + descriptor.len() as u64).to_le_bytes());
        b[at + 24..at + 26].copy_from_slice(&(count + 1).to_le_bytes());
        b.splice(at + size as usize..at + size as usize, descriptor.iter().copied());
        descriptor.len()
    } else {
        let mut object = EXTENDED.to_vec();
        object.extend((26 + descriptor.len() as u64).to_le_bytes());
        object.extend(1u16.to_le_bytes());
        object.extend(&descriptor);
        b.splice(header..header, object.iter().copied());
        let count = u32::from_le_bytes(b[24..28].try_into().unwrap());
        b[24..28].copy_from_slice(&(count + 1).to_le_bytes());
        object.len()
    };
    b[16..24].copy_from_slice(&((header + added) as u64).to_le_bytes());
    // the properties come before what was added, or moved by it
    let mut at = properties.expect("no File Properties object");
    if extended.is_some_and(|e| e < at) {
        at += added;
    }
    let size = b.len() as u64;
    b[at + 40..at + 48].copy_from_slice(&size.to_le_bytes());
    std::fs::write(wmv, b).unwrap();
}

#[test]
fn the_cover_of_a_wmv_is_kept() {
    let Some(c) = ctx("wmv_cover", &["x264", "opusenc"]) else { return };
    let src = make_wmv(&c);
    let picture = c.dir.join("picture.jpg");
    ff(&c.t, &[&"-f", &"lavfi", &"-i", &"color=c=red:s=64x64", &"-frames:v", &"1", &picture]);
    let jpeg = std::fs::read(&picture).unwrap();
    add_cover(&src, &jpeg);
    let said = ff_text(&c.t, &src);
    assert!(said.contains("(attached pic)"), "{said}");
    let j = job(&c, &src);
    assert_eq!((j.media.chapters, j.media.attachments), (2, 1));
    for (v, a) in [(VideoCodec::Copy, AudioCodec::Copy), (VideoCodec::X264, AudioCodec::Opus)] {
        let (out, note) = done(run(&c, &j, &opts(v, false, a, Container::Mkv, &c.dir.join("out")), &[]));
        assert!(!note.contains("Attachments"), "{v:?}: {note}");
        let m = probe::probe(&c.t, &out).unwrap();
        assert_eq!((m.chapters, m.attachments), (2, 1), "{v:?}");
        assert_eq!(kinds(&m), vec![Kind::Video, Kind::Audio]);
        let got = c.dir.join("got.jpg");
        let mut wanted = std::ffi::OsString::from("1:");
        wanted.push(&got);
        let o = synmux_core::tools::command(&c.t.mkvextract).arg(&out).arg("attachments").arg(wanted).output().unwrap();
        assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stdout));
        assert_eq!(std::fs::read(&got).unwrap(), jpeg, "{v:?}");
    }
    // cut through a remuxed copy, where the sound has to stay the first track
    let first = c.dir.join("sound first.wmv");
    ff(&c.t, &[&"-f", &"lavfi", &"-i", &"testsrc=s=160x90:r=25:d=4", &"-f", &"lavfi", &"-i", &"sine=d=4", &"-map", &"1:a", &"-map", &"0:v", &"-c:v", &"libx264", &"-g", &"25", &"-bf", &"2", &"-pix_fmt", &"yuv420p", &"-c:a", &"wmav2", &"-f", &"asf", &first]);
    add_cover(&first, &jpeg);
    for (v, a) in [(VideoCodec::Copy, AudioCodec::Copy), (VideoCodec::X264, AudioCodec::Opus)] {
        let mut j = job(&c, &first);
        assert_eq!((kinds(&j.media), j.media.attachments), (vec![Kind::Audio, Kind::Video], 1));
        j.trim = Some((1.0, 3.0));
        let (out, note) = done(run(&c, &j, &opts(v, false, a, Container::Mkv, &c.dir.join("out")), &[]));
        let m = probe::probe(&c.t, &out).unwrap();
        assert_eq!((m.tracks.len(), m.attachments), (2, 1), "{v:?}: {note}");
    }
    for chapters in [true, false] {
        let mut j = job(&c, &src);
        j.keep_chapters = chapters;
        for t in j.media.tracks.iter_mut() {
            t.keep = false;
        }
        let mut o = Options::default();
        o.mode = Mode::Extract;
        let out_dir = c.dir.join(format!("extract{chapters}"));
        o.out_dir = out_dir.to_string_lossy().into_owned();
        let (_, note) = done(run(&c, &j, &o, &[]));
        assert_eq!(note, "");
        assert_eq!(std::fs::read(out_dir.join("w attachments").join("cover.jpg")).unwrap(), jpeg);
        if chapters {
            assert_two_chapters(&out_dir.join("w.chapters.xml"));
        }
        no_temp(&out_dir);
    }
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
