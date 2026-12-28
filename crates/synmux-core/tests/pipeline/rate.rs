use std::path::{Path, PathBuf};

use synmux_core::media::model::*;
use synmux_core::media::probe;

use crate::support::*;

const UNRESAMPLED: &str = "Copied sound was not resampled: it may click or drift at the new speed";

/// A clip at `fps`: FLAC sound with a 1 kHz beep from `beep` to 0.2 s later, a subtitle and a chapter at `beep`.
fn rate_source(c: &Ctx, name: &str, fps: u32, seconds: u32, beep: u32) -> PathBuf {
    let out = c.dir.join(name);
    let picture = format!("testsrc2=size=160x90:rate={fps}:duration={seconds}");
    let sound = format!("aevalsrc=0.8*sin(2*PI*1000*t)*between(t\\,{beep}\\,{beep}.2):s=48000:d={seconds}");
    let srt = c.dir.join("rate.srt");
    std::fs::write(&srt, format!("1\n00:00:{beep:02},000 --> 00:00:{:02},000\nHello\n", beep + 1)).unwrap();
    let meta = c.dir.join("rate.txt");
    let chapter = |a: u32, b: u32, t: &str| format!("[CHAPTER]\nTIMEBASE=1/1000\nSTART={a}000\nEND={b}000\ntitle={t}\n");
    std::fs::write(&meta, format!(";FFMETADATA1\n{}{}", chapter(0, beep, "One"), chapter(beep, seconds, "Two"))).unwrap();
    ff(&c.t, &[&"-f", &"lavfi", &"-i", &picture, &"-f", &"lavfi", &"-i", &sound, &"-i", &srt, &"-i", &meta, &"-map", &"0", &"-map", &"1", &"-map", &"2", &"-map_chapters", &"3", &"-c:v", &"libx264", &"-preset", &"veryfast", &"-pix_fmt", &"yuv420p", &"-bf", &"3", &"-c:a", &"flac", &"-c:s", &"srt", &out]);
    out
}

fn rate_opts(v: VideoCodec, a: AudioCodec, cont: Container, out: &Path, rate: Rate, to: (u32, u32)) -> Options {
    let mut o = opts(v, false, a, cont, out);
    (o.rate, o.rate_to) = (rate, to);
    o
}

fn default_duration(c: &Ctx, p: &Path) -> u64 {
    let o = synmux_core::tools::command(&c.t.mkvmerge).arg("-J").arg(p).output().unwrap();
    let j: serde_json::Value = serde_json::from_slice(&o.stdout).unwrap();
    j["tracks"][0]["properties"]["default_duration"].as_u64().unwrap()
}

/// The pitch of the sound in the 0.1 s from just after `at`.
fn pitch(c: &Ctx, p: &Path, at: f64) -> f64 {
    let all = samples(c, p, "0:a:0");
    let from = ((at + 0.02) * 48000.0) as usize;
    let rises = all[from..from + 4800].windows(2).filter(|w| w[0] < 0.0 && w[1] >= 0.0).count();
    rises as f64 * 10.0
}

fn seconds_of(time: &str) -> f64 {
    time.replace(',', ".").split(':').fold(0.0, |s, p| s * 60.0 + p.parse::<f64>().unwrap())
}

/// The second chapter's start.
fn second_chapter(c: &Ctx, p: &Path) -> f64 {
    chapters_of(c, p)[2].split('-').next().unwrap().parse().unwrap()
}

#[test]
fn rate_convert_repeats_or_drops_pictures() {
    let Some(c) = ctx("rate_convert", &["x264"]) else { return };
    for (from, sent) in [(25, 100), (60, 240)] {
        let src = rate_source(&c, &format!("{from}.mkv"), from, 4, 2);
        let d = c.dir.join("out");
        let j = job(&c, &src);
        let (out, note) = done(run(&c, &j, &rate_opts(VideoCodec::X264, AudioCodec::Copy, Container::Mkv, &d, Rate::Convert, (30, 1)), &[]));
        eprintln!("note: {note}");
        assert_eq!(frames_of(&c, &src), sent);
        assert_eq!(frames_of(&c, &out), 120);
        assert_eq!(video_of(&c, &out).fps, Some((30, 1)));
        let m = probe::probe(&c.t, &out).unwrap();
        assert!((m.duration - j.media.duration).abs() < 1.0 / 30.0, "duration {} vs {}", m.duration, j.media.duration);
        assert_eq!(samples(&c, &out, "0:a:0"), samples(&c, &src, "0:a:0"));
        no_temp(&d);
    }
}

