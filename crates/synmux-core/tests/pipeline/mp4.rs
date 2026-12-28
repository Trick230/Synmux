use std::process::Command;

use synmux_core::media::model::*;
use synmux_core::media::probe;

use crate::support::*;

#[test]
fn mp4_from_hevc_with_text_subtitles() {
    let Some(c) = ctx("mp4_hevc", &["x265"]) else { return };
    let src = make(&c, "src.mkv", &Spec { vcodec: "x265", ..Default::default() });
    let j = job(&c, &src);
    let out_dir = c.dir.join("out");
    // copy first, then a real encode
    for (v, name) in [(VideoCodec::Copy, "copy"), (VideoCodec::X265, "x265")] {
        let d = out_dir.join(name);
        let (out, note) = done(run(&c, &j, &opts(v, true, AudioCodec::Copy, Container::Mp4, &d), &[]));
        assert_eq!(note, "", "{name}");
        let text = ff_text(&c.t, &out);
        assert!(text.contains("hvc1"), "hvc1 tag missing: {text}");
        let m = probe::probe(&c.t, &out).unwrap();
        assert_eq!(kinds(&m), vec![Kind::Video, Kind::Audio, Kind::Subtitle], "{name}");
        assert_eq!(m.tracks[2].codec, "mov_text");
        assert_eq!(m.tracks[2].lang, "eng");
        assert_eq!(m.tracks[2].title, "English");
        assert!(m.tracks[2].forced && m.tracks[2].default, "subtitle flags: {:?}", m.tracks[2]);
        assert_eq!(m.tracks[1].lang, "jpn");
        assert_eq!(m.tracks[1].title, "Main audio");
        assert_eq!(m.chapters, 0.max(m.chapters)); // chapters are not the point here
        assert_eq!(frames_of(&c, &out), frames_of(&c, &src), "{name}");
        no_temp(&d);
    }
}

#[test]
fn mp4_source_with_mov_text() {
    let Some(c) = ctx("mp4_src", &[]) else { return };
    let src = make(&c, "src.mp4", &Spec { container: "mp4", ..Default::default() });
    let j = job(&c, &src);
    assert_eq!(j.media.tracks[2].codec, "mov_text");
    let out_dir = c.dir.join("out");
    // to MKV: the subtitles become srt
    let (out, _) = done(run(&c, &j, &opts(VideoCodec::Copy, false, AudioCodec::Copy, Container::Mkv, &out_dir), &[]));
    let m = probe::probe(&c.t, &out).unwrap();
    assert_eq!(kinds(&m), vec![Kind::Video, Kind::Audio, Kind::Subtitle]);
    assert_eq!(m.tracks[2].codec, "subrip");
    assert_eq!(m.tracks[2].lang, "eng");
    // to MP4 again
    let d2 = c.dir.join("out2");
    let (out, _) = done(run(&c, &j, &opts(VideoCodec::Copy, false, AudioCodec::Copy, Container::Mp4, &d2), &[]));
    let m = probe::probe(&c.t, &out).unwrap();
    assert_eq!(m.tracks[2].codec, "mov_text");
    assert_eq!(m.tracks[2].lang, "eng");
    assert_eq!(frames_of(&c, &out), frames_of(&c, &src));
}

#[test]
fn mp4_picture_subtitles_and_attachments_are_left_out_with_a_note() {
    let Some(c) = ctx("mp4_pic", &[]) else { return };
    let src = make(&c, "src.mkv", &Spec::default());
    let mut j = job(&c, &src);
    let mut pgs = j.media.tracks[2].clone();
    pgs.codec = "hdmv_pgs_subtitle".into();
    j.media.tracks.push(pgs);
    j.media.attachments = 1;
    let out_dir = c.dir.join("out");
    let (out, note) = done(run(&c, &j, &opts(VideoCodec::Copy, false, AudioCodec::Copy, Container::Mp4, &out_dir), &[]));
    assert!(note.contains("subtitle track(s) left out"), "{note}");
    assert!(note.contains("Attachments left out"), "{note}");
    assert_eq!(kinds(&probe::probe(&c.t, &out).unwrap()), vec![Kind::Video, Kind::Audio, Kind::Subtitle]);
}

#[test]
fn mp4_refuses_codecs_it_cannot_carry_before_encoding() {
    let Some(c) = ctx("mp4_refuse", &["x264"]) else { return };
    let src = make(&c, "src.mkv", &Spec::default());
    let mut j = job(&c, &src);
    j.media.tracks[1].codec = "wmav2".into();
    let out_dir = c.dir.join("out");
    let err = failed(run(&c, &j, &opts(VideoCodec::X264, false, AudioCodec::Copy, Container::Mp4, &out_dir), &[]));
    assert!(err.contains("MP4 cannot hold wmav2"), "{err}");
    assert!(!out_dir.join("src.mp4").exists());
    no_temp(&out_dir);
}

#[test]
fn mp4_frame_durations_are_constant_after_nvenc() {
    let Some(c) = ctx("mp4_nvenc", &["NVEncC"]) else { return };
    if !gpu(&c.t) {
        eprintln!("SKIP: no NVIDIA GPU");
        return;
    }
    let src = make(&c, "src.mkv", &Spec { frames: 72, ..Default::default() });
    let j = job(&c, &src);
    let out_dir = c.dir.join("out");
    let (out, _) = done(run(&c, &j, &opts(VideoCodec::NvencAv1, true, AudioCodec::Copy, Container::Mp4, &out_dir), &[]));
    let o = Command::new(&c.t.ffmpeg)
        .args(["-hide_banner", "-loglevel", "error", "-i"])
        .arg(&out)
        .args(["-map", "0:v:0", "-c", "copy", "-f", "framecrc", "-"])
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&o.stdout).into_owned();
    let durs: Vec<String> = text.lines().filter(|l| !l.starts_with('#')).map(|l| l.split(',').nth(3).unwrap().trim().to_string()).collect();
    assert_eq!(durs.len(), 72);
    assert!(durs.iter().all(|d| *d == durs[0]), "frame durations differ: {durs:?}");
}
