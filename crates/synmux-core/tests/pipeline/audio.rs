use std::ffi::OsStr;
use std::path::{Path, PathBuf};

use synmux_core::media::model::*;
use synmux_core::media::probe;

use crate::support::*;

fn audio_case(name: &str, a: AudioCodec, channels: u32, cont: Container) {
    let (need, codec): (&[&str], &str) = match a {
        AudioCodec::Opus => (&["opusenc"], "opus"),
        AudioCodec::Aac => (&["qaac"], "aac"),
        AudioCodec::Flac => (&[], "flac"),
        AudioCodec::Copy => (&[], "ac3"),
    };
    let Some(c) = ctx(name, need) else { return };
    let src = make(&c, "src.mkv", &Spec { channels, acodec: "ac3", ..Default::default() });
    let j = job(&c, &src);
    let out_dir = c.dir.join("out");
    let ext = if cont == Container::Mp4 { "mp4" } else { "mkv" };
    let (out, note) = done(run(&c, &j, &opts(VideoCodec::Copy, false, a, cont, &out_dir), &[]));
    assert_eq!(out, out_dir.join(format!("src.{ext}")));
    assert_eq!(note, "");
    let m = probe::probe(&c.t, &out).unwrap();
    let t = &m.tracks[1];
    assert_eq!(t.kind, Kind::Audio);
    assert_eq!(t.codec, codec);
    assert_eq!(t.channels, if channels == 6 { 6 } else { channels }, "channels");
    assert_eq!(t.lang, "jpn");
    assert_eq!(t.title, "Main audio");
    // the bitrate scaled with the layout, within the encoder's range
    let o = onset(&c, &out);
    assert!((o - BEEP_AT).abs() < 0.005, "beep at {o}");
    no_temp(&out_dir);
}

#[test]
fn opus_stereo() {
    audio_case("opus_stereo", AudioCodec::Opus, 2, Container::Mkv);
}

#[test]
fn opus_51() {
    audio_case("opus_51", AudioCodec::Opus, 6, Container::Mkv);
}

#[test]
fn aac_stereo() {
    audio_case("aac_stereo", AudioCodec::Aac, 2, Container::Mkv);
}

#[test]
fn aac_51() {
    audio_case("aac_51", AudioCodec::Aac, 6, Container::Mkv);
}

#[test]
fn aac_without_apples_files_is_said_and_any_other_answer_goes_on() {
    let Some(mut c) = ctx("aac_files", &["opusenc", "qaac"]) else { return };
    let src = make(&c, "src.mkv", &Spec { acodec: "ac3", subs: false, ..Default::default() });
    let j = job(&c, &src);
    let o = opts(VideoCodec::Copy, false, AudioCodec::Aac, Container::Mkv, &c.dir.join("out"));
    let alone = c.dir.join("qaac64.exe");
    // the real qaac with no QTfiles64 beside it
    std::fs::copy(&c.t.qaac, &alone).unwrap();
    // in the same Wine: Synmux's own, if there is one, is beside QTfiles64
    #[cfg(target_os = "linux")]
    for e in std::fs::read_dir(synmux_core::tools::apple_dir(&c.t.qaac).parent().unwrap()).unwrap().flatten() {
        if e.file_name().to_string_lossy().starts_with("wine-") {
            std::os::unix::fs::symlink(e.path(), c.dir.join(e.file_name())).unwrap();
        }
    }
    c.t.qaac = alone.clone();
    assert_eq!(failed(run(&c, &j, &o, &[])), "qaac needs Apple's files: see Settings");
    // a program that answers --check in another way: the job runs it
    std::fs::copy(&c.t.opusenc, &alone).unwrap();
    let why = failed(run(&c, &j, &o, &[]));
    assert!(!why.contains("Apple"), "{why}");
}

#[test]
fn opus_in_mp4_and_mono() {
    audio_case("opus_mp4", AudioCodec::Opus, 1, Container::Mp4);
}

