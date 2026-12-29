use std::path::Path;
use std::process::Command;
use std::sync::Mutex;

use synmux_core::media::model::*;
use synmux_core::media::probe;
use synmux_core::convert::run::{run_job, Control};
use synmux_core::tools::Tools;

use crate::support::*;

fn children_running() -> Vec<String> {
    let mut found = Vec::new();
    for n in ["x265.exe", "x264.exe", "SvtAv1EncApp.exe", "NVEncC64.exe", "opusenc.exe", "qaac64.exe"] {
        let o = Command::new("tasklist").args(["/FI", &format!("IMAGENAME eq {n}"), "/NH"]).output();
        if let Ok(o) = o {
            if String::from_utf8_lossy(&o.stdout).contains(n) {
                found.push(n.to_string());
            }
        }
    }
    found
}

#[test]
fn cancel_mid_encode_leaves_nothing() {
    let Some(c) = ctx("cancel", &["x265"]) else { return };
    let src = make(&c, "long.mkv", &Spec { frames: 400, size: (1280, 720), subs: false, chapters: false, ..Default::default() });
    let j = job(&c, &src);
    let d = c.dir.join("out");
    let mut o = opts(VideoCodec::X265, true, AudioCodec::Copy, Container::Mkv, &d);
    o.vo_mut().preset = 8; // veryslow
    let ctl = Control::new();
    let c2 = ctl.clone();
    let t = c.t.clone();
    let jj = j.clone();
    let oo = o.clone();
    let seen = std::sync::Arc::new(Mutex::new(0.0f32));
    let seen2 = seen.clone();
    let h = std::thread::spawn(move || {
        run_job(&t, &jj, &oo, &[], &c2, &mut |_, p, _| {
            *seen2.lock().unwrap() = p;
        })
    });
    // wait until the encoder is really running
    let start = std::time::Instant::now();
    loop {
        std::thread::sleep(std::time::Duration::from_millis(100));
        if children_running().contains(&"x265.exe".to_string()) || start.elapsed().as_secs() > 20 {
            break;
        }
    }
    std::thread::sleep(std::time::Duration::from_millis(700));
    let t0 = std::time::Instant::now();
    ctl.cancel();
    let st = h.join().unwrap();
    assert!(matches!(st, State::Cancelled), "{st:?}");
    assert!(t0.elapsed().as_secs() < 10, "cancel took {:?}", t0.elapsed());
    std::thread::sleep(std::time::Duration::from_millis(300));
    assert_eq!(children_running(), Vec::<String>::new(), "children still running");
    if d.exists() {
        assert_eq!(std::fs::read_dir(&d).unwrap().count(), 0, "output left");
        no_temp(&d);
    }
    // a cancelled Control starts nothing new
    assert!(matches!(run_job(&c.t, &j, &o, &[], &ctl, &mut |_, _, _| {}), State::Cancelled));
}

