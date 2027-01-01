use std::path::Path;
#[cfg(windows)]
use std::sync::Mutex;

use synmux_core::tools::engine::Engine;
use synmux_core::media::model::*;
#[cfg(windows)]
use synmux_core::filters::preview::Before;
use synmux_core::convert::run::{run_job, Control};
#[cfg(windows)]
use synmux_core::convert::run::{preview, Kept};

use crate::support::*;

const CARD_NOTE: &str = "The graphics card failed in the filters. The processor was used.";

/// A context for a test whose filters use the card; None (after saying so) without one.
fn card_ctx(name: &str) -> Option<Ctx> {
    let c = filter_ctx(name)?;
    if !Engine::find(&c.t).unwrap().gpu {
        eprintln!("SKIP {name}: the filter engine uses no graphics card");
        return None;
    }
    Some(c)
}

/// Python text that adds a mark to `file`, and how many marks it got.
fn mark(file: &Path) -> String {
    format!("open(r'{}', 'a').write('x')", file.display())
}

fn marks(file: &Path) -> usize {
    std::fs::read(file).map_or(0, |m| m.len())
}

/// A script that runs `what` at picture `at`, then inverts.
fn at_picture(at: u32, what: &str) -> String {
    format!("def f(n, f):\n    if n == {at}:\n        {what}\n    return f\nclip = core.std.ModifyFrame(clip, clip, f)\nclip = clip.std.Invert()\nclip.set_output()\n")
}

#[test]
fn card_script_that_fails_on_it_runs_on_the_processor() {
    let Some(c) = card_ctx("card_script") else { return };
    let src = filter_clip(&c, "testsrc2=size=320x180:rate=24:duration=4", &[]);
    let d = c.dir.join("out");
    let j = job(&c, &src);
    let run_one = |text: &str| {
        let (out, note) = done(rerun(&c, &j, &filter_opts(&d, own_script(&c, "s.vpy", text))));
        no_temp(&d);
        (pictures(&c, &out), note)
    };
    let (plain, note) = run_one("clip = clip.std.Invert()\nclip.set_output()\n");
    assert!(!note.contains(CARD_NOTE), "{note}");
    // in the probe, and only once pictures are read
    for text in ["if gpu:\n    raise ValueError('card')\nclip = clip.std.Invert()\nclip.set_output()\n".to_string(), at_picture(60, "if gpu:\n            raise ValueError('card')")] {
        let (got, note) = run_one(&text);
        assert_eq!(note.matches(CARD_NOTE).count(), 1, "{note}");
        assert!(got == plain, "{text}: not the processor's pictures");
    }
}

#[test]
fn card_script_that_fails_anyway_says_why() {
    let Some(c) = card_ctx("card_script_fails") else { return };
    let src = filter_clip(&c, "testsrc2=size=320x180:rate=24:duration=2", &[]);
    let d = c.dir.join("out");
    let j = job(&c, &src);
    let runs = c.dir.join("runs");
    for (word, expected) in [("gpu", 2), ("card", 1)] {
        let _ = std::fs::remove_file(&runs);
        let text = format!("{word} = 1\n{}\nraise ValueError('boom')\n", mark(&runs));
        let e = failed(rerun(&c, &j, &filter_opts(&d, own_script(&c, "s.vpy", &text))));
        assert_eq!((e.as_str(), marks(&runs)), ("Filters: script: line 3: boom", expected), "{word}");
        no_temp(&d);
    }
}

#[test]
fn card_script_error_in_its_card_branch_is_said() {
    let Some(c) = card_ctx("card_script_branch") else { return };
    let src = filter_clip(&c, "testsrc2=size=320x180:rate=24:duration=2", &[]);
    let d = c.dir.join("out");
    let script = own_script(&c, "s.vpy", "if gpu:\n    clip = Grainer(clip)\nclip.set_output()\n");
    let said = "Filters: script: line 2: name 'Grainer' is not defined";
    let (_, note) = done(rerun(&c, &job(&c, &src), &filter_opts(&d, script.clone())));
    assert_eq!((note.matches(said).count(), note.matches(CARD_NOTE).count()), (1, 1), "{note}");
    #[cfg(windows)]
    {
        let r = request(&c, &src, filter_opts(&d, script).filters, 0);
        let shown = preview(&c.t, &r, &Kept::default(), &|_: Before| {}, &Control::new()).unwrap_or_else(|e| panic!("preview: {e:?}"));
        assert_eq!(shown.notes, [said, CARD_NOTE]);
    }
    no_temp(&d);
}