#[test]
fn rate_convert_with_a_trim_that_ends_just_before_the_end() {
    let Some(c) = ctx("rate_trim_end", &["x264"]) else { return };
    let src = rate_source(&c, "src.mkv", 25, 12, 6);
    // 8.98 s
    for (to, pictures) in [((60, 1), 539), ((24000, 1001), 215)] {
        let d = c.dir.join(format!("out-{pictures}"));
        let (out, _) = done(run(&c, &trimmed(&c, &src, 3.0, 11.98), &rate_opts(VideoCodec::X264, AudioCodec::Flac, Container::Mkv, &d, Rate::Convert, to), &[]));
        assert_eq!(frames_of(&c, &out), pictures);
        assert_eq!(video_of(&c, &out).fps, Some(to));
        // the file's own length is the sound's, which ends on a whole FLAC block
        let got = timed_pictures(&c, &out, AS_IS).last().unwrap().0 + to.1 as f64 / to.0 as f64;
        let length = pictures as f64 * to.1 as f64 / to.0 as f64;
        assert!((got - length).abs() < 0.002, "length {got} instead of {length}");
        no_temp(&d);
    }
}

#[test]
fn rate_convert_with_a_script_and_a_trim() {
    let Some(c) = filter_ctx("rate_script_trim") else { return };
    let src = filter_clip(&c, "testsrc2=size=320x180:rate=25:duration=10", &["-g", "48", "-bf", "3"]);
    let mut o = trim_opts(AudioCodec::Copy, Container::Mkv, &c.dir.join("whole"));
    (o.rate, o.rate_to) = (Rate::Convert, (60, 1));
    o.filters = own_script(&c, "own.vpy", "clip.set_output()\n");
    let (whole, _) = done(run(&c, &job(&c, &src), &o, &[]));
    let o = Options { out_dir: c.dir.join("part").to_string_lossy().into_owned(), ..o };
    let (part, _) = done(run(&c, &trimmed(&c, &src, 3.0, 8.0), &o, &[]));
    assert_eq!((frames_of(&c, &whole), frames_of(&c, &part)), (600, 300));
    assert!((probe::probe(&c.t, &part).unwrap().duration - 5.0).abs() < 0.005);
    // the script's pictures from number 180, at the new rate
    let (whole, part) = (timed_pictures(&c, &whole, AS_IS), timed_pictures(&c, &part, AS_IS));
    let wrong = part.iter().zip(&whole[180..]).filter(|(a, b)| a.1 != b.1).count();
    assert_eq!(wrong, 0);
}

#[test]
fn rate_convert_declines_chunks() {
    let Some(c) = ctx("rate_chunks", &["x264"]) else { return };
    let src = rate_source(&c, "src.mkv", 25, 40, 2);
    let d = c.dir.join("out");
    let (out, note) = done(run(&c, &job(&c, &src), &rate_opts(VideoCodec::X264, AudioCodec::Copy, Container::Mkv, &d, Rate::Convert, (30, 1)), &[]));
    assert!(note.contains("Encoded in one piece (the frame rate is converted)"), "not declined (little free memory?): {note}");
    assert_eq!(frames_of(&c, &out), 1200);
    no_temp(&d);
}

#[test]
fn rate_speed_stretches_everything() {
    let Some(c) = ctx("rate_speed", &["x264"]) else { return };
    let src = rate_source(&c, "src.mkv", 25, 20, 15);
    let r = 25.0 * 1001.0 / 24000.0;
    let j = job(&c, &src);
    for keeps in [false, true] {
        let d = c.dir.join(format!("out-{keeps}"));
        let mut o = rate_opts(VideoCodec::X264, AudioCodec::Flac, Container::Mkv, &d, Rate::Speed, (24000, 1001));
        o.rate_pitch = keeps;
        let (out, note) = done(run(&c, &j, &o, &[]));
        assert_eq!(note, "");
        assert_eq!(frames_of(&c, &out), 500);
        assert_eq!(default_duration(&c, &out), 41708333);
        let length = probe::probe(&c.t, &out).unwrap().duration;
        let sound = samples(&c, &out, "0:a:0").len() as f64 / 48000.0;
        let (beep, sub, chapter, hz) = (onset(&c, &out), seconds_of(&cues(&c, &out, 2)[0].0), second_chapter(&c, &out), pitch(&c, &out, onset(&c, &out)));
        eprintln!("SPEED keeps={keeps} pictures=500 length={length:.3} sound={sound:.3} beep={beep:.4} subtitle={sub:.3} chapter={chapter:.3} expected={:.4} length_expected={:.3} pitch={hz}", 15.0 * r, 20.0 * r);
        assert!((length - 20.0 * r).abs() < 0.05 && (sound - 20.0 * r).abs() < 0.05, "length {length}, sound {sound}");
        for (what, got) in [("beep", beep), ("subtitle", sub), ("chapter", chapter)] {
            assert!((got - 15.0 * r).abs() < 0.02, "{what} at {got}");
        }
        let want = if keeps { 1000.0 } else { 1000.0 / r };
        assert!((hz - want).abs() <= 15.0, "pitch {hz} instead of {want}");
        no_temp(&d);
    }
}

