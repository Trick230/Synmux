// The worker thread of a run, and stopping it.
use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use synmux::media::model::{Options, State};
use synmux::convert::run::{self, Control};
use synmux::tools::Tools;

use super::{List, Slot};

/// The worker: takes the queued sources in list order, one at a time, until none is left (or a
/// cancel). A source is read from the list when its turn comes, so late track changes count.
pub fn work(list: &List, tools: &Tools, options: &Options, control: &Control) {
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
                        found = Some((e.id, job.clone(), started));
                        break;
                    }
                    None if e.error.is_some() => e.queued = false,
                    None => waiting = true, // still being read
                }
            }
            found
        };
        let Some((id, job, started)) = next else {
            if !waiting {
                break;
            }
            std::thread::sleep(Duration::from_millis(100));
            continue;
        };
        let state = run::run_job(tools, &job, options, &taken, control, &mut |stage: String, progress: f32, run::Speed { fps, left }| {
            if let Some(e) = list.lock().unwrap().iter_mut().find(|e| e.id == id) {
                e.state = State::Running { stage, progress, fps, left, started };
            }
        });
        if let State::Done { output, .. } = &state {
            taken.push(output.clone());
        }
        if let Some(e) = list.lock().unwrap().iter_mut().find(|e| e.id == id) {
            e.state = state;
        }
    }
    // after a cancel the rest stay waiting
    for e in list.lock().unwrap().iter_mut() {
        e.queued = false;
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