#[test]
fn audio_already_in_target_codec_is_copied() {
    let Some(c) = ctx("audio_copy", &["opusenc"]) else { return };
    let src = make(&c, "src.mkv", &Spec::default());
    let mut j = job(&c, &src);
    j.media.tracks[1].codec = "aac".into();
    let out_dir = c.dir.join("out");
    let o = opts(VideoCodec::Copy, false, AudioCodec::Aac, Container::Mkv, &out_dir);
    // qaac need not exist: nothing is re-encoded
    let (out, _) = done(run(&c, &j, &o, &[]));
    let a = std::fs::read(&out).unwrap();
    assert!(!a.is_empty());
    assert_eq!(probe::probe(&c.t, &out).unwrap().tracks[1].codec, "aac");
}

#[test]
fn flac_51() {
    audio_case("flac_51", AudioCodec::Flac, 6, Container::Mkv);
}

#[test]
fn flac_in_mp4() {
    audio_case("flac_mp4", AudioCodec::Flac, 2, Container::Mp4);
}

/// The video of `from` as it is, its audio written again with `args`.
fn with_audio(c: &Ctx, from: &Path, name: &str, args: &[&str]) -> PathBuf {
    let out = c.dir.join(name);
    let mut a: Vec<&dyn AsRef<OsStr>> = vec![&"-i", &from, &"-map", &"0:v", &"-map", &"0:a", &"-c:v", &"copy"];
    a.extend(args.iter().map(|s| s as &dyn AsRef<OsStr>));
    a.push(&out);
    ff(&c.t, &a);
    out
}

#[test]
fn flac_from_pcm_and_flac_keeps_samples_and_depth() {
    let Some(c) = ctx("flac_exact", &[]) else { return };
    let base = make(&c, "base.mkv", &Spec { subs: false, ..Default::default() });
    let sources: [(&str, &[&str], bool); 4] = [
        ("pcm16", &["-c:a", "pcm_s16le"], false),
        ("pcm24", &["-c:a", "pcm_s24le"], true),
        ("flac16", &["-c:a", "flac", "-sample_fmt", "s16"], false),
        ("flac24", &["-c:a", "flac", "-sample_fmt", "s32"], true),
    ];
    let md5 = ["-c:a", "pcm_s24le", "-f", "md5"];
    for (name, args, deep) in sources {
        let src = with_audio(&c, &base, &format!("{name}.mkv"), args);
        let d = c.dir.join(format!("out-{name}"));
        let (out, _) = done(run(&c, &job(&c, &src), &opts(VideoCodec::Copy, false, AudioCodec::Flac, Container::Mkv, &d), &[]));
        assert_eq!(probe::probe(&c.t, &out).unwrap().tracks[1].codec, "flac", "{name}");
        assert_eq!(audio_bytes(&c, &out, &md5), audio_bytes(&c, &src, &md5), "{name}");
        assert_eq!(ff_text(&c.t, &out).contains("(24 bit)"), deep, "{name}");
        no_temp(&d);
    }
}

