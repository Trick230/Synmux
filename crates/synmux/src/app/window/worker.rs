// The worker thread of a run, and stopping it.
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use synmux_core::batch::watch::{settle, End, Watch};
use synmux_core::media::model::{Job, Options, State};
use synmux_core::convert::run::{self, Control};
use synmux_core::tools::Tools;

use super::{List, Slot};

/// A source changed with the run live is not taken before this long after the last change.
const SETTLE: Duration = Duration::from_secs(5);

/// Makes a source's options ready; what stops them is its error, and the first one found is the window's message.
fn ready(tools: &Tools, o: &mut Options, engine: Option<bool>, problem: &OnceLock<String>) -> Option<String> {
    let error = run::make_ready(tools, o, engine).err()?.message();
    let _ = problem.set(error.clone());
    Some(error)
}

/// The queued sources that cannot run fail at once, not when their turn comes.
fn check_all(list: &List, tools: &Tools, engine: Option<bool>, problem: &OnceLock<String>, control: &Control) {
    let queued: Vec<(u64, Options)> =
        list.lock().unwrap().iter().filter(|e| e.queued && e.job.is_some() && e.watched.is_none()).map(|e| (e.id, e.options.clone())).collect();
    let mut checked: Vec<(&Options, Option<String>)> = vec![];
    for (id, options) in &queued {
        if control.cancelled() {
            return;
        }
        let error = match checked.iter().find(|c| c.0 == options) {
            Some(c) => c.1.clone(),
            None => {
                let error = ready(tools, &mut options.clone(), engine, problem);
                checked.push((options, error.clone()));
                error
            }
        };
        let Some(error) = error else { continue };
        if let Some(e) = list.lock().unwrap().iter_mut().find(|e| e.id == *id && e.queued && e.options == *options) {
            e.state = State::Failed { error };
            e.queued = false;
        }
    }
}

/// The worker: takes the queued sources in list order, one at a time, until none is left (or a
/// cancel, or the job it was told to stop after). A source is read from the list when its turn comes,
/// so late track changes count. With a watch it waits for more until then.
/// None: cancelled, told to stop, or a model's memory failure. Some: it ran out of sources (one queued since then is
/// still marked, for the window to see), true when it gave one at least to be converted.
pub fn work(list: &List, tools: &Tools, engine: Option<bool>, problem: &OnceLock<String>, control: &Control, watch: Option<&Mutex<Watch>>) -> Option<bool> {
    work_with(list, tools, engine, problem, control, watch, &mut |job, options, taken, ctl, report| run::run_job(tools, job, options, taken, ctl, report))
}

/// What converts one source: `run::run_job`, or a test's stand-in.
type Convert<'a> = dyn FnMut(&Job, &Options, &[PathBuf], &Control, &mut dyn FnMut(String, f32, run::Speed)) -> State + 'a;

