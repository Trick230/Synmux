use std::ffi::OsStr;
use std::path::{Path, PathBuf};

use synmux_core::media::model::*;
use synmux_core::media::probe;
use synmux_core::convert::run::{run_job, Control};

use crate::support::*;

/// Trims with FLAC sound and holds pictures and sound against the source.
fn trim_case(c: &Ctx, src: &Path, start: f64, end: f64, cont: Container) -> String {
    let d = c.dir.join(format!("out-{start}-{end}"));
    let (out, note) = done(run(c, &trimmed(c, src, start, end), &trim_opts(AudioCodec::Flac, cont, &d), &[]));
    let at = same_pictures(c, src, &out, start, end);
    same_sound(c, src, &out, at, end);
    no_temp(&d);
    note
}

#[test]
fn trim_closed_gop() {
    let Some(c) = ctx("trim_closed", &["x264"]) else { return };
    let src = trim_source(&c, "src.mkv", 12, 5.5, 0.0, &["-g", "48"]);
    assert_eq!(trim_case(&c, &src, 3.3, 8.7, Container::Mkv), "");
}

#[test]
fn trim_open_gop() {
    let Some(c) = ctx("trim_open", &["x264"]) else { return };
    let src = trim_source(&c, "src.mkv", 12, 5.5, 0.0, &["-g", "48", "-x264-params", "open-gop=1"]);
    // just before a key picture, and on one
    for start in [3.95, 4.004] {
        assert_eq!(trim_case(&c, &src, start, 8.7, Container::Mkv), "");
    }
}

#[test]
fn trim_opus() {
    let Some(c) = ctx("trim_opus", &["x264", "opusenc"]) else { return };
    let src = trim_source(&c, "src.mkv", 12, 5.5, 0.0, &["-g", "48"]);
    let d = c.dir.join("out");
    let (out, note) = done(run(&c, &trimmed(&c, &src, 3.3, 8.7), &trim_opts(AudioCodec::Opus, Container::Mkv, &d), &[]));
    assert_eq!(note, "");
    let at = same_pictures(&c, &src, &out, 3.3, 8.7);
    let got = onset(&c, &out);
    assert!((got - (5.5 - at)).abs() < 0.005, "beep at {got} instead of {}", 5.5 - at);
    let length = samples(&c, &out, "0:a:0").len() as f64 / 48000.0;
    assert!((length - (8.7 - at)).abs() < 0.05, "sound of {length} s");
}

#[test]
fn trim_mp4_output() {
    let Some(c) = ctx("trim_mp4", &["x264"]) else { return };
    let src = trim_source(&c, "src.mp4.mkv", 12, 5.5, 0.0, &["-g", "48"]);
    assert_eq!(trim_case(&c, &src, 3.3, 8.7, Container::Mp4), "");
}

#[test]
fn trim_start_only_and_end_only() {
    let Some(c) = ctx("trim_one_side", &["x264"]) else { return };
    let src = trim_source(&c, "src.mkv", 12, 5.5, 0.0, &["-g", "48"]);
    assert_eq!(trim_case(&c, &src, 3.3, 1e9, Container::Mkv), "");
    assert_eq!(trim_case(&c, &src, 0.0, 4.0, Container::Mkv), "");
}

#[test]
fn trim_mkv_that_starts_late() {
    let Some(c) = ctx("trim_offset", &["x264"]) else { return };
    let src = trim_source(&c, "src.mkv", 12, 5.5, 0.0, &["-g", "48", "-output_ts_offset", "7"]);
    assert!(job(&c, &src).media.start > 6.0);
    assert_eq!(trim_case(&c, &src, 3.3, 8.7, Container::Mkv), "");
}

#[test]
fn trim_ts_long_gop_late_sound() {
    let Some(c) = ctx("trim_ts", &["x264"]) else { return };
    let src = trim_source(&c, "src.ts", 14, 6.0, 0.5, &["-g", "240"]);
    let d = c.dir.join("out");
    let (out, note) = done(run(&c, &trimmed(&c, &src, 3.3, 9.7), &trim_opts(AudioCodec::Flac, Container::Mkv, &d), &[]));
    assert_eq!(note, "");
    let at = same_pictures(&c, &src, &out, 3.3, 9.7);
    // a decode of the source's sound alone starts at its first AAC frame, the encoder's delay included
    let lost = 0.5 - 1024.0 / 48000.0;
    same_sound(&c, &src, &out, at - lost, 9.7 - lost);
}

