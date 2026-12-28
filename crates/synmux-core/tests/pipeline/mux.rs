use std::path::Path;
use std::sync::atomic::Ordering;

use synmux_core::media::model::*;
use synmux_core::media::probe;
use synmux_core::convert::run::place;

use crate::support::*;

#[test]
fn copy_mux_with_external_subtitle_and_language() {
    let Some(c) = ctx("ext_sub", &[]) else { return };
    let src = make(&c, "Show 01.mkv", &Spec { subs: false, chapters: false, ..Default::default() });
    let srt = c.dir.join("Show 01.pt-BR.srt");
    std::fs::write(&srt, "1\n00:00:00,500 --> 00:00:01,500\nOl\u{e1}\n").unwrap();
    assert!(synmux_core::media::files::matches(&src, &srt));
    let lang = synmux_core::media::files::lang_of(&src, &srt);
    assert_eq!(lang, "pt-BR");
    let mut j = job(&c, &src);
    let t = probe::probe_external(&c.t, &srt, &lang).unwrap();
    assert_eq!((t.kind, t.lang.as_str(), t.codec.as_str()), (Kind::Subtitle, "pt-BR", "subrip"));
    j.media.tracks.push(t);
    let out_dir = c.dir.join("out");
    let (out, _) = done(run(&c, &j, &opts(VideoCodec::Copy, false, AudioCodec::Copy, Container::Mkv, &out_dir), &[]));
    let m = probe::probe(&c.t, &out).unwrap();
    assert_eq!(kinds(&m), vec![Kind::Video, Kind::Audio, Kind::Subtitle]);
    assert_eq!(m.tracks[2].lang, "pt-BR");
    // copy of the video: identical frame count, nothing re-encoded
    assert_eq!(m.tracks[0].codec, "h264");
    assert_eq!(frames_of(&c, &out), frames_of(&c, &src));
    // an external audio track too, with an unreadable-by-name language
    let wav = c.dir.join("Show 01.fre.mka");
    ff(&c.t, &[&"-f", &"lavfi", &"-i", &"sine=d=1", &"-c:a", &"flac", &wav]);
    let mut j2 = job(&c, &src);
    j2.media.tracks.push(probe::probe_external(&c.t, &wav, &synmux_core::media::files::lang_of(&src, &wav)).unwrap());
    let d2 = c.dir.join("out2");
    let (out, _) = done(run(&c, &j2, &opts(VideoCodec::Copy, false, AudioCodec::Copy, Container::Mkv, &d2), &[]));
    let m = probe::probe(&c.t, &out).unwrap();
    assert_eq!(m.tracks[2].lang, "fre");
    assert_eq!(m.tracks[2].codec, "flac");
}

#[test]
fn order_flags_and_titles_survive() {
    let Some(c) = ctx("order", &["x264", "opusenc"]) else { return };
    let src = make(&c, "src.mkv", &Spec { second_audio: true, ..Default::default() });
    let mut j = job(&c, &src);
    assert_eq!(kinds(&j.media), vec![Kind::Video, Kind::Audio, Kind::Audio, Kind::Subtitle]);
    // the second audio first, the subtitle before the video
    j.media.tracks.swap(1, 2);
    j.media.tracks.swap(0, 3);
    let want: Vec<(Kind, String, String, bool, bool)> =
        j.media.tracks.iter().map(|t| (t.kind, t.lang.clone(), t.title.clone(), t.default, t.forced)).collect();
    assert_eq!(want[0].0, Kind::Subtitle);
    for (v, a) in [(VideoCodec::Copy, AudioCodec::Copy), (VideoCodec::X264, AudioCodec::Opus)] {
        let d = c.dir.join(format!("out-{v:?}"));
        let (out, _) = done(run(&c, &j, &opts(v, false, a, Container::Mkv, &d), &[]));
        let m = probe::probe(&c.t, &out).unwrap();
        let got: Vec<(Kind, String, String, bool, bool)> =
            m.tracks.iter().map(|t| (t.kind, t.lang.clone(), t.title.clone(), t.default, t.forced)).collect();
        assert_eq!(got, want, "{v:?}");
    }
}

