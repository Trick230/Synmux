// The worker thread of a run, and stopping it.
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use synmux::batch::watch::{settle, End, Watch};
use synmux::media::model::{Options, State};
use synmux::convert::run::{self, Control};
use synmux::tools::Tools;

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
/// True: it ran out of sources. One queued since then is still marked, for the window to see.
pub fn work(list: &List, tools: &Tools, engine: Option<bool>, problem: &OnceLock<String>, control: &Control, watch: Option<&Mutex<Watch>>) -> bool {
    check_all(list, tools, engine, problem, control);
    let mut taken: Vec<PathBuf> = vec![];
    while !control.cancelled() && !control.stop_after() {
        let mut waiting = false;
        let next = {
            let mut l = list.lock().unwrap();
            let mut found = None;
            for e in l.iter_mut().filter(|e| e.queued) {
                match &e.job {
                    Some(_) if e.edited.is_some_and(|at| at.elapsed() < SETTLE) => waiting = true,
                    Some(job) => {
                        e.queued = false;
                        let ctl = control.job();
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
        let mut state = run::run_job(tools, &job, &options, &taken, &ctl, &mut |stage: String, progress: f32, run::Speed { fps, left }| {
            if let Some(e) = list.lock().unwrap().iter_mut().find(|e| e.id == id) {
                e.state = State::Running { stage, progress, fps, left, started };
            }
        });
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
    // after a cancel, or a stop after a job, the rest stay waiting
    if control.cancelled() || control.stop_after() {
        for e in list.lock().unwrap().iter_mut() {
            e.queued = false;
        }
        return false;
    }
    true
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