#[test]
fn trim_vfr_inside_a_held_picture() {
    let Some(c) = ctx("trim_vfr", &["x264"]) else { return };
    // nothing new between 3 s and 5 s
    let src = trim_source(&c, "src.mkv", 12, 6.5, 0.0, &["-g", "48", "-vf", "select='lt(n\\,72)+gt(n\\,120)'", "-fps_mode", "vfr"]);
    let note = trim_case(&c, &src, 86.0 * 1001.0 / 24000.0, 8.7, Container::Mkv);
    assert!(note.starts_with("Frame rate converted: "), "{note}");
}

#[test]
fn trim_in_chunks() {
    let Some(c) = ctx("trim_chunks", &["x264"]) else { return };
    let gops: [&[&str]; 2] = [&["-g", "48"], &["-g", "48", "-x264-params", "open-gop=1"]];
    for (n, gop) in gops.into_iter().enumerate() {
        let src = trim_source(&c, &format!("src{n}.mkv"), 70, 30.0, 0.0, gop);
        let d = c.dir.join(format!("out{n}"));
        let mut stages: Vec<String> = Vec::new();
        let o = trim_opts(AudioCodec::Flac, Container::Mkv, &d);
        let st = run_job(&c.t, &trimmed(&c, &src, 5.3, 66.0), &o, &[], &Control::new(), &mut |s, _, _| stages.push(s));
        let (out, note) = done(st);
        assert_eq!(note, "", "{gop:?}");
        // every chunk's encoder writes its own header
        let encoders = std::fs::read(&out).unwrap().windows(11).filter(|w| *w == b"x264 - core").count();
        assert!(encoders > 1, "{encoders} encoder(s): not in chunks (little free memory?), stages {stages:?}");
        let at = same_pictures(&c, &src, &out, 5.3, 66.0);
        same_sound(&c, &src, &out, at, 66.0);
        no_temp(&d);
    }
}

#[test]
fn trim_sound_that_ends_early() {
    let Some(c) = ctx("trim_short", &["x264"]) else { return };
    let base = trim_source(&c, "base.mkv", 12, 5.5, 0.0, &["-g", "48"]);
    let src = c.dir.join("src.mkv");
    ff(&c.t, &[&"-i", &base, &"-f", &"lavfi", &"-i", &"sine=r=48000:d=6", &"-f", &"lavfi", &"-i", &"sine=r=48000:d=2", &"-map", &"0:v", &"-map", &"1", &"-map", &"2", &"-c:v", &"copy", &"-c:a", &"pcm_s16le", &src]);
    let d = c.dir.join("out");
    let (out, note) = done(run(&c, &trimmed(&c, &src, 3.0, 9.0), &trim_opts(AudioCodec::Flac, Container::Mkv, &d), &[]));
    assert_eq!(note, "Track 3 left out: it ends before the start");
    let at = same_pictures(&c, &src, &out, 3.0, 9.0);
    same_sound(&c, &src, &out, at, 9.0);
    assert_eq!(probe::probe(&c.t, &out).unwrap().tracks.len(), 2);
    // the same with the sound copied
    let d = c.dir.join("copied");
    let (out, note) = done(run(&c, &trimmed(&c, &src, 3.0, 9.0), &trim_opts(AudioCodec::Copy, Container::Mkv, &d), &[]));
    assert_eq!(note, "Track 3 left out: it ends before the start");
    assert_eq!(probe::probe(&c.t, &out).unwrap().tracks.len(), 2);
}