#[test]
fn flac_in_16_and_24_bits_and_at_each_level() {
    let Some(c) = ctx("flac_options", &[]) else { return };
    let base = make(&c, "base.mkv", &Spec { subs: false, ..Default::default() });
    let md5 = ["-c:a", "pcm_s24le", "-f", "md5"];
    // a FLAC that is deep enough is encoded again, one that is not is copied
    for (name, args) in [
        ("pcm24", &["-c:a", "pcm_s24le"][..]),
        ("flac24", &["-c:a", "flac", "-sample_fmt", "s32"]),
        ("pcm16", &["-c:a", "pcm_s16le"]),
        ("flac16", &["-c:a", "flac", "-sample_fmt", "s16"]),
    ] {
        let src = with_audio(&c, &base, &format!("{name}.mkv"), args);
        let mut o = opts(VideoCodec::Copy, false, AudioCodec::Flac, Container::Mkv, &c.dir.join(format!("out-{name}")));
        // the sources have another level, which alone is no reason to encode again
        (o.flac_bits, o.flac_level) = (16, 10);
        let (out, _) = done(run(&c, &job(&c, &src), &o, &[]));
        assert!(probe::probe(&c.t, &out).unwrap().tracks[1].bits16, "{name}");
        let packets = ["-c:a", "copy", "-f", "md5"];
        assert_eq!(audio_bytes(&c, &out, &packets) == audio_bytes(&c, &src, &packets), name == "flac16", "{name}");
        assert_eq!(audio_bytes(&c, &out, &md5) == audio_bytes(&c, &src, &md5), name.ends_with("16"), "{name}");
        // in 24 bits only the 16-bit FLAC changes, and no sound is lost
        (o.flac_bits, o.out_dir) = (24, c.dir.join(format!("out24-{name}")).display().to_string());
        let (out, _) = done(run(&c, &job(&c, &src), &o, &[]));
        assert!(ff_text(&c.t, &out).contains("(24 bit)"), "{name}");
        assert_eq!(audio_bytes(&c, &out, &packets) == audio_bytes(&c, &src, &packets), name == "flac24", "{name}");
        assert_eq!(audio_bytes(&c, &out, &md5), audio_bytes(&c, &src, &md5), "{name}");
    }
    let src = with_audio(&c, &base, "levels.mkv", &["-c:a", "pcm_s24le"]);
    let sizes = FLAC_LEVELS.map(|level| {
        let mut o = opts(VideoCodec::Copy, false, AudioCodec::Flac, Container::Mkv, &c.dir.join(format!("out-{level}")));
        o.flac_level = level;
        let (out, _) = done(run(&c, &job(&c, &src), &o, &[]));
        assert_eq!(audio_bytes(&c, &out, &md5), audio_bytes(&c, &src, &md5), "level {level}");
        std::fs::metadata(out).unwrap().len()
    });
    assert!(sizes[0] > sizes[1] && sizes[1] >= sizes[2], "{sizes:?}");
}

#[test]
fn flac_from_a_layout_flac_does_not_know() {
    let Some(c) = ctx("flac_layout", &[]) else { return };
    let base = make(&c, "base.mkv", &Spec { subs: false, ..Default::default() });
    let src = with_audio(&c, &base, "src.mkv", &["-af", "aformat=channel_layouts=2.1", "-c:a", "pcm_s16le"]);
    // an MKV keeps the three channels; an MP4 would call them something else, so they are mixed to a layout it knows
    for (container, same) in [(Container::Mkv, true), (Container::Mp4, false)] {
        let d = c.dir.join(format!("out-{container:?}"));
        let (out, note) = done(run(&c, &job(&c, &src), &opts(VideoCodec::Copy, false, AudioCodec::Flac, container, &d), &[]));
        assert_eq!(note, "", "{container:?}");
        assert_eq!(ff_text(&c.t, &out).contains(", 2.1,"), same, "{container:?}");
        assert!(same || !ff_text(&c.t, &out).contains(", 3.0,"));
    }
}

