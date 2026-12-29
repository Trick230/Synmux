use std::time::Instant;

use super::*;
use crate::media::model::{Container, Crop, Filters, Media, Mode, Row as Filter, VideoCodec, Volume};

/// A test's own folder under build/test/exp/jobs/queue, removed with it.
struct Folder(PathBuf);

impl std::ops::Deref for Folder {
    type Target = Path;
    fn deref(&self) -> &Path {
        &self.0
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn folder(name: &str) -> Folder {
    let all = Path::new(env!("CARGO_MANIFEST_DIR")).ancestors().nth(2).unwrap().join("build/test/exp/jobs/queue");
    std::fs::create_dir_all(&all).unwrap();
    let time = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
    // made here and nowhere else: create_dir fails on one that is there
    let dir = all.join(format!("t-{name}-{time}"));
    std::fs::create_dir(&dir).unwrap();
    Folder(dir)
}

fn options() -> Options {
    let mut o = Options { mode: Mode::Extract, video: VideoCodec::X265, audio: AudioCodec::Opus, ..Options::default() };
    o.bitrate = 256;
    (o.opus_rate, o.aac_rate) = (RateMode::Cbr, RateMode::Abr);
    (o.aac_level, o.flac_level, o.flac_bits, o.stereo) = (118, 10, 24, true);
    o.volume = Volume::Gain(-3);
    (o.opus_extra, o.qaac_extra) = ("--framesize 40".into(), "--tvbr=91".into());
    o.container = Container::Mp4;
    (o.rate_to, o.rate_pitch) = ((25, 1), true);
    o.out_dir = "D:\\Out dir".into();
    o.auto_quality = true;
    o.vo_mut().quality = 17;
    o.vo_mut().extra = "--aq-mode 3 --x=y".into();
    o.filters = Filters {
        crop: Crop::Custom,
        crop_px: [2, 140, 0, 2000],
        deblock: true,
        height: 576,
        grain: true,
        grain_strength: 7,
        model: Some(if cfg!(windows) { "D:\\m\\my model.onnx" } else { "/m/my model.onnx" }.into()),
        script: Some(if cfg!(windows) { "D:\\s\\my script.vpy" } else { "/s/my script.vpy" }.into()),
        sdr: true,
        order: [Filter::Sharpen, Filter::Resize, Filter::Model2, Filter::Model, Filter::Aa, Filter::Dehalo, Filter::Denoise],
        ..Filters::default()
    };
    o
}

fn track(kind: Kind, lang: &str, file: Option<&str>) -> Track {
    Track {
        kind,
        index: 0,
        mkv_id: None,
        file: file.map(PathBuf::from),
        codec: "x".into(),
        lang: lang.into(),
        title: String::new(),
        channels: 0,
        hz: 0,
        bits16: false,
        default: false,
        forced: false,
        video: None,
        duration: 0.,
        keep: true,
        audio: None,
        burn: false,
    }
}

fn job() -> Job {
    let tracks = vec![track(Kind::Video, "und", None), track(Kind::Audio, "jpn", None), track(Kind::Audio, "jpn", None), track(Kind::Subtitle, "eng", Some("D:\\a.srt"))];
    let media = Media { path: "D:\\a.mkv".into(), matroska: true, duration: 10., start: 0., tracks, attachments: 1, chapters: 2 };
    Job { media, keep_chapters: true, keep_attachments: true, trim: None, edits: Default::default() }
}

#[test]
fn track_edits_survive_a_round_trip_and_bad_ones_keep_the_row() {
    let mut source = job();
    source.media.tracks[1].title = "Main".into();
    let mut j = source.clone();
    j.set_title(1, "");
    j.set_title(3, "Signs");
    j.set_default(2, true);
    j.set_forced(3, true);
    j.move_track(2, 1);
    j.edits.attach = vec!["D:\\f.ttf".into()];
    j.edits.chapters = Some("D:\\c.txt".into());
    let text = render(&one(built_row(Some(j.clone()))));
    let read = parse(&text).unwrap();
    let r = &read.rows[0];
    assert!(!r.unknown);
    assert_eq!((&r.raw["order"], &r.raw["chapters_file"]), (&json!([0, 2, 1, 3]), &json!("D:\\c.txt")));
    let mut back = source.clone();
    apply(&r.raw, &mut back, false);
    assert_eq!(back, j);
    let mut changed = source.clone();
    apply(&r.raw, &mut changed, true);
    assert_eq!(changed, source);

    // nothing edited: none of the keys
    let v: Value = serde_json::from_str(&render(&one(built_row(Some(job()))))).unwrap();
    let row = &v["sources"][0];
    assert!(["order", "attach", "chapters_file"].iter().all(|k| row.get(k).is_none()), "{row}");
    assert!(["title", "default", "forced"].iter().all(|k| row["tracks"][0].get(k).is_none() && row["external"][0].get(k).is_none()), "{row}");

    let v: Value = serde_json::from_str(&text).unwrap();
    for (key, value) in [("order", json!([0, 0])), ("order", json!([1])), ("order", json!("x")), ("attach", json!([1])), ("chapters_file", json!(2))] {
        let mut w = v.clone();
        w["sources"][0][key] = value.clone();
        assert!(parse(&w.to_string()).unwrap().rows[0].unknown, "{key} {value}");
    }
    for (list, key, value) in [("tracks", "title", json!(1)), ("tracks", "default", json!("yes")), ("external", "forced", json!(0))] {
        let mut w = v.clone();
        w["sources"][0][list][0][key] = value;
        assert!(parse(&w.to_string()).unwrap().rows[0].unknown, "{list} {key}");
    }
}

fn built_row(job: Option<Job>) -> Built {
    Built {
        path: "D:\\a.mkv".into(),
        stamp: Some((5, 1_700_000_000_000_000_001)),
        options: options(),
        trim: ["1".into(), "0:09".into()],
        state: Saved::Failed("no\n\"space\"".into()),
        job,
        profile: None,
        pairs: vec![],
        extras: vec![],
    }
}

fn one(b: Built) -> Snapshot {
    Snapshot { rows: vec![Row::Built(Box::new(b))], ..Snapshot::default() }
}

fn extra(path: &str) -> Extra {
    Extra { path: path.into(), how: How::Episode, lang: "por".into() }
}

#[test]
fn profiles_pairs_and_unused_files_survive_a_round_trip() {
    let mut b = built_row(Some(job()));
    b.profile = Some("Anime".into());
    b.pairs = vec![Pair { path: "D:\\a.srt".into(), how: How::Order, length: 5., fine: true }];
    b.extras = vec![extra("D:\\b.srt")];
    let mut s = one(b);
    s.unused = vec![Unused { path: "D:\\x.srt".into(), hand: false }, Unused { path: "D:\\y.srt".into(), hand: true }];
    let text = render(&s);
    let read = parse(&text).unwrap();
    assert_eq!(read.unused, s.unused);
    let r = &read.rows[0];
    assert!(!r.unknown);
    assert_eq!(r.profile.as_deref(), Some("Anime"));
    let external = &r.raw["external"];
    assert_eq!((&external[0]["how"], &external[0]["fine"]), (&json!("order"), &json!(true)));
    assert_eq!(external[1], json!({"path": "D:\\b.srt", "how": "episode", "lang": "por"}));
    // the profile of now, and none when it has none
    assert_eq!(edited(&r.raw, &r.options, &r.trim, Some("Other"), &[])["profile"], json!("Other"));
    assert!(edited(&r.raw, &r.options, &r.trim, None, &[]).get("profile").is_none());

    // new keys that are wrong are as if absent
    let mut v: Value = serde_json::from_str(&text).unwrap();
    v["unused"] = json!("x");
    v["unused_hand"] = json!([1, "D:\\y.srt"]);
    v["sources"][0]["profile"] = json!(5);
    v["sources"][0]["external"][0]["how"] = json!("guess");
    v["sources"][0]["external"][0]["fine"] = json!("yes");
    let read = parse(&v.to_string()).unwrap();
    assert!(!read.rows[0].unknown && read.rows[0].profile.is_none());
    assert_eq!(read.unused, [Unused { path: "D:\\y.srt".into(), hand: true }]);

    // a list without them loads as before
    let old = parse(r#"{"version":1,"sources":[]}"#).unwrap();
    assert!(old.unused.is_empty());
}

#[test]
fn every_option_and_choice_survives_a_round_trip() {
    let mut j = job();
    (j.keep_chapters, j.keep_attachments) = (false, false);
    j.media.tracks[1].keep = false;
    j.media.tracks[2].audio = Some(AudioPick { codec: AudioCodec::Flac, rate: Some(RateMode::Cvbr), number: 8, bits: 24 });
    j.media.tracks[3].burn = true;
    j.media.tracks[3].lang = "por".into();
    let temp = Temp { dir: "D:\\out".into(), path: "D:\\out\\.synmux-1-0".into(), token: "t".into() };
    let mut s = one(built_row(Some(j.clone())));
    s.temps.push(temp.clone());
    let read = parse(&render(&s)).unwrap();
    assert_eq!(read.temps, vec![temp]);
    let r = &read.rows[0];
    assert!(!r.unknown);
    assert_eq!((&r.path, &r.trim, &r.state), (&PathBuf::from("D:\\a.mkv"), &["1".into(), "0:09".into()], &Saved::Failed("no\n\"space\"".into())));
    // every field but the app's own
    assert_eq!(r.options, options());
    let mut back = job();
    apply(&r.raw, &mut back, false);
    assert_eq!(back, j);
    let mut changed = job();
    apply(&r.raw, &mut changed, true);
    assert_eq!(changed, job());
    // a row not built again is written as it was
    let again = render(&Snapshot { rows: vec![Row::Raw(r.raw.clone())], ..Snapshot::default() });
    assert_eq!(*parse(&again).unwrap().rows[0].raw, *r.raw);
}

#[test]
fn unknown_fields_are_ignored_and_unknown_values_keep_the_row() {
    let mut v: Value = serde_json::from_str(&render(&one(built_row(Some(job()))))).unwrap();
    v["later"] = 1.into();
    v["sources"][0]["colour"] = "red".into();
    v["sources"][0]["tracks"][0]["more"] = 2.into();
    assert!(!parse(&v.to_string()).unwrap().rows[0].unknown);
    let options = v["sources"][0]["options"].as_str().unwrap().to_string();
    for (field, value) in [("state", json!("paused")), ("options", json!(options.replace("video=x265", "video=h266"))), ("trim", json!(5))] {
        let mut w = v.clone();
        w["sources"][0][field] = value;
        let read = parse(&w.to_string()).unwrap();
        assert!(read.rows[0].unknown, "{field}");
        assert_eq!(*read.rows[0].raw, w["sources"][0]);
    }
}

#[test]
fn a_newer_file_is_left_and_nothing_is_saved() {
    let dir = folder("newer");
    let path = dir.join("queue.json");
    let text = r#"{"version":2,"sources":[]}"#;
    std::fs::write(&path, text).unwrap();
    let opened = open(&path);
    assert!(opened.saver.is_none() && opened.message.unwrap().contains("newer"));
    assert_eq!(std::fs::read_to_string(&path).unwrap(), text);
}

#[test]
fn a_damaged_file_is_kept_aside() {
    let dir = folder("broken");
    let path = dir.join("queue.json");
    let full = render(&one(built_row(Some(job()))));
    for (text, kept) in [(&full[..full.len() / 2], "queue.json.bad"), ("{}", "queue.json.bad2")] {
        std::fs::write(&path, text).unwrap();
        let opened = open(&path);
        assert!(opened.saver.is_some() && opened.read.rows.is_empty() && opened.message.unwrap().contains(kept));
        assert!(!path.exists());
        assert_eq!(std::fs::read_to_string(dir.join(kept)).unwrap(), text);
        // not only dropped: a program that another test is starting may have it open too for a moment
        opened.lock.unwrap().unlock().unwrap();
    }
}

#[test]
fn a_second_owner_neither_reads_nor_saves() {
    let dir = folder("lock");
    let path = dir.join("queue.json");
    let first = open(&path);
    assert!(first.lock.is_some() && first.message.is_none());
    assert!(first.saver.unwrap().finish(one(built_row(None))).is_none());
    let second = open(&path);
    assert!(second.saver.is_none() && second.read.rows.is_empty() && second.message.unwrap().contains("Another Synmux"));
    // as above: not only dropped
    first.lock.unwrap().unlock().unwrap();
    assert_eq!(open(&path).read.rows.len(), 1);
}

#[test]
fn a_thousand_entries() {
    let dir = folder("thousand");
    let path = dir.join("queue.json");
    let s = Snapshot { rows: (0..1000).map(|_| Row::Built(Box::new(built_row(Some(job()))))).collect(), ..Snapshot::default() };
    let from = Instant::now();
    write(&path, &render(&s)).unwrap();
    let saved = from.elapsed();
    let from = Instant::now();
    let read = parse(&std::fs::read_to_string(&path).unwrap()).unwrap();
    let loaded = from.elapsed();
    assert_eq!(read.rows.len(), 1000);
    println!("1000 entries: save {saved:?}, load {loaded:?}, {} bytes", std::fs::metadata(&path).unwrap().len());
}

#[test]
fn a_missing_source_says_so() {
    let dir = folder("missing");
    let raw = json!({"path": dir.join("gone.mkv").to_str()});
    let tools = Tools::find();
    assert_eq!(rebuild(&tools, &raw, &Control::new()).err().as_deref(), Some(MISSING));
}

#[test]
fn a_record_takes_the_options_trim_and_files_of_now() {
    let was = parse(&render(&one(built_row(Some(job()))))).unwrap().rows.remove(0).raw;
    let now = Options { video: VideoCodec::X264, ..options() };
    let mut b = built_row(None);
    (b.options, b.trim, b.extras) = (now.clone(), ["2".into(), "3".into()], vec![extra("D:\\a.srt"), extra("D:\\b.srt")]);
    let read = parse(&render(&Snapshot { rows: vec![Row::Edited(was.clone(), Box::new(b))], ..Snapshot::default() })).unwrap();
    let r = &read.rows[0];
    assert!(!r.unknown);
    assert_eq!((&r.options, &r.trim), (&now, &["2".to_string(), "3".to_string()]));
    // the tracks and the state stay, and a file it had is not listed again
    assert_eq!((&r.raw["tracks"], &r.raw["state"]), (&was["tracks"], &was["state"]));
    let files: Vec<&str> = r.raw["external"].as_array().unwrap().iter().filter_map(|v| v["path"].as_str()).collect();
    assert_eq!(files, ["D:\\a.srt", "D:\\b.srt"]);
}

#[test]
fn a_row_is_rebuilt_with_its_external_file_and_reset_when_the_file_changed() {
    let tools = Tools::find();
    if !tools.ffmpeg.is_file() {
        eprintln!("SKIP rebuild: no ffmpeg");
        return;
    }
    let dir = folder("rebuild");
    let (video, srt) = (dir.join("a.mkv"), dir.join("a.srt"));
    let mut make = std::process::Command::new(&tools.ffmpeg);
    make.args(["-hide_banner", "-loglevel", "error", "-f", "lavfi", "-i", "testsrc=d=1:s=64x64:r=24"]);
    make.args(["-f", "lavfi", "-i", "sine=d=1", "-c:v", "mpeg4", "-c:a", "aac"]).arg(&video);
    assert!(make.status().unwrap().success());
    std::fs::write(&srt, "1\n00:00:00,000 --> 00:00:00,500\nx\n").unwrap();
    let raw = json!({"path": video.to_str(), "external": [{"path": srt.to_str()}]});
    let mut first = rebuild(&tools, &raw, &Control::new()).unwrap();
    assert!(!first.changed && first.job.media.tracks.len() == 3 && first.job.media.tracks[2].keep);
    first.job.media.tracks[1].keep = false;
    (first.job.media.tracks[2].lang, first.job.media.tracks[2].burn) = ("por".into(), true);
    let mut b = built_row(Some(first.job.clone()));
    (b.path, b.stamp) = (video.clone(), first.stamp);
    let saved = parse(&render(&one(b))).unwrap().rows.remove(0).raw;

    let same = rebuild(&tools, &saved, &Control::new()).unwrap();
    assert!(!same.changed);
    assert_eq!(same.job, first.job);
    // another length and time: the tracks are as read, the external file still there
    std::fs::OpenOptions::new().append(true).open(&video).unwrap().write_all(&[0; 16]).unwrap();
    let other = rebuild(&tools, &saved, &Control::new()).unwrap();
    assert!(other.changed && other.job.media.tracks.len() == 3);
    let t = &other.job.media.tracks;
    assert!(t[1].keep && t[2].keep && !t[2].burn && t[2].lang != "por");

    std::fs::remove_file(&srt).unwrap();
    assert_eq!(rebuild(&tools, &saved, &Control::new()).err().as_deref(), Some("a.srt is missing"));
}

#[test]
fn a_failed_write_is_told_and_the_old_file_left() {
    let dir = folder("write");
    let path = dir.join("queue.json");
    std::fs::write(&path, r#"{"version":1,"sources":[]}"#).unwrap();
    let opened = open(&path);
    let saver = opened.saver.unwrap();
    // a folder where the new file goes: it cannot be made
    std::fs::create_dir(dir.join("queue.json.new")).unwrap();
    saver.save(one(built_row(None))).recv().unwrap();
    assert!(saver.error().is_some());
    assert_eq!(std::fs::read_to_string(&path).unwrap(), r#"{"version":1,"sources":[]}"#);
    std::fs::remove_dir(dir.join("queue.json.new")).unwrap();
    saver.save(one(built_row(None))).recv().unwrap();
    assert!(saver.error().is_none());
    assert_eq!(parse(&std::fs::read_to_string(&path).unwrap()).unwrap().rows.len(), 1);
    drop(opened.lock);
}

/// A temporary folder with its marker, not held.
fn temp(dir: &Path, name: &str, token: Option<&str>) -> PathBuf {
    let path = dir.join(name);
    std::fs::create_dir_all(path.join("sub")).unwrap();
    std::fs::write(path.join("sub").join("part"), "x").unwrap();
    if let Some(token) = token {
        std::fs::write(path.join(MARKER), token).unwrap();
    }
    path
}

fn note(dir: &Path, path: &Path) -> Temp {
    Temp { dir: dir.into(), path: path.into(), token: "tok".into() }
}

#[test]
fn only_our_dead_folders_are_removed() {
    let dir = folder("clean");
    let ours = temp(&dir, ".synmux-1-0", Some("tok"));
    let unmarked = temp(&dir, ".synmux-1-1", None);
    let other = temp(&dir, ".synmux-1-2", Some("another"));
    let similar = temp(&dir, ".synmux-1-3x", Some("tok"));
    let live = temp(&dir, ".synmux-1-4", Some("tok"));
    let held = OpenOptions::new().read(true).write(true).open(live.join(MARKER)).unwrap();
    held.try_lock().unwrap();
    let elsewhere = temp(&dir.join("deeper"), ".synmux-1-5", Some("tok"));
    let notes: Vec<Temp> = [&ours, &unmarked, &other, &similar, &live, &elsewhere].iter().map(|p| note(&dir, p)).collect();
    assert_eq!(clean(notes), vec![note(&dir, &live)]);
    assert!(!ours.exists());
    for kept in [&unmarked, &other, &similar, &live, &elsewhere] {
        assert!(kept.join("sub").join("part").exists(), "{}", kept.display());
    }
    // a drive that is not there keeps its note
    let away = dir.join("no drive");
    let gone = note(&away, &away.join(".synmux-1-6"));
    assert_eq!(clean(vec![gone.clone()]), vec![gone]);
    assert!(clean(vec![note(&dir, &dir.join(".synmux-1-7"))]).is_empty());
}

#[cfg(windows)]
#[test]
fn a_junction_is_removed_and_its_target_left() {
    use std::os::windows::process::CommandExt;
    let dir = folder("junction");
    let target = dir.join("target");
    std::fs::create_dir_all(&target).unwrap();
    std::fs::write(target.join("keep"), "x").unwrap();
    let junction = |at: &Path| {
        let line = format!("/C mklink /J \"{}\" \"{}\"", at.display(), target.display());
        assert!(std::process::Command::new("cmd").raw_arg(line).output().unwrap().status.success());
    };
    let ours = temp(&dir, ".synmux-2-0", Some("tok"));
    junction(&ours.join("link"));
    junction(&ours.join("sub").join("deep"));
    // and the folder itself being one
    let linked = dir.join(".synmux-2-1");
    junction(&linked);
    std::fs::write(target.join(MARKER), "tok").unwrap();
    assert!(clean(vec![note(&dir, &ours), note(&dir, &linked)]).is_empty());
    assert!(!ours.exists() && linked.exists());
    assert!(target.join("keep").exists() && target.join(MARKER).exists());
}