fn work_with(list: &List, tools: &Tools, engine: Option<bool>, problem: &OnceLock<String>, control: &Control, watch: Option<&Mutex<Watch>>, convert: &mut Convert) -> Option<bool> {
    check_all(list, tools, engine, problem, control);
    let mut taken: Vec<PathBuf> = vec![];
    let mut ran = false;
    while !control.cancelled() && !control.stop_after() {
        let mut waiting = false;
        let next = {
            let mut l = list.lock().unwrap();
            let mut found = None;
            for e in l.iter_mut().filter(|e| e.queued) {
                match &e.job {
                    Some(_) if e.held || e.edited.is_some_and(|at| at.elapsed() < SETTLE) => waiting = true,
                    Some(job) => {
                        // told to stop after the job before, since the loop looked
                        let Some(ctl) = control.job(e.id) else { break };
                        e.queued = false;
                        let started = ctl.now();
                        e.state = State::Running { stage: "Starting".into(), progress: 0., fps: 0., left: None, started };
                        found = Some((e.id, job.clone(), e.options.clone(), started, e.watched.clone(), ctl));
                        break;
                    }
                    None if e.error.is_some() => e.queued = false,
                    None => waiting = true, // still being read
                }
            }
            found
        };
        let Some((id, job, mut options, started, watched, ctl)) = next else {
            if !waiting && watch.is_none() {
                break;
            }
            std::thread::sleep(Duration::from_millis(100));
            continue;
        };
        let watched = watch.zip(watched);
        // the watch's sources have theirs ready already
        if watched.is_none() {
            // the watch would take the result of one added by hand and convert it again
            let taken_back = watch.is_some_and(|w| {
                let own = options.out_dir.trim();
                let folder = if own.is_empty() { job.media.path.parent() } else { Some(Path::new(own)) };
                folder.is_some_and(|f| w.lock().unwrap().takes_from(f))
            });
            let error = if taken_back {
                Some("The output folder is being watched".into())
            } else {
                ready(tools, &mut options, engine, problem)
            };
            if let Some(error) = error {
                if let Some(e) = list.lock().unwrap().iter_mut().find(|e| e.id == id) {
                    e.state = State::Failed { error };
                }
                continue;
            }
        }
        // a watched source that changed since it was found goes back to the watch
        if let Some((w, r)) = &watched {
            if !r.unchanged() || !w.lock().unwrap().readable() {
                list.lock().unwrap().retain(|e| e.id != id);
                w.lock().unwrap().ended(r, End::Again);
                continue;
            }
        }
        ran = true;
        let mut state = convert(&job, &options, &taken, &ctl, &mut |stage: String, progress: f32, run::Speed { fps, left }| {
            if let Some(e) = list.lock().unwrap().iter_mut().find(|e| e.id == id) {
                e.state = State::Running { stage, progress, fps, left, started };
            }
        });
        if ctl.memory_failed() {
            control.set_memory_failed();
        }
        if let State::Done { output, .. } = &state {
            taken.push(output.clone());
        }
        let mut how = None;
        if let Some((w, r)) = &watched {
            (state, how) = settle(state, || r.changed(), || w.lock().unwrap().readable());
        }
        // the list first, so that the watch cannot give the source again while it still looks busy
        {
            let mut l = list.lock().unwrap();
            if matches!(how, Some(End::Again)) {
                l.retain(|e| e.id != id);
            } else if let Some(e) = l.iter_mut().find(|e| e.id == id) {
                e.state = state;
            }
        }
        if let Some(((w, r), how)) = watched.zip(how) {
            w.lock().unwrap().ended(&r, how);
        }
    }
    // after a cancel, a stop after a job or a model's memory failure, the rest stay waiting
    if control.cancelled() || control.stop_after() {
        for e in list.lock().unwrap().iter_mut() {
            e.queued = false;
        }
        return None;
    }
    Some(ran)
}