#[test]
fn a_track_that_changes_its_channels_midway_stays_in_sync() {
    let Some(c) = ctx("layout_change", &["opusenc"]) else { return };
    // a beep in each half: the second one tells whether the sound after the change is on time
    let beeps = "aevalsrc='0.5*sin(2*PI*1000*t)*between(mod(t,2),0.5,0.7)':s=48000:d=4";
    // the length and the places of the beeps, in seconds
    let heard = |file: &Path| {
        let pcm = audio_bytes(&c, file, &["-af", "pan=mono|c0=FL+FC", "-ar", "48000", "-f", "f32le"]);
        let v: Vec<f32> = pcm.chunks_exact(4).map(|b| f32::from_le_bytes([b[0], b[1], b[2], b[3]]).abs()).collect();
        let beep = |from: usize| from + v[from..].iter().position(|s| *s > 0.1).unwrap();
        [v.len(), beep(0), beep(96000)].map(|n| n as f64 / 48000.0)
    };
    for (first, second) in [("stereo", "5.1"), ("5.1", "stereo")] {
        let half = |name: &str, layout: &str, from: &str| {
            let p = c.dir.join(name);
            let af = format!("aformat=channel_layouts={layout}");
            let a: [&dyn AsRef<OsStr>; 11] = [&"-f", &"lavfi", &"-ss", &from, &"-t", &"2.016", &"-i", &beeps, &"-af", &af, &"-c:a"];
            let mut a = a.to_vec();
            a.extend([&"ac3" as &dyn AsRef<OsStr>, &"-f", &"ac3", &p]);
            ff(&c.t, &a);
            std::fs::read(&p).unwrap()
        };
        let mut raw = half("a.ac3", first, "0");
        raw.extend(half("b.ac3", second, "2.016"));
        let joined = c.dir.join("joined.ac3");
        std::fs::write(&joined, raw).unwrap();
        let src = c.dir.join(format!("src-{first}.mkv"));
        ff(&c.t, &[&"-i", &joined, &"-f", &"lavfi", &"-i", &"testsrc=s=64x64:d=4", &"-map", &"1", &"-map", &"0", &"-c:a", &"copy", &src]);
        for (a, volume) in [(AudioCodec::Opus, Volume::Original), (AudioCodec::Flac, Volume::Normalize)] {
            let d = c.dir.join(format!("out-{first}-{a:?}"));
            let mut o = opts(VideoCodec::Copy, false, a, Container::Mkv, &d);
            o.volume = volume;
            let (out, note) = done(run(&c, &job(&c, &src), &o, &[]));
            assert_eq!(note, "", "{first} {a:?}");
            let (is, was) = (heard(&out), heard(&src));
            assert!(is.iter().zip(&was).all(|(a, b)| (a - b).abs() < 0.005), "{first} {a:?}: {is:?}, in the source {was:?}");
        }
    }
}

#[test]
fn an_audio_track_without_sound_is_named_as_the_problem() {
    let Some(c) = ctx("no_sound", &["opusenc"]) else { return };
    let src = c.dir.join("src.mkv");
    ff(&c.t, &[&"-f", &"lavfi", &"-i", &"testsrc=s=64x64:d=1", &"-f", &"lavfi", &"-i", &"sine=d=1", &"-map", &"0", &"-map", &"1", &"-c:a", &"pcm_s16le", &"-bsf:a", &"noise=drop=1", &src]);
    for a in [AudioCodec::Opus, AudioCodec::Flac] {
        let o = opts(VideoCodec::Copy, false, a, Container::Mkv, &c.dir.join("out"));
        let end = failed(run(&c, &job(&c, &src), &o, &[]));
        assert!(end.contains("No sound could be read"), "{a:?}: {end}");
    }
}

#[test]
fn surround_is_mixed_down_to_stereo() {
    let Some(c) = ctx("downmix", &["opusenc"]) else { return };
    let src = make(&c, "src.mkv", &Spec { channels: 6, acodec: "ac3", subs: false, ..Default::default() });
    let j = job(&c, &src);
    for a in [AudioCodec::Opus, AudioCodec::Flac] {
        let d = c.dir.join(format!("out-{a:?}"));
        let mut o = opts(VideoCodec::Copy, false, a, Container::Mkv, &d);
        o.stereo = true;
        let (out, _) = done(run(&c, &j, &o, &[]));
        assert_eq!(probe::probe(&c.t, &out).unwrap().tracks[1].channels, 2, "{a:?}");
        let at = onset(&c, &out);
        assert!((at - BEEP_AT).abs() < 0.005, "{a:?}: beep at {at}");
    }
}