#[test]
fn card_script_fails_once_for_auto_quality_and_the_encode() {
    let Some(c) = card_ctx("card_script_quality") else { return };
    let src = make(&c, "src.mkv", &Spec { frames: 360, subs: false, chapters: false, ..Default::default() });
    let d = c.dir.join("out");
    let runs = c.dir.join("runs");
    let text = at_picture(60, &format!("if gpu:\n            {}\n            raise ValueError('card')", mark(&runs)));
    let mut o = filter_opts(&d, own_script(&c, "s.vpy", &text));
    o.auto_quality = true;
    let (out, note) = done(rerun(&c, &job(&c, &src), &o));
    assert!(note.contains("Auto quality: CRF "), "{note}");
    assert_eq!((note.matches(CARD_NOTE).count(), marks(&runs)), (1, 1), "{note}");
    assert_eq!(frames_of(&c, &out), 360);
    no_temp(&d);
}

#[test]
fn card_cancel_on_the_processor_leaves_nothing() {
    let Some(c) = card_ctx("card_cancel") else { return };
    let src = filter_clip(&c, "testsrc2=size=320x180:rate=24:duration=4", &[]);
    let d = c.dir.join("out");
    let j = job(&c, &src);
    let going = c.dir.join("going");
    let text = at_picture(60, &format!("if gpu:\n            raise ValueError('card')\n        {}\n        import time\n        time.sleep(60)", mark(&going)));
    let o = filter_opts(&d, own_script(&c, "s.vpy", &text));
    let ctl = Control::new();
    let (c2, t) = (ctl.clone(), c.t.clone());
    let h = std::thread::spawn(move || run_job(&t, &j, &o, &[], &c2, &mut |_, _, _| {}));
    let start = std::time::Instant::now();
    while marks(&going) == 0 && !h.is_finished() {
        assert!(start.elapsed().as_secs() < 60, "no run on the processor");
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    ctl.cancel();
    let st = h.join().unwrap();
    assert!(matches!(st, State::Cancelled), "{st:?}");
    assert_eq!(processes_naming(&c.dir.file_name().unwrap().to_string_lossy()), "");
    no_temp(&d);
    assert!(!d.exists() || std::fs::read_dir(&d).unwrap().next().is_none(), "something was left in the output folder");
}

/// `from` as `to`, its files as hard links, which are only read, without the folder named `without`.
#[cfg(windows)]
fn linked(from: &Path, to: &Path, without: &str) {
    std::fs::create_dir_all(to).unwrap();
    for e in std::fs::read_dir(from).unwrap().map(Result::unwrap) {
        let (path, new) = (e.path(), to.join(e.file_name()));
        if !e.file_type().unwrap().is_dir() {
            std::fs::hard_link(&path, &new).unwrap();
        } else if e.file_name() != without {
            linked(&path, &new, without);
        }
    }
}

#[cfg(windows)]
#[test]
fn card_filter_without_its_plugin_runs_on_the_processor() {
    let Some(mut c) = card_ctx("card_filter") else { return };
    let real = Engine::find(&c.t).unwrap();
    let link = own_tools(&mut c);
    // the engine's own copy, without the CUDA plugin
    std::fs::remove_dir(&link.0).unwrap();
    linked(real.python.parent().unwrap(), &link.0, "vszipcu");
    let src = filter_clip(&c, &format!("{PREVIEW_CLIP},noise=alls=4:allf=t"), &[]);
    let d = c.dir.join("out");
    let f = Filters { denoise: Denoise::Nlmeans, denoise_strength: 20, ..Default::default() };
    let mut o = filter_opts(&d, f.clone());
    for auto in [false, true] {
        o.auto_quality = auto;
        let (out, note) = done(rerun(&c, &job(&c, &src), &o));
        assert_eq!(note.matches(CARD_NOTE).count(), 1, "{note}");
        assert_eq!(frames_of(&c, &out), 48);
        no_temp(&d);
    }
    // a saved script's own code uses the card too
    let (_, note) = done(rerun(&c, &job(&c, &src), &filter_opts(&d, one_shot(&c, &f))));
    assert_eq!(note.matches(CARD_NOTE).count(), 1, "{note}");
    let r = request(&c, &src, f, 20);
    let early = Mutex::new(None);
    let shown = preview(&c.t, &r, &Kept::default(), &|b: Before| *early.lock().unwrap() = Some(b.picture), &Control::new()).unwrap_or_else(|e| panic!("preview: {e:?}"));
    assert_eq!(shown.notes, [CARD_NOTE]);
    assert!(shown.after.bgra != early.into_inner().unwrap().unwrap().bgra, "not denoised");
    // only the hard links and folders made here; a junction or link would be removed, not followed
    std::fs::remove_dir_all(c.dir.join("tools")).unwrap();
}