#[test]
fn each_audio_track_has_its_own_format() {
    let Some(c) = ctx("own_audio", &["opusenc", "qaac"]) else { return };
    let src = make(&c, "src.mkv", &Spec { second_audio: true, acodec: "ac3", subs: false, ..Default::default() });
    let mut j = job(&c, &src);
    j.media.tracks[1].audio = Some(AudioPick { codec: AudioCodec::Opus, rate: Some(RateMode::Cbr), number: 128, bits: 0 });
    j.media.tracks[2].audio = Some(AudioPick { codec: AudioCodec::Aac, rate: Some(RateMode::Vbr), number: 91, bits: 0 });
    for (cont, ext) in [(Container::Mkv, "mkv"), (Container::Mp4, "mp4")] {
        let d = c.dir.join(format!("out-{ext}"));
        let (out, _) = done(run(&c, &j, &opts(VideoCodec::Copy, false, AudioCodec::Copy, cont, &d), &[]));
        let m = probe::probe(&c.t, &out).unwrap();
        let a: Vec<(&str, &str)> = m.tracks.iter().filter(|t| t.kind == Kind::Audio).map(|t| (t.codec.as_str(), t.lang.as_str())).collect();
        assert_eq!(a, vec![("opus", "jpn"), ("aac", "eng")], "{ext}");
        no_temp(&d);
    }
}

#[test]
fn an_audio_track_uses_its_own_rate_mode() {
    let Some(c) = ctx("own_rate", &["qaac"]) else { return };
    // surround, where kb/s grow with the channels and a VBR level does not
    let src = make(&c, "src.mkv", &Spec { channels: 6, acodec: "ac3", subs: false, ..Default::default() });
    let mut j = job(&c, &src);
    let mut size = |name: &str, rate, own| {
        let d = c.dir.join(format!("out-{name}"));
        let mut o = opts(VideoCodec::Copy, false, AudioCodec::Aac, Container::Mkv, &d);
        (o.aac_rate, o.aac_level, o.bitrate) = (rate, 63, 192);
        j.media.tracks[1].audio = own;
        std::fs::metadata(done(run(&c, &j, &o, &[])).0).unwrap().len()
    };
    let vbr = size("vbr", RateMode::Vbr, None);
    let cbr = size("cbr", RateMode::Cbr, None);
    let pick = |rate, number| Some(AudioPick { codec: AudioCodec::Aac, rate: Some(rate), number, bits: 0 });
    let own_cbr = size("own-cbr", RateMode::Vbr, pick(RateMode::Cbr, 192));
    let own_vbr = size("own-vbr", RateMode::Cbr, pick(RateMode::Vbr, 63));
    let near = |a: u64, b: u64| a.abs_diff(b) < (cbr - vbr) / 10;
    assert!(cbr > vbr && near(own_cbr, cbr) && near(own_vbr, vbr), "vbr {vbr}, cbr {cbr}, own {own_vbr} and {own_cbr}");
}

#[test]
fn an_audio_track_set_to_copy_keeps_its_codec_under_another_output_format() {
    let Some(c) = ctx("own_audio_copy", &["qaac"]) else { return };
    let src = make(&c, "src.mkv", &Spec { second_audio: true, acodec: "ac3", subs: false, ..Default::default() });
    let mut j = job(&c, &src);
    j.media.tracks[2].audio = Some(AudioPick { codec: AudioCodec::Copy, rate: None, number: 160, bits: 0 });
    let d = c.dir.join("out");
    let (out, _) = done(run(&c, &j, &opts(VideoCodec::Copy, false, AudioCodec::Aac, Container::Mkv, &d), &[]));
    let m = probe::probe(&c.t, &out).unwrap();
    let a: Vec<(&str, &str)> = m.tracks.iter().filter(|t| t.kind == Kind::Audio).map(|t| (t.codec.as_str(), t.lang.as_str())).collect();
    assert_eq!(a, vec![("aac", "jpn"), ("ac3", "eng")]);
}