#[test]
fn normalize_and_gain_keep_the_peak_under_full_scale() {
    let Some(c) = ctx("volume", &[]) else { return };
    let base = make(&c, "base.mkv", &Spec { subs: false, ..Default::default() });
    for (name, source, volume) in [("quiet", "volume=-20dB", Volume::Normalize), ("loud", "anull", Volume::Gain(12))] {
        let src = with_audio(&c, &base, &format!("{name}.mkv"), &["-af", source, "-c:a", "pcm_s16le"]);
        let d = c.dir.join(format!("out-{name}"));
        let mut o = opts(VideoCodec::Copy, false, AudioCodec::Flac, Container::Mkv, &d);
        o.volume = volume;
        let (out, _) = done(run(&c, &job(&c, &src), &o, &[]));
        let p = peak(&c, &out);
        if volume == Volume::Normalize {
            assert!((p + 1.0).abs() < 0.2, "{name}: peak {p}");
        } else {
            assert!(p <= -0.9, "{name}: peak {p}");
        }
        let at = onset(&c, &out);
        assert!((at - BEEP_AT).abs() < 0.005, "{name}: beep at {at}");
        no_temp(&d);
    }
}

#[test]
fn a_track_in_the_target_codec_is_encoded_again_only_to_change_its_volume() {
    let Some(c) = ctx("target_gain", &["qaac"]) else { return };
    let src = make(&c, "src.mkv", &Spec { subs: false, ..Default::default() });
    let j = job(&c, &src);
    let packets = ["-c", "copy", "-f", "md5"];
    let want = audio_bytes(&c, &src, &packets);
    for (name, a, volume, copied) in [
        ("plain", AudioCodec::Aac, Volume::Original, true),
        ("gain", AudioCodec::Aac, Volume::Gain(-6), false),
        ("copy", AudioCodec::Copy, Volume::Gain(-6), true),
    ] {
        let d = c.dir.join(format!("out-{name}"));
        let mut o = opts(VideoCodec::Copy, false, a, Container::Mkv, &d);
        o.volume = volume;
        let (out, _) = done(run(&c, &j, &o, &[]));
        assert_eq!(audio_bytes(&c, &out, &packets) == want, copied, "{name}");
    }
}

#[test]
fn rate_modes_and_extra_arguments_reach_the_encoders() {
    let Some(c) = ctx("rate_modes", &["opusenc", "qaac"]) else { return };
    let src = make(&c, "src.mkv", &Spec { acodec: "ac3", subs: false, ..Default::default() });
    let j = job(&c, &src);
    for (name, a, rate, extra) in [
        ("aac-vbr", AudioCodec::Aac, RateMode::Vbr, ""),
        ("aac-own-mode", AudioCodec::Aac, RateMode::Cvbr, "-V 91"),
        ("opus-cbr", AudioCodec::Opus, RateMode::Cbr, "--framesize 40"),
    ] {
        let d = c.dir.join(format!("out-{name}"));
        let mut o = opts(VideoCodec::Copy, false, a, Container::Mkv, &d);
        (o.aac_rate, o.opus_rate) = (rate, rate);
        (o.qaac_extra, o.opus_extra) = (extra.into(), extra.into());
        let (out, _) = done(run(&c, &j, &o, &[]));
        let at = onset(&c, &out);
        assert!((at - BEEP_AT).abs() < 0.005, "{name}: beep at {at}");
    }
    // an option neither encoder has: the job only fails if it gets there
    for a in [AudioCodec::Aac, AudioCodec::Opus] {
        let d = c.dir.join(format!("out-bad-{a:?}"));
        let mut o = opts(VideoCodec::Copy, false, a, Container::Mkv, &d);
        (o.qaac_extra, o.opus_extra) = ("--no-such-option".into(), "--no-such-option".into());
        failed(run(&c, &j, &o, &[]));
    }
}

#[test]
fn shorter_audio_track_is_not_a_damaged_source() {
    let Some(c) = ctx("short_audio", &["opusenc"]) else { return };
    // 4 s of video, 2 s of audio: the audio ends where it was meant to
    let src = make(&c, "src.mkv", &Spec { frames: 96, subs: false, ..Default::default() });
    let j = job(&c, &src);
    assert!(j.media.tracks[1].duration > 1.5 && j.media.tracks[1].duration < 2.5, "{:?}", j.media.tracks[1].duration);
    let d = c.dir.join("out");
    let (_, note) = done(run(&c, &j, &opts(VideoCodec::Copy, false, AudioCodec::Opus, Container::Mkv, &d), &[]));
    assert!(!note.contains("damaged"), "{note}");
}