#[test]
fn rate_speed_copied_keeps_packets_and_metadata() {
    let Some(c) = ctx("rate_copied", &["x264"]) else { return };
    let base = rate_source(&c, "base.mkv", 25, 8, 5);
    let text = |name: &str, body: &str| {
        let p = c.dir.join(name);
        std::fs::write(&p, body).unwrap();
        p.to_string_lossy().into_owned()
    };
    let tags = text("tags.xml", "<?xml version=\"1.0\"?><Tags><Tag><Simple><Name>MARK</Name><String>track</String></Simple></Tag></Tags>");
    let global = text("global.xml", "<?xml version=\"1.0\"?><Tags><Tag><Targets/><Simple><Name>WHOLE</Name><String>file</String></Simple></Tag></Tags>");
    let note_file = text("note.txt", "attached");
    let src = muxed(&c, "src.mkv", &[&"--global-tags", &global, &"--attachment-mime-type", &"text/plain", &"--attach-file", &note_file, &"--tags", &format!("1:{tags}"), &"--language", &"1:por", &"--track-name", &"1:Sound", &"--default-track-flag", &"1:0", &"--language", &"2:eng", &"--track-name", &"2:Words", &"--forced-display-flag", &"2:1", &base]);
    let j = job(&c, &src);
    let d = c.dir.join("out");
    let (out, note) = done(run(&c, &j, &rate_opts(VideoCodec::Copy, AudioCodec::Copy, Container::Mkv, &d, Rate::Speed, (24000, 1001)), &[]));
    assert_eq!(note, UNRESAMPLED);
    let r = 25.0 * 1001.0 / 24000.0;
    let (from, got) = (timed_pictures(&c, &src, AS_IS), timed_pictures(&c, &out, AS_IS));
    assert_eq!(got.len(), from.len());
    for (a, b) in from.iter().zip(&got) {
        assert!(a.1 == b.1 && (a.0 * r - b.0).abs() < 0.002, "picture at {} instead of {}", b.0, a.0 * r);
    }
    assert_eq!(default_duration(&c, &out), 41708333);
    assert!((seconds_of(&cues(&c, &out, 2)[0].0) - 5.0 * r).abs() < 0.02);
    assert!((second_chapter(&c, &out) - 5.0 * r).abs() < 0.02);
    assert!((onset(&c, &out) - 5.0 * r).abs() < 0.11, "beep at {}", onset(&c, &out));
    let m = probe::probe(&c.t, &out).unwrap();
    let told = |m: &Media| m.tracks.iter().map(|t| (t.kind, t.codec.clone(), t.lang.clone(), t.title.clone(), t.default, t.forced)).collect::<Vec<_>>();
    assert_eq!(told(&m), told(&j.media));
    assert_eq!((m.attachments, m.chapters), (1, 2));
    let names = |p: &Path| chapters_of(&c, p).iter().map(|x| x.split_once(' ').map_or("", |x| x.1).to_string()).collect::<Vec<_>>();
    assert_eq!(names(&out), names(&src));
    let xml = c.dir.join("back.xml");
    tool(&c.t.mkvextract, &c.dir, &[&out.to_string_lossy(), "tags", &xml.to_string_lossy()]);
    let xml = std::fs::read_to_string(xml).unwrap();
    assert!(xml.contains("<Name>MARK</Name>") && xml.contains("<Name>WHOLE</Name>"), "{xml}");
    no_temp(&d);
}