#[cfg(windows)]
#[test]
fn a_paused_encode_stands_still_and_ends_like_any_other() {
    let Some(c) = ctx("pause", &["x265"]) else { return };
    let src = make(&c, "long.mkv", &Spec { frames: 400, size: (1280, 720), subs: false, chapters: false, ..Default::default() });
    let j = job(&c, &src);
    let d = c.dir.join("out");
    let mut o = opts(VideoCodec::X265, true, AudioCodec::Copy, Container::Mkv, &d);
    o.vo_mut().preset = 2;
    let start = |ctl: &Control| {
        let (t, j, o, ctl) = (c.t.clone(), j.clone(), o.clone(), ctl.clone());
        let h = std::thread::spawn(move || run_job(&t, &j, &o, &[], &ctl, &mut |_, _, _| {}));
        let since = std::time::Instant::now();
        while !children_running().contains(&"x265.exe".to_string()) && since.elapsed().as_secs() < 20 {
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
        h
    };
    let cpu = || {
        let o = Command::new("powershell").args(["-NoProfile", "-Command", "(Get-Process x265).CPU"]).output().unwrap();
        String::from_utf8_lossy(&o.stdout).trim().to_string()
    };
    let video = |p: &Path| Command::new(&c.t.ffmpeg).args(["-v", "error", "-nostdin", "-i"]).arg(p).args(["-map", "0:v:0", "-f", "md5", "-"]).output().unwrap().stdout;
    let plain = done(run_job(&c.t, &j, &o, &[], &Control::new(), &mut |_, _, _| {})).0;

    let ctl = Control::new();
    let h = start(&ctl);
    ctl.pause().unwrap();
    let held = cpu();
    assert!(!held.is_empty(), "no encoder to watch");
    std::thread::sleep(std::time::Duration::from_secs(5));
    assert_eq!(cpu(), held, "the encoder went on");
    ctl.resume();
    let paused = done(h.join().unwrap()).0;
    assert_eq!(video(&paused), video(&plain));

    // a cancel while paused leaves nothing behind
    let ctl = Control::new();
    let h = start(&ctl);
    ctl.pause().unwrap();
    ctl.cancel();
    let st = h.join().unwrap();
    assert!(matches!(st, State::Cancelled), "{st:?}");
    std::thread::sleep(std::time::Duration::from_millis(300));
    assert_eq!(children_running(), Vec::<String>::new(), "children still running");
    assert_eq!(std::fs::read_dir(&d).unwrap().count(), 2, "only the two finished files");
    no_temp(&d);
}

#[test]
fn corrupt_sources_fail_cleanly() {
    let Some(c) = ctx("corrupt", &["x264"]) else { return };
    let junk = c.dir.join("junk.mkv");
    std::fs::write(&junk, vec![0x5Au8; 5000]).unwrap();
    assert!(probe::probe(&c.t, &junk).is_err());
    assert!(probe::probe(&c.t, &c.dir.join("missing.mkv")).is_err());
    // a probed source that is replaced by junk before the run
    let src = make(&c, "src.mkv", &Spec::default());
    let j = job(&c, &src);
    let backup = std::fs::read(&src).unwrap();
    std::fs::write(&src, vec![0x5Au8; 5000]).unwrap();
    let d = c.dir.join("out");
    let err = failed(run(&c, &j, &opts(VideoCodec::X264, false, AudioCodec::Copy, Container::Mkv, &d), &[]));
    eprintln!("junk error: {err}");
    assert!(!err.is_empty());
    assert_eq!(std::fs::read_dir(&d).unwrap().count(), 0);
    // a truncated file is either refused or flagged, never a silent success
    let cut = c.dir.join("cut.mkv");
    std::fs::write(&cut, &backup[..backup.len() * 6 / 10]).unwrap();
    match probe::probe(&c.t, &cut) {
        Err(_) => {}
        Ok(media) => {
            let jc = Job { media, keep_chapters: false, keep_attachments: false, trim: None, edits: Default::default() };
            let d2 = c.dir.join("out2");
            match run(&c, &jc, &opts(VideoCodec::X264, false, AudioCodec::Copy, Container::Mkv, &d2), &[]) {
                State::Done { note, .. } => assert!(note.contains("Source damaged or incomplete"), "silent success: {note:?}"),
                State::Failed { error } => eprintln!("truncated: {error}"),
                other => panic!("{other:?}"),
            }
            no_temp(&d2);
        }
    }
    no_temp(&d);
}

#[test]
fn missing_tool_and_source_are_reported() {
    let Some(c) = ctx("missing", &[]) else { return };
    let src = make(&c, "src.mkv", &Spec::default());
    let j = job(&c, &src);
    let mut t = c.t.clone();
    t.x264 = c.dir.join("nope").join("x264.exe");
    let d = c.dir.join("out");
    let ctl = Control::new();
    let st = run_job(&t, &j, &opts(VideoCodec::X264, false, AudioCodec::Copy, Container::Mkv, &d), &[], &ctl, &mut |_, _, _| {});
    assert!(failed(st).contains("x264.exe not found"));
    assert!(!ctl.memory_failed());
    let mut j2 = j.clone();
    j2.media.path = c.dir.join("gone.mkv");
    assert_eq!(failed(run(&c, &j2, &opts(VideoCodec::Copy, false, AudioCodec::Copy, Container::Mkv, &d), &[])), "Source file not found");
}

#[test]
fn tools_are_found_from_the_exe_location() {
    let t = Tools::find();
    assert!(t.ffmpeg.is_absolute() || t.ffmpeg.exists() || !t.missing().is_empty());
    let all = Tools::at(Path::new("X:/none"));
    assert_eq!(all.missing().len(), if cfg!(windows) { 8 } else { 6 });
}