/// Cancels a live run and waits for it to end (its temp files go with it).
pub fn shutdown(slot: &Slot, wait: Duration) {
    let live = slot.lock().unwrap().clone();
    let Some(r) = live else { return };
    if r.finished.load(Ordering::SeqCst) {
        return;
    }
    r.control.cancel();
    let end = Instant::now() + wait;
    while !r.finished.load(Ordering::SeqCst) && Instant::now() < end {
        std::thread::sleep(Duration::from_millis(50));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use synmux_core::media::model::Media;

    use super::super::{hold, Entry, To};
    use synmux_core::batch::pairs::{How, Pair};

    fn entry(id: u64) -> Entry {
        let path = PathBuf::from(format!("{id}.mkv"));
        let media = Media { path: path.clone(), matroska: true, duration: 1., start: 0., tracks: vec![], attachments: 0, chapters: 0 };
        Entry {
            id,
            path,
            job: Some(Job { media, keep_chapters: true, keep_attachments: true, trim: None, edits: Default::default() }),
            error: None,
            state: State::Waiting,
            queued: true,
            in_run: true,
            read: Control::new(),
            trim: Default::default(),
            watched: None,
            options: Options::default(),
            edited: None,
            saved: None,
            later: false,
            stamp: None,
            note: None,
            profile: None,
            pairs: vec![],
            lacks: vec![],
            held: false,
        }
    }

    fn done() -> State {
        State::Done { output: PathBuf::from("out.mkv"), seconds: 0, note: String::new() }
    }

    fn drive(list: &List, control: &Control, convert: &mut Convert) -> bool {
        work_with(list, &Tools::at(Path::new("tools")), None, &OnceLock::new(), control, None, convert).is_some()
    }

    #[test]
    fn a_drained_run_says_whether_a_job_ran() {
        let tools = Tools::at(Path::new("tools"));
        let run = |list: &List| {
            let mut done = |_: &Job, _: &Options, _: &[PathBuf], _: &Control, _: &mut dyn FnMut(String, f32, run::Speed)| State::Cancelled;
            work_with(list, &tools, None, &OnceLock::new(), &Control::new(), None, &mut done)
        };
        let list: List = Arc::default();
        assert_eq!(run(&list), Some(false));
        list.lock().unwrap().push(entry(1));
        assert_eq!(run(&list), Some(true));
    }

    /// The source of a job, by the file it was made with.
    fn id(job: &Job) -> u64 {
        job.media.path.file_stem().unwrap().to_str().unwrap().parse().unwrap()
    }

    fn states(list: &List) -> Vec<(&'static str, bool)> {
        let name = |s: &State| match s {
            State::Waiting => "waiting",
            State::Running { .. } => "running",
            State::Done { .. } => "done",
            State::Failed { .. } => "failed",
            State::Cancelled => "cancelled",
        };
        list.lock().unwrap().iter().map(|e| (name(&e.state), e.queued)).collect()
    }

    fn two() -> List {
        Arc::new(Mutex::new(vec![entry(1), entry(2)]))
    }

    #[test]
    fn a_skip_goes_on_to_the_next_and_only_hits_the_job_it_names() {
        let (list, control) = (two(), Control::new());
        assert!(drive(&list, &control, &mut |job, _, _, ctl, _| {
            // the other one's id: a menu opened on a job that has ended
            control.skip(3 - id(job));
            assert!(!ctl.cancelled());
            if id(job) == 1 {
                control.skip(1);
                assert!(ctl.cancelled());
                return State::Cancelled;
            }
            done()
        }));
        assert_eq!(states(&list), [("cancelled", false), ("done", false)]);
    }

    #[test]
    fn a_held_row_is_waited_for() {
        let (list, control) = (two(), Control::new());
        list.lock().unwrap()[0].held = true;
        let mut seen = vec![];
        assert!(drive(&list, &control, &mut |job, _, _, _, _| {
            seen.push(id(job));
            list.lock().unwrap()[0].held = false;
            done()
        }));
        assert_eq!(seen, [2, 1]);
    }

    #[test]
    fn a_row_is_held_while_an_extra_file_may_be_its_own() {
        let held = |l: &mut [Entry], pending: &[(&To, How)]| {
            hold(l, pending);
            l.iter().map(|e| e.held).collect::<Vec<_>>()
        };
        let mut l = [entry(1), entry(2)];
        let (one, every, gone) = (To::One(1), To::Every("2.mkv".into()), To::Every("3.mkv".into()));
        assert_eq!(held(&mut l, &[(&one, How::Hand)]), [true, false]);
        assert_eq!(held(&mut l, &[(&every, How::Name)]), [false, true]);
        // ended: attached or failed; its video removed
        assert_eq!(held(&mut l, &[]), [false, false]);
        assert_eq!(held(&mut l, &[(&gone, How::Only)]), [false, false]);
        assert_eq!(held(&mut l, &[(&every, How::Only)]), [true, true]);
        // a pair that may yet move, while a video is read
        l[0].pairs = vec![Pair { path: "1.srt".into(), how: How::Only, length: 0., fine: false }];
        assert_eq!(held(&mut l, &[]), [false, false]);
        l[1].job = None;
        assert_eq!(held(&mut l, &[]), [true, false]);
    }

    #[test]
    fn stop_after_leaves_the_rest_waiting() {
        let (list, control) = (two(), Control::new());
        assert!(!drive(&list, &control, &mut |job, _, _, _, _| {
            assert_eq!(id(job), 1);
            control.toggle_stop_after(2);
            assert!(!control.stop_after());
            control.toggle_stop_after(1);
            assert!(control.stop_after() && control.job(2).is_none());
            done()
        }));
        assert_eq!(states(&list), [("done", false), ("waiting", false)]);
    }

    #[test]
    fn a_lack_of_memory_stops_the_run() {
        let (list, control) = (two(), Control::new());
        let mut seen = vec![];
        assert!(!drive(&list, &control, &mut |job, _, _, ctl, _| {
            seen.push(id(job));
            ctl.set_memory_failed();
            State::Failed { error: "no room".into() }
        }));
        assert_eq!(seen, [1]);
        assert_eq!(states(&list), [("failed", false), ("waiting", false)]);
    }

    #[test]
    fn an_ordinary_failure_goes_on_to_the_next() {
        let (list, control) = (two(), Control::new());
        assert!(drive(&list, &control, &mut |_, _, _, _, _| State::Failed { error: "no".into() }));
        assert_eq!(states(&list), [("failed", false), ("failed", false)]);
    }

    #[test]
    fn a_job_made_while_paused_starts_paused() {
        let (list, control) = (two(), Control::new());
        control.pause().unwrap();
        assert!(drive(&list, &control, &mut |job, _, _, ctl, _| {
            assert_eq!(ctl.paused(), id(job) == 1);
            control.resume();
            assert!(!ctl.paused());
            done()
        }));
    }

    #[test]
    fn a_retry_during_the_run_is_picked_up() {
        let (list, control) = (two(), Control::new());
        let mut seen = vec![];
        assert!(drive(&list, &control, &mut |job, _, _, _, _| {
            seen.push(id(job));
            match seen.len() {
                1 => State::Failed { error: "no".into() },
                2 => {
                    let mut l = list.lock().unwrap();
                    (l[0].state, l[0].queued) = (State::Waiting, true);
                    done()
                }
                _ => done(),
            }
        }));
        assert_eq!(seen, [1, 2, 1]);
        assert_eq!(states(&list), [("done", false), ("done", false)]);
    }
}