#[test]
fn trim_external_sound() {
    let Some(c) = ctx("trim_external", &["x264"]) else { return };
    let src = trim_source(&c, "src.mkv", 12, 5.5, 0.0, &["-g", "48", "-output_ts_offset", "7"]);
    let other = trim_source(&c, "other.mkv", 12, 7.0, 0.0, &["-g", "48"]);
    let mut j = trimmed(&c, &src, 3.3, 8.7);
    j.media.tracks[1].keep = false;
    j.media.tracks.push(probe::probe_external(&c.t, &other, "eng").unwrap());
    let d = c.dir.join("out");
    let (out, note) = done(run(&c, &j, &trim_opts(AudioCodec::Flac, Container::Mkv, &d), &[]));
    assert_eq!(note, "");
    let at = same_pictures(&c, &src, &out, 3.3, 8.7);
    same_sound(&c, &other, &out, at, 8.7);
}

#[test]
fn trim_normalize_measures_the_range_only() {
    let Some(c) = ctx("trim_normalize", &["x264"]) else { return };
    // the beep, the loud part, lies before the range
    let src = trim_source(&c, "src.mkv", 12, 1.0, 0.0, &["-g", "48"]);
    let d = c.dir.join("out");
    let mut o = trim_opts(AudioCodec::Flac, Container::Mkv, &d);
    o.volume = Volume::Normalize;
    let (out, _) = done(run(&c, &trimmed(&c, &src, 3.0, 9.0), &o, &[]));
    let p = peak(&c, &out);
    assert!((p + 1.0).abs() < 0.2, "peak {p}");
}

#[test]
fn trim_needs_a_second() {
    let Some(c) = ctx("trim_second", &["x264"]) else { return };
    let src = make(&c, "src.mkv", &Spec::default());
    let d = c.dir.join("out");
    let j = trimmed(&c, &src, 1.5, 1.8);
    assert_eq!(failed(run(&c, &j, &trim_opts(AudioCodec::Flac, Container::Mkv, &d), &[])), "Trim: keep at least 1 second");
    no_temp(&d);
}

/// A trimmed run through the filters gives the same pictures as that part of an untrimmed one.
fn trim_filtered(name: &str, rate: &str, late: &str, set: impl FnOnce(&Ctx) -> Filters, out_rate: f64, from: usize) {
    let Some(c) = filter_ctx(name) else { return };
    // film as 29.97 fps video for the inverse telecine
    let (rate, telecine) = if rate == "30000/1001" { ("24000/1001", ",fps=60000/1001,tinterlace=interleave_top") } else { (rate, "") };
    let src = filter_clip(&c, &format!("testsrc2=size=320x180:rate={rate}:duration=10{telecine}"), &["-g", "48", "-bf", "3"]);
    let src = if late.is_empty() {
        src
    } else {
        let out = c.dir.join("late.mkv");
        ff(&c.t, &[&"-itsoffset", &late, &"-i", &src, &"-c", &"copy", &out]);
        out
    };
    let o = {
        let mut o = trim_opts(AudioCodec::Copy, Container::Mkv, &c.dir.join("whole"));
        o.filters = set(&c);
        o
    };
    let (whole, _) = done(run(&c, &job(&c, &src), &o, &[]));
    let o = Options { out_dir: c.dir.join("part").to_string_lossy().into_owned(), ..o };
    let (part, _) = done(run(&c, &trimmed(&c, &src, 3.0, 8.0), &o, &[]));
    let (whole, part) = (timed_pictures(&c, &whole, AS_IS), timed_pictures(&c, &part, AS_IS));
    assert!((part.len() as f64 - 5.0 * out_rate).abs() <= 2.0, "{} pictures", part.len());
    // the first film picture can need a field of the picture before the cut
    let first = usize::from(!telecine.is_empty());
    let wrong = part.iter().zip(&whole[from..]).skip(first).filter(|(a, b)| a.1 != b.1).count();
    assert_eq!(wrong, 0, "of {} pictures from {from}", part.len());
}

#[test]
fn trim_ivtc() {
    // the picture at 3 s is number 90, a multiple of 5
    trim_filtered("trim_ivtc", "30000/1001", "", |_| Filters { deint: Deint::Ivtc, ..Default::default() }, 24000.0 / 1001.0, 72);
}

#[test]
fn trim_with_a_filter() {
    trim_filtered("trim_filter", "25", "", |_| Filters { crop: Crop::Custom, crop_px: [0, 10, 0, 10], ..Default::default() }, 25.0, 75);
}