#[test]
fn unselected_tracks_are_left_out_and_nothing_selected_fails() {
    let Some(c) = ctx("select", &[]) else { return };
    let src = make(&c, "src.mkv", &Spec { second_audio: true, ..Default::default() });
    let mut j = job(&c, &src);
    j.media.tracks[1].keep = false;
    j.media.tracks[3].keep = false;
    j.keep_chapters = false;
    let d = c.dir.join("out");
    let (out, _) = done(run(&c, &j, &opts(VideoCodec::Copy, false, AudioCodec::Copy, Container::Mkv, &d), &[]));
    let m = probe::probe(&c.t, &out).unwrap();
    assert_eq!(kinds(&m), vec![Kind::Video, Kind::Audio]);
    assert_eq!(m.tracks[1].title, "Commentary");
    assert_eq!(m.chapters, 0);
    for t in j.media.tracks.iter_mut() {
        t.keep = false;
    }
    assert_eq!(failed(run(&c, &j, &opts(VideoCodec::Copy, false, AudioCodec::Copy, Container::Mkv, &d), &[])), "No track selected");
}

#[test]
fn language_and_title_are_data_not_options() {
    let Some(c) = ctx("lang", &[]) else { return };
    let src = make(&c, "src.mkv", &Spec::default());
    let mut j = job(&c, &src);
    j.media.tracks[1].lang = "--output".into();
    j.media.tracks[1].title = "--no-audio \"x\" & %PATH% \u{65e5}\u{672c}".into();
    j.media.tracks[2].lang = "zz;rm".into();
    let d = c.dir.join("out");
    let (out, _) = done(run(&c, &j, &opts(VideoCodec::Copy, false, AudioCodec::Copy, Container::Mkv, &d), &[]));
    let m = probe::probe(&c.t, &out).unwrap();
    assert_eq!(kinds(&m), vec![Kind::Video, Kind::Audio, Kind::Subtitle]);
    assert_eq!(m.tracks[1].lang, "und");
    assert_eq!(m.tracks[2].lang, "und");
    assert_eq!(m.tracks[1].title, j.media.tracks[1].title);
    let n = std::fs::read_dir(&d).unwrap().count();
    assert_eq!(n, 1, "extra files in the output folder");
}

#[test]
fn batch_name_collision_never_overwrites() {
    let Some(c) = ctx("collide", &[]) else { return };
    let src = make(&c, "clip.mkv", &Spec::default());
    let before = std::fs::read(&src).unwrap();
    let j = job(&c, &src);
    let o = opts(VideoCodec::Copy, false, AudioCodec::Copy, Container::Mkv, Path::new(""));
    let (o1, _) = done(run(&c, &j, &o, &[]));
    assert_eq!(o1, c.dir.join("clip (2).mkv"));
    let first = std::fs::read(&o1).unwrap();
    let (o2, _) = done(run(&c, &j, &o, &[]));
    assert_eq!(o2, c.dir.join("clip (3).mkv"));
    // names the queue already hands out are skipped, whatever the case
    let (o3, _) = done(run(&c, &j, &o, &[c.dir.join("CLIP (4).MKV")]));
    assert_eq!(o3, c.dir.join("clip (5).mkv"));
    assert_eq!(std::fs::read(&src).unwrap(), before);
    assert_eq!(std::fs::read(&o1).unwrap(), first);
    no_temp(&c.dir);
}

#[test]
fn place_never_replaces() {
    let c = root().join("build").join("test").join(format!("place-{}", N.fetch_add(1, Ordering::Relaxed)));
    let _ = std::fs::remove_dir_all(&c);
    std::fs::create_dir_all(&c).unwrap();
    std::fs::write(c.join("a.bin"), b"one").unwrap();
    std::fs::write(c.join("new.bin"), b"two").unwrap();
    std::fs::write(c.join("a (2).bin"), b"three").unwrap();
    let p = place(&c.join("new.bin"), &c.join("a.bin")).unwrap();
    assert_eq!(p, c.join("a (3).bin"));
    assert_eq!(std::fs::read(c.join("a.bin")).unwrap(), b"one");
    assert_eq!(std::fs::read(c.join("a (2).bin")).unwrap(), b"three");
    assert_eq!(std::fs::read(&p).unwrap(), b"two");
    assert!(!c.join("new.bin").exists());
    let _ = std::fs::remove_dir_all(&c);
}