#[test]
fn rate_speed_with_trim_burn_and_mp4() {
    let Some(c) = ctx("rate_mixed", &["x264"]) else { return };
    let src = rate_source(&c, "src.mkv", 25, 12, 6);
    let r = 25.0 * 1001.0 / 24000.0;
    let check = |out: &Path, pictures: u64, beep: f64, length: f64| {
        assert_eq!(frames_of(&c, out), pictures);
        assert_eq!(video_of(&c, out).fps, Some((24000, 1001)));
        assert!((onset(&c, out) - beep * r).abs() < 0.02, "beep at {} instead of {}", onset(&c, out), beep * r);
        let got = probe::probe(&c.t, out).unwrap().duration;
        assert!((got - length * r).abs() < 0.06, "length {got} instead of {}", length * r);
    };
    let o = |cont, d: &Path| rate_opts(VideoCodec::X264, AudioCodec::Flac, cont, d, Rate::Speed, (24000, 1001));

    let d = c.dir.join("trim");
    let (out, note) = done(run(&c, &trimmed(&c, &src, 3.0, 9.0), &o(Container::Mkv, &d), &[]));
    assert_eq!(note, "");
    check(&out, 150, 3.0, 6.0);
    assert!((second_chapter(&c, &out) - 3.0 * r).abs() < 0.02);
    assert!((seconds_of(&cues(&c, &out, 2)[0].0) - 3.0 * r).abs() < 0.02);

    let d = c.dir.join("burn");
    let (out, note) = done(run(&c, &burning(job(&c, &src)), &o(Container::Mkv, &d), &[]));
    eprintln!("burn note: {note}");
    check(&out, 300, 6.0, 12.0);
    assert_eq!(kinds(&probe::probe(&c.t, &out).unwrap()), [Kind::Video, Kind::Audio]);

    let d = c.dir.join("mp4");
    let (out, note) = done(run(&c, &job(&c, &src), &o(Container::Mp4, &d), &[]));
    assert_eq!(note, "");
    check(&out, 300, 6.0, 12.0);
    no_temp(&d);
}

#[test]
fn rate_and_inverse_telecine() {
    let Some(c) = filter_ctx("rate_ivtc") else { return };
    let graph = "testsrc2=size=320x240:rate=24000/1001,telecine=pattern=23";
    let src = c.dir.join("src.mkv");
    ff(&c.t, &[&"-f", &"lavfi", &"-i", &graph, &"-f", &"lavfi", &"-i", &"sine=duration=2.002", &"-c:v", &"libx264", &"-preset", &"ultrafast", &"-crf", &"12", &"-pix_fmt", &"yuv420p", &"-flags", &"+ilme+ildct", &"-x264-params", &"tff=1", &"-frames:v", &"60", &"-c:a", &"flac", &src]);
    let j = job(&c, &src);
    let run_with = |name: &str, rate| {
        let d = c.dir.join(name);
        let mut o = rate_opts(VideoCodec::X264, AudioCodec::Flac, Container::Mkv, &d, rate, (25, 1));
        o.filters.deint = Deint::Ivtc;
        done(run(&c, &j, &o, &[]))
    };
    let (out, note) = run_with("convert", Rate::Convert);
    assert_eq!(note, "Frame rate not converted: inverse telecine sets it");
    assert_eq!((frames_of(&c, &out), video_of(&c, &out).fps), (48, Some((24000, 1001))));
    let (out, note) = run_with("speed", Rate::Speed);
    assert_eq!(note, "");
    assert_eq!((frames_of(&c, &out), default_duration(&c, &out)), (48, 40_000_000));
    let sound = samples(&c, &out, "0:a:0").len() as f64 / 48000.0;
    assert!((sound - 2.002 * 24000.0 / 1001.0 / 25.0).abs() < 0.01, "sound of {sound} s");
}

#[test]
fn rate_without_video_or_known_rate() {
    let Some(c) = ctx("rate_none", &["x264"]) else { return };
    let src = rate_source(&c, "src.mkv", 25, 4, 2);
    let d = c.dir.join("out");
    let speed = rate_opts(VideoCodec::Copy, AudioCodec::Flac, Container::Mkv, &d, Rate::Speed, (30, 1));

    let mut j = job(&c, &src);
    j.media.tracks[0].video.as_mut().unwrap().fps = None;
    assert_eq!(failed(run(&c, &j, &speed, &[])), "Change speed: the video's frame rate is unknown");
    no_temp(&d);

    j.media.tracks[0].keep = false;
    let (out, note) = done(run(&c, &j, &speed, &[]));
    assert_eq!(note, "Speed not changed: no video track is kept");
    assert_eq!(samples(&c, &out, "0:a:0"), samples(&c, &src, "0:a:0"));

    let convert = rate_opts(VideoCodec::Copy, AudioCodec::Copy, Container::Mkv, &d, Rate::Convert, (30, 1));
    let (out, note) = done(run(&c, &job(&c, &src), &convert, &[]));
    assert_eq!(note, "Frame rate not converted: the video is copied");
    assert_eq!((frames_of(&c, &out), video_of(&c, &out).fps), (100, Some((25, 1))));
    no_temp(&d);
}