#[test]
fn trim_with_a_script() {
    trim_filtered("trim_script", "25", "", |c| own_script(c, "own.vpy", "clip.set_output()\n"), 25.0, 75);
}

/// Pictures 14 s long and a sound of 7 s that starts 2 s late, so that its length is less than where it ends.
fn late_sound(c: &Ctx) -> (PathBuf, PathBuf) {
    let video = trim_source(c, "video.mkv", 14, 1.0, 0.0, &["-g", "48", "-an"]);
    let wav = c.dir.join("late.wav");
    ff(&c.t, &[&"-f", &"lavfi", &"-i", &"sine=r=48000:d=7", &"-c:a", &"pcm_s16le", &wav]);
    (video, wav)
}

#[test]
fn trim_ts_late_sound_stops_at_the_end() {
    let Some(c) = ctx("trim_ts_late", &["x264"]) else { return };
    let (video, wav) = late_sound(&c);
    let src = c.dir.join("src.m2ts");
    ff(&c.t, &[&"-i", &video, &"-itsoffset", &"2", &"-i", &wav, &"-c:v", &"copy", &"-c:a", &"aac", &src]);
    let d = c.dir.join("out");
    let (out, note) = done(run(&c, &trimmed(&c, &src, 3.0, 8.0), &trim_opts(AudioCodec::Flac, Container::Mkv, &d), &[]));
    assert_eq!(note, "");
    let length = length_of_sound(&c, &out);
    assert!((length - 5.0).abs() < 0.05, "sound of {length} s");
}

#[test]
fn trim_sound_whose_tag_is_only_its_length() {
    let Some(c) = ctx("trim_tag", &["x264"]) else { return };
    let (video, wav) = late_sound(&c);
    let src = c.dir.join("src.mkv");
    tool(&c.t.mkvmerge, &c.dir, &["-q", "-o", &src.to_string_lossy(), &video.to_string_lossy(), "--sync", "0:2000", &wav.to_string_lossy()]);
    let own = job(&c, &src).media.tracks[1].duration;
    assert!((own - 7.0).abs() < 0.1, "the tag says {own}");
    // past the tag but within the sound, then a start that the tag does not reach
    for (start, end, length) in [(3.0, 8.0, 5.0), (7.5, 11.0, 1.5)] {
        let d = c.dir.join(format!("out-{start}"));
        let (out, note) = done(run(&c, &trimmed(&c, &src, start, end), &trim_opts(AudioCodec::Flac, Container::Mkv, &d), &[]));
        assert_eq!(note, "");
        let got = length_of_sound(&c, &out);
        assert!((got - length).abs() < 0.05, "sound of {got} s instead of {length}");
    }
}

#[test]
fn trim_video_shorter_than_the_sound() {
    let Some(c) = ctx("trim_short_video", &["x264"]) else { return };
    let video = trim_source(&c, "video.mkv", 8, 1.0, 0.0, &["-g", "48", "-an"]);
    let src = c.dir.join("src.mp4");
    ff(&c.t, &[&"-i", &video, &"-f", &"lavfi", &"-i", &"sine=r=48000:d=12", &"-c:v", &"copy", &"-c:a", &"aac", &src]);
    let d = c.dir.join("out");
    let (out, note) = done(run(&c, &trimmed(&c, &src, 3.0, 11.0), &trim_opts(AudioCodec::Flac, Container::Mkv, &d), &[]));
    assert!(note.contains("Track 1: the video ends early ("), "{note}");
    assert!((length_of_sound(&c, &out) - 8.0).abs() < 0.05);
}

#[test]
fn trim_mp4_input() {
    let Some(c) = ctx("trim_mp4_input", &["x264"]) else { return };
    let src = trim_source(&c, "src.mp4", 12, 5.5, 0.0, &["-g", "48", "-c:a", "aac"]);
    assert_eq!(trim_case(&c, &src, 3.3, 8.7, Container::Mkv), "");
}