#[test]
fn unicode_spaces_and_shell_characters_in_paths() {
    let Some(c) = ctx("t\u{eb}st \u{fc}n\u{ef} \u{65e5}\u{672c} & 100% [x] (y) ^!", &["x264", "SvtAv1", "opusenc"]) else { return };
    let src = make(&c, "\u{540d}\u{524d} & 50% a'b (1) ^.mkv", &Spec::default());
    let j = job(&c, &src);
    let out_dir = c.dir.join("\u{51fa}\u{529b} & more %TEMP% dir");
    for v in [VideoCodec::Copy, VideoCodec::X264, VideoCodec::SvtAv1] {
        let o = opts(v, true, AudioCodec::Opus, Container::Mkv, &out_dir);
        let (out, note) = done(run(&c, &j, &o, &[]));
        assert_eq!(note, "", "{v:?}");
        assert!(out.starts_with(&out_dir), "{out:?}");
        let m = probe::probe(&c.t, &out).unwrap();
        assert_eq!(kinds(&m), kinds(&j.media), "{v:?}");
        assert_eq!(m.tracks[1].codec, "opus");
        no_temp(&out_dir);
    }
    // the same with an MP4 and the output next to the source
    let (out, _) = done(run(&c, &j, &opts(VideoCodec::X264, false, AudioCodec::Copy, Container::Mp4, Path::new("")), &[]));
    assert_eq!(out.parent().unwrap(), c.dir);
    assert_eq!(probe::probe(&c.t, &out).unwrap().tracks[0].codec, "h264");
}

#[test]
fn numbered_dvd_parts_are_not_joined() {
    // mkvmerge reads VTS_01_2.VOB too when it is given VTS_01_1.VOB, unless the name starts with "="
    let Some(c) = ctx("numbered", &[]) else { return };
    let a = c.dir.join("VTS_01_1.VOB");
    ff(&c.t, &[&"-f", &"lavfi", &"-i", &"testsrc2=size=320x240:rate=25:duration=1", &"-f", &"lavfi", &"-i", &"sine=d=1", &"-c:v", &"mpeg2video", &"-c:a", &"ac3", &"-f", &"vob", &a]);
    std::fs::copy(&a, c.dir.join("VTS_01_2.VOB")).unwrap();
    let j = job(&c, &a);
    let d = c.dir.join("out");
    let (out, _) = done(run(&c, &j, &opts(VideoCodec::Copy, false, AudioCodec::Copy, Container::Mkv, &d), &[]));
    assert_eq!(frames_of(&c, &out), 25, "the second part was appended");
}

#[test]
fn place_handles_paths_over_260_characters() {
    let c = root().join("build").join("test").join(format!("longpath-{}", N.fetch_add(1, Ordering::Relaxed)));
    let _ = std::fs::remove_dir_all(&c);
    std::fs::create_dir_all(&c).unwrap();
    let mut deep = c.clone();
    while deep.to_string_lossy().len() < 280 {
        deep.push("a-rather-long-folder-name");
    }
    std::fs::create_dir_all(&deep).unwrap();
    std::fs::write(c.join("new.bin"), b"two").unwrap();
    let want = deep.join("out.bin");
    assert!(want.to_string_lossy().len() > 260);
    let p = place(&c.join("new.bin"), &want).unwrap();
    assert_eq!(p, want);
    assert_eq!(std::fs::read(&p).unwrap(), b"two");
    assert!(!c.join("new.bin").exists());
    let _ = std::fs::remove_dir_all(&c);
}
