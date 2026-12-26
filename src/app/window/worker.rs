// The worker thread of a run, and stopping it.
use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use synmux::batch::watch::{End, Watch};
use synmux::media::model::{Options, State};
use synmux::convert::run::{self, Control};
use synmux::tools::Tools;

use super::{List, Slot};

/// The worker: takes the queued sources in list order, one at a time, until none is left (or a
/// cancel). A source is read from the list when its turn comes, so late track changes count.
/// With a watch it waits for more until it is cancelled.
pub fn work(list: &List, tools: &Tools, options: &Options, control: &Control, watch: Option<&Mutex<Watch>>) {
    let mut taken: Vec<PathBuf> = vec![];
    while !control.cancelled() {
        let mut waiting = false;
        let next = {
            let mut l = list.lock().unwrap();
            let mut found = None;
            for e in l.iter_mut().filter(|e| e.queued) {
                match &e.job {
                    Some(job) => {
                        e.queued = false;
                        let started = Instant::now();
                        e.state = State::Running { stage: "Starting".into(), progress: 0., fps: 0., left: None, started };
                        found = Some((e.id, job.clone(), started, e.watched.clone()));
                        break;
                    }
                    None if e.error.is_some() => e.queued = false,
                    None => waiting = true, // still being read
                }
            }
            found
        };
        let Some((id, job, started, watched)) = next else {
            if !waiting && watch.is_none() {
                break;
            }
            std::thread::sleep(Duration::from_millis(100));
            continue;
        };
        let watched = watch.zip(watched);
        // a watched source that changed since it was found goes back to the watch
        if let Some((w, r)) = &watched {
            if !r.unchanged() || !w.lock().unwrap().readable() {
                list.lock().unwrap().retain(|e| e.id != id);
                w.lock().unwrap().ended(r, End::Again);
                continue;
            }
        }
        let mut state = run::run_job(tools, &job, options, &taken, control, &mut |stage: String, progress: f32, run::Speed { fps, left }| {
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
    // after a cancel the rest stay waiting
    for e in list.lock().unwrap().iter_mut() {
        e.queued = false;
    }
}

/// How a watched source's run ended: the state it keeps and what the watch is told. `Again`: it leaves
/// the list.
fn settle(state: State, changed: impl FnOnce() -> bool, readable: impl FnOnce() -> bool) -> (State, Option<End>) {
    match state {
        State::Failed { .. } => {
            let how = if readable() { End::Failed } else { End::Again };
            (state, Some(how))
        }
        State::Done { ref output, .. } if changed() => {
            let name = output.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            (State::Failed { error: format!("changed while converting, check {name}") }, Some(End::Failed))
        }
        _ => (state, None),
    }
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

    #[test]
    fn how_a_watched_source_ends() {
        let done = || State::Done { output: PathBuf::from("a.mkv"), seconds: 1, note: String::new() };
        let failed = || State::Failed { error: "no".into() };
        assert!(matches!(settle(done(), || false, || false), (State::Done { .. }, None)));
        // a result made from a changed source stays listed, also with a folder gone
        assert!(matches!(settle(done(), || true, || false), (State::Failed { .. }, Some(End::Failed))));
        assert!(matches!(settle(failed(), || false, || true), (State::Failed { .. }, Some(End::Failed))));
        assert!(matches!(settle(failed(), || false, || false), (_, Some(End::Again))));
        assert!(matches!(settle(State::Cancelled, || true, || false), (State::Cancelled, None)));
    }
}