#[test]
fn trim_damage_inside_the_range_is_noted() {
    let Some(c) = ctx("trim_damaged", &["x264"]) else { return };
    let src = trim_source(&c, "src.mkv", 12, 5.5, 0.0, &["-g", "48", "-x264-params", "open-gop=1", "-an"]);
    let mut bytes = std::fs::read(&src).unwrap();
    let middle = bytes.len() * 43 / 100; // about 5.2 s
    bytes[middle..middle + 6000].fill(0x55);
    std::fs::write(&src, bytes).unwrap();
    let d = c.dir.join("out");
    let (_, note) = done(run(&c, &trimmed(&c, &src, 5.0, 9.0), &trim_opts(AudioCodec::Flac, Container::Mkv, &d), &[]));
    assert!(note.contains("Source damaged or incomplete"), "{note}");
}

#[test]
fn trim_auto_quality() {
    let Some(c) = ctx("trim_auto", &["x264"]) else { return };
    let src = make(&c, "src.mkv", &Spec { frames: 600, subs: false, chapters: false, ..Default::default() });
    let d = c.dir.join("out");
    let mut o = opts(VideoCodec::X264, false, AudioCodec::Flac, Container::Mkv, &d);
    o.auto_quality = true;
    let (out, note) = done(run(&c, &trimmed(&c, &src, 1.0, 21.0), &o, &[]));
    assert!(note.contains("Auto quality: CRF "), "{note}");
    assert!((frames_of(&c, &out) as i64 - 480).abs() <= 1, "{}", frames_of(&c, &out));
    no_temp(&d);
}

#[test]
fn trim_is_ignored_when_extracting() {
    let Some(c) = ctx("trim_extract", &[]) else { return };
    let src = make(&c, "src.mkv", &Spec::default());
    let mut o = Options::default();
    o.mode = Mode::Extract;
    let mut sizes = Vec::new();
    for (name, trim) in [("whole", None), ("trimmed", Some((0.5, 1.6)))] {
        o.out_dir = c.dir.join(name).to_string_lossy().into_owned();
        let (out, note) = done(run(&c, &Job { trim, ..job(&c, &src) }, &o, &[]));
        assert_eq!(note, "");
        let mut files: Vec<(String, u64)> = std::fs::read_dir(out)
            .unwrap()
            .map(|e| e.unwrap())
            .filter(|e| e.file_type().unwrap().is_file())
            .map(|e| (e.file_name().to_string_lossy().into_owned(), e.metadata().unwrap().len()))
            .collect();
        files.sort();
        sizes.push(files);
    }
    assert!(!sizes[0].is_empty());
    assert_eq!(sizes[0], sizes[1]);
}

#[test]
fn trim_ivtc_of_a_late_video() {
    trim_filtered("trim_ivtc_late", "30000/1001", "0.5005", |_| Filters { deint: Deint::Ivtc, ..Default::default() }, 24000.0 / 1001.0, 72);
}

#[test]
fn trim_script_numbers_of_a_late_video() {
    // what the script does to a picture depends on its number
    let text = "import vapoursynth as vs\nclip = vs.core.std.FrameEval(clip, lambda n, c=clip: vs.core.std.Invert(c) if n % 7 < 3 else c)\nclip.set_output()\n";
    trim_filtered("trim_script_late", "25", "0.52", |c| own_script(c, "own.vpy", text), 25.0, 75);
}

/// Pictures at 25 a second, `seconds` long, and a sound of `sound` seconds; the pictures start `late` s late.
fn source_25(c: &Ctx, name: &str, seconds: u32, sound: u32, late: &str, vf: &[&str]) -> PathBuf {
    let video = c.dir.join("video.mkv");
    let picture = format!("testsrc2=size=160x90:rate=25:duration={seconds}");
    let mut a: Vec<&str> = vec!["-f", "lavfi", "-i", &picture, "-c:v", "libx264", "-preset", "veryfast", "-crf", "20", "-pix_fmt", "yuv420p", "-g", "25"];
    a.extend_from_slice(vf);
    let mut r: Vec<&dyn AsRef<OsStr>> = a.iter().map(|s| s as &dyn AsRef<OsStr>).collect();
    r.push(&video);
    ff(&c.t, &r);
    let out = c.dir.join(name);
    let tone = format!("aevalsrc=0.5*sin(2*PI*(200+30*t)*t):s=48000:d={sound}");
    ff(&c.t, &[&"-itsoffset", &late, &"-i", &video, &"-f", &"lavfi", &"-i", &tone, &"-c:v", &"copy", &"-c:a", &"pcm_s16le", &out]);
    out
}

/// `count` pictures, the source's (decoded from its start at 25 a second) from number `first`; the sound from `start`.
fn steady_case(c: &Ctx, src: &Path, start: f64, end: f64, first: usize, count: usize, repeated: usize) {
    let d = c.dir.join(format!("out-{start}-{end}"));
    let (out, note) = done(run(c, &trimmed(c, src, start, end), &trim_opts(AudioCodec::Flac, Container::Mkv, &d), &[]));
    let said = if repeated == 0 { String::new() } else { format!("Frame rate converted: {repeated} frame(s) repeated, 0 dropped") };
    assert_eq!(note, said, "{start}..{end}");
    let want = timed_pictures(c, src, &["-fps_mode", "cfr", "-r", "25"]);
    let got = timed_pictures(c, &out, AS_IS);
    assert_eq!(got.len(), count, "{start}..{end}");
    let wrong: Vec<usize> = (0..count).filter(|&k| got[k].1 != want[first + k].1).collect();
    assert!(wrong.is_empty(), "{start}..{end}: other pictures at {:?}", &wrong[..wrong.len().min(8)]);
    same_sound(c, src, &out, start, end);
}

#[test]
fn trim_starts_before_the_first_picture() {
    let Some(c) = ctx("trim_before", &["x264"]) else { return };
    let src = source_25(&c, "src.mkv", 8, 8, "0.52", &[]);
    steady_case(&c, &src, 0.0, 6.0, 0, 150, 13);
    steady_case(&c, &src, 0.32, 6.0, 8, 142, 5);
}

#[test]
fn trim_starts_inside_a_gap() {
    let Some(c) = ctx("trim_held", &["x264"]) else { return };
    // pictures up to 2.96 s, then from 10 s
    let src = source_25(&c, "src.mkv", 12, 12, "0", &["-vf", "select='lt(t\\,2.99)+gte(t\\,10)'", "-fps_mode", "vfr"]);
    steady_case(&c, &src, 7.0, 9.0, 175, 50, 74);
    steady_case(&c, &src, 7.0, 12.0, 175, 125, 74);
    steady_case(&c, &src, 5.0, 9.0, 125, 100, 124);
}

#[test]
fn trim_past_the_last_picture_is_an_error() {
    let Some(c) = ctx("trim_past", &["x264"]) else { return };
    let src = source_25(&c, "src.mkv", 4, 10, "0", &[]);
    let d = c.dir.join("out");
    let e = failed(run(&c, &trimmed(&c, &src, 6.0, 9.0), &trim_opts(AudioCodec::Flac, Container::Mkv, &d), &[]));
    assert_eq!(e, "Trim: the start is past the video's last picture");
    no_temp(&d);
}

#[test]
fn trim_a_second_video_track() {
    let Some(c) = ctx("trim_second", &["x264"]) else { return };
    let src = c.dir.join("src.mkv");
    let x = ["-c:v", "libx264", "-preset", "veryfast", "-pix_fmt", "yuv420p", "-g:v:0", "24", "-g:v:1", "100"];
    let mut a: Vec<&str> = vec!["-f", "lavfi", "-i", "testsrc2=size=160x90:rate=24000/1001:duration=12", "-f", "lavfi", "-i", "testsrc=size=160x90:rate=24000/1001:duration=12", "-map", "0", "-map", "1"];
    a.extend(x);
    let mut r: Vec<&dyn AsRef<OsStr>> = a.iter().map(|s| s as &dyn AsRef<OsStr>).collect();
    r.push(&src);
    ff(&c.t, &r);
    let second = c.dir.join("second.mkv");
    ff(&c.t, &[&"-i", &src, &"-map", &"0:v:1", &"-c", &"copy", &second]);
    let mut j = trimmed(&c, &src, 3.3, 8.7);
    j.media.tracks[0].keep = false;
    let d = c.dir.join("out");
    let (out, note) = done(run(&c, &j, &trim_opts(AudioCodec::Flac, Container::Mkv, &d), &[]));
    assert_eq!(note, "");
    same_pictures(&c, &second, &out, 3.3, 8.7);
}

#[test]
fn trim_sound_with_nothing_in_the_range() {
    let Some(c) = ctx("trim_empty", &["x264", "opusenc", "qaac"]) else { return };
    let video = trim_source(&c, "video.mkv", 12, 1.0, 0.0, &["-g", "48", "-an"]);
    // MP4: no tag says where the second sound ends
    let src = c.dir.join("src.mp4");
    ff(&c.t, &[&"-i", &video, &"-f", &"lavfi", &"-i", &"sine=r=48000:d=12", &"-f", &"lavfi", &"-i", &"sine=r=48000:d=2", &"-map", &"0", &"-map", &"1", &"-map", &"2", &"-c:v", &"copy", &"-c:a", &"ac3", &src]); // not AAC: that one would be copied
    assert_eq!(job(&c, &src).media.tracks[2].duration, 0.0);
    for (name, codec, volume) in [("flac", AudioCodec::Flac, Volume::Original), ("opus", AudioCodec::Opus, Volume::Normalize), ("aac", AudioCodec::Aac, Volume::Original)] {
        let d = c.dir.join(name);
        let mut o = trim_opts(codec, Container::Mkv, &d);
        o.volume = volume;
        let (out, note) = done(run(&c, &trimmed(&c, &src, 4.0, 9.0), &o, &[]));
        assert_eq!(note, "Track 3 left out: it ends before the start", "{name}");
        assert_eq!(probe::probe(&c.t, &out).unwrap().tracks.len(), 2, "{name}");
    }
    // an external file of no known length, which ends before the start too
    for ext in ["wav", "mp3"] {
        let other = c.dir.join(format!("other.{ext}"));
        ff(&c.t, &[&"-f", &"lavfi", &"-i", &"sine=r=48000:d=2", &other]);
        let mut j = trimmed(&c, &video, 4.0, 9.0);
        j.media.tracks.push(probe::probe_external(&c.t, &other, "eng").unwrap());
        let d = c.dir.join(ext);
        let (_, note) = done(run(&c, &j, &trim_opts(AudioCodec::Aac, Container::Mkv, &d), &[]));
        assert_eq!(note, "Track 2 left out: it ends before the start", "{ext}");
    }
}

#[test]
fn trim_tags_of_a_matroska_that_starts_late() {
    let Some(c) = ctx("trim_tags", &["x264", "mkvmerge"]) else { return };
    // 12 s of pictures and 4 of sound, all 7 s late: ffmpeg tags end times, mkvmerge lengths
    let base = source_25(&c, "base.mkv", 12, 4, "0", &[]);
    let by_ffmpeg = c.dir.join("ffmpeg.mkv");
    ff(&c.t, &[&"-i", &base, &"-c", &"copy", &"-output_ts_offset", &"7", &by_ffmpeg]);
    let by_mkvmerge = c.dir.join("mkvmerge.mkv");
    tool(&c.t.mkvmerge, &c.dir, &["-q", "-o", &by_mkvmerge.to_string_lossy(), "--sync", "0:7000", "--sync", "1:7000", &base.to_string_lossy()]);
    let want = timed_pictures(&c, &base, AS_IS);
    for (name, src) in [("ffmpeg", &by_ffmpeg), ("mkvmerge", &by_mkvmerge)] {
        for (start, end) in [(3.0, 15.0), (3.0, 100.0), (6.0, 10.0)] {
            let d = c.dir.join(format!("{name}-{start}-{end}"));
            let (out, note) = done(run(&c, &trimmed(&c, src, start, end), &trim_opts(AudioCodec::Flac, Container::Mkv, &d), &[]));
            let got = timed_pictures(&c, &out, AS_IS);
            let first = (start * 25.0) as usize;
            let count = ((end - start) * 25.0).min((300 - first) as f64) as usize;
            assert_eq!(got.len(), count, "{name} {start}..{end}");
            assert!((0..count).all(|k| got[k].1 == want[first + k].1), "{name} {start}..{end}");
            assert!(!note.contains("sound lasts"), "{name} {start}..{end}: {note}");
            assert!(!note.contains("Source damaged"), "{name} {start}..{end}: {note}");
            assert_eq!(note.contains("left out"), start > 4.0, "{name} {start}..{end}: {note}");
            if name == "ffmpeg" && end == 15.0 {
                assert!(note.contains("ends early"), "{start}..{end}: {note}");
            }
        }
    }
}

#[test]
fn trim_aac_is_in_place() {
    let Some(c) = ctx("trim_aac", &["x264", "qaac"]) else { return };
    let src = trim_source(&c, "src.mkv", 12, 5.5, 0.0, &["-g", "48"]);
    for cont in [Container::Mkv, Container::Mp4] {
        let d = c.dir.join(format!("out-{cont:?}"));
        let (out, note) = done(run(&c, &trimmed(&c, &src, 3.3, 8.7), &trim_opts(AudioCodec::Aac, cont, &d), &[]));
        assert_eq!(note, "", "{cont:?}");
        let at = same_pictures(&c, &src, &out, 3.3, 8.7);
        let (got, want) = (onset(&c, &out), onset(&c, &src) - at);
        assert!((got - want).abs() < 0.005, "{cont:?}: beep at {got} instead of {want}");
        // the encoder's priming and last frame
        let length = length_of_sound(&c, &out);
        assert!((length - (8.7 - at)).abs() < 0.05, "{cont:?}: {length} s of sound");
    }
}

#[test]
fn trim_two_video_tracks_with_a_held_picture() {
    let Some(c) = ctx("trim_two_held", &["x264"]) else { return };
    let steady = source_25(&c, "steady.mkv", 14, 14, "0", &[]);
    // pictures up to 2.96 s, then from 9 s: one is held over the start
    let hold = source_25(&c, "hold.mkv", 14, 14, "0", &["-vf", "select='lt(t\\,2.99)+gte(t\\,9)'", "-fps_mode", "vfr"]);
    for (name, order) in [("held-first", [&hold, &steady]), ("held-second", [&steady, &hold])] {
        let src = c.dir.join(format!("{name}.mkv"));
        ff(&c.t, &[&"-i", order[0], &"-i", order[1], &"-map", &"0:v", &"-map", &"1:v", &"-c", &"copy", &src]);
        let d = c.dir.join(name);
        let (out, _) = done(run(&c, &trimmed(&c, &src, 6.0, 11.0), &trim_opts(AudioCodec::Flac, Container::Mkv, &d), &[]));
        for (n, from) in order.into_iter().enumerate() {
            let one = d.join(format!("track{n}.mkv"));
            ff(&c.t, &[&"-i", &out, &"-map", &format!("0:v:{n}"), &"-c", &"copy", &one]);
            let want = timed_pictures(&c, from, &["-fps_mode", "cfr", "-r", "25"]);
            let got = timed_pictures(&c, &one, AS_IS);
            assert_eq!(got.len(), 125, "{name}: track {n}");
            assert!((0..125).all(|k| got[k].1 == want[150 + k].1), "{name}: other pictures in track {n}");
        }
    }
}

#[test]
fn trim_leaves_out_a_track_of_unknown_length_that_ends_before_the_start() {
    let Some(c) = ctx("trim_unknown", &["x264"]) else { return };
    let long = source_25(&c, "long.mkv", 12, 12, "0", &[]);
    let short = source_25(&c, "short.mkv", 2, 2, "0", &[]);
    let src = c.dir.join("src.mp4");
    ff(&c.t, &[&"-i", &long, &"-i", &short, &"-map", &"0:v", &"-map", &"1:v", &"-c", &"copy", &src]);
    assert_eq!(job(&c, &src).media.tracks[1].duration, 0.0);
    let d = c.dir.join("out");
    let (out, note) = done(run(&c, &trimmed(&c, &src, 4.0, 9.0), &trim_opts(AudioCodec::Flac, Container::Mkv, &d), &[]));
    assert_eq!(note, "Track 2 left out: it ends before the start");
    assert_eq!(probe::probe(&c.t, &out).unwrap().tracks.len(), 1);
}
