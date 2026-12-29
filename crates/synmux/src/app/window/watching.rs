// The watch of a folder in the window: looking at it every few seconds, and reading what is ready.
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use gpui::{Context, Task, Window};
use synmux_core::batch::plan;
use synmux_core::batch::{queue, saved};
use synmux_core::batch::watch::{self, End, Ready, Step, Watch};
use synmux_core::convert::run::Control;
use synmux_core::media::files;
use synmux_core::media::model::{Job, Options, State};

use super::{running, Dialog, Entry, MainWindow, Work};

const EVERY: Duration = Duration::from_secs(5);

/// The live watch, as its row shows it.
pub struct Watching {
    pub watch: Arc<Mutex<Watch>>, // for the worker and the background tasks: the UI thread never locks it
    options: Options,             // those it was turned on with: what its sources get
    pub dir: PathBuf,
    pub unreadable: bool,
    pub copying: usize,
    pub done: usize,
    pub note: Option<String>, // the last one
    pub notes: usize,
    _task: Task<()>, // dropping it ends the looking
}

impl Watching {
    /// Looks at the folder, one listing at a time, for as long as the run of `control` lasts.
    pub fn new(watch: Watch, options: Options, control: Control, cx: &mut Context<MainWindow>) -> Watching {
        let (dir, out) = watch.folders();
        let (dir, out) = (dir.to_path_buf(), out.to_path_buf());
        let watch = Arc::new(Mutex::new(watch));
        let (shared, at) = (watch.clone(), dir.clone());
        let task = cx.spawn(async move |this, cx| loop {
            let (w, dir, out) = (shared.clone(), at.clone(), out.clone());
            let step = cx
                .background_executor()
                .spawn(async move {
                    let began = Instant::now();
                    let listing = watch::list(&dir, &out);
                    let now = Instant::now();
                    w.lock().unwrap().step(listing, began, now, &watch::free)
                })
                .await;
            if control.cancelled() || this.update(cx, |t, cx| t.stepped(step, cx)).is_err() {
                break;
            }
            cx.background_executor().timer(EVERY).await;
        });
        Watching { watch, options, dir, unreadable: false, copying: 0, done: 0, note: None, notes: 0, _task: task }
    }
}

impl MainWindow {
    /// A watch with nothing to convert just now.
    pub(super) fn idle_watch(&self) -> bool {
        self.watching.is_some() && !self.list.lock().unwrap().iter().any(running)
    }

    /// Why a watch cannot be turned on now.
    fn watch_refused(&self) -> Option<&'static str> {
        if self.running {
            Some("Watch folder: cancel the run first")
        } else if self.joining.is_some() {
            Some("Watch folder: go back from joining first")
        } else if self.busy() {
            Some("Watch folder: wait until the files are read")
        } else if self.blocked {
            Some("Watch folder: tools are missing")
        } else if self.filters.clicked() {
            Some("Watch folder: wait until the update is done")
        } else if self.bad_trims(queue::watchable) {
            Some("Watch folder: a source has a trim it cannot run with")
        } else {
            None
        }
    }

    /// The menu's "Watch folder...".
    pub(super) fn ask_watch(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match self.watch_refused() {
            Some(why) => self.message = why.into(),
            None => self.browse(Dialog::Watch, window, cx),
        }
    }

    /// Turns the watch on: a run that does not end, with the options of this moment.
    pub(super) fn watch_folder(&mut self, dir: PathBuf, cx: &mut Context<Self>) {
        if let Some(why) = self.watch_refused() {
            self.message = why.into();
            return;
        }
        self.start_when_read = false;
        self.profile_row = None;
        let Some(options) = self.run_options(cx) else { return };
        // Start waits meanwhile
        self.adding += 1;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let o = options.clone();
            let made = cx.background_executor().spawn(async move { Watch::new(&dir, &o) }).await;
            this.update(cx, |t, cx| {
                t.adding -= 1;
                match (made, t.watch_refused()) {
                    (Err(e), _) => t.message = format!("Watch folder: {e}"),
                    (Ok(_), Some(why)) => t.message = why.into(),
                    (Ok(w), None) if queue::in_the_way(t.list.lock().unwrap().iter().map(|e| (e.path.as_path(), &e.state)), w.folders().0) => {
                        t.message = "Watch folder: remove this folder's sources from the list first".into()
                    }
                    (Ok(w), None) => t.launch(Some((w, options)), queue::watchable, cx),
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Takes in what a look at the folder found; the window is drawn again only for a change.
    fn stepped(&mut self, step: Step, cx: &mut Context<Self>) {
        let Some(w) = &mut self.watching else { return };
        let unreadable = step.unreadable.is_some();
        let changed = (w.unreadable, w.copying, w.done) != (unreadable, step.copying, step.already_done) || !step.notes.is_empty();
        (w.unreadable, w.copying, w.done) = (unreadable, step.copying, step.already_done);
        w.notes += step.notes.len();
        if let Some(note) = step.notes.last() {
            w.note = Some(note.clone());
        }
        let found = !step.ready.is_empty();
        step.ready.into_iter().for_each(|r| self.add_watched(r));
        self.pump(cx);
        if changed || found {
            cx.notify();
        }
    }

    /// A source the watch found joins the run. One listed already is left alone while it is queued or
    /// converted, and else read again: its first finished row, the other duplicates staying.
    fn add_watched(&mut self, ready: Ready) {
        let path = ready.source.path.clone();
        let Some(options) = self.watching.as_ref().map(|w| w.options.clone()) else { return };
        let mut l = self.list.lock().unwrap();
        let listed: Vec<usize> = (0..l.len()).filter(|&i| files::same_path(&l[i].path, &path)).collect();
        if listed.iter().any(|&i| l[i].queued || running(&l[i])) {
            return;
        }
        let id = self.next_id;
        self.next_id += 1;
        let entry = Entry {
            id,
            path,
            job: None,
            error: None,
            state: State::Waiting,
            queued: true,
            in_run: true,
            read: Control::new(),
            trim: Default::default(),
            watched: Some(ready),
            options,
            edited: None,
            saved: None,
            later: false,
            stamp: None,
            note: None,
            profile: None,
            pairs: vec![],
            lacks: vec![],
            held: false,
        };
        match replaced(&listed, |i| matches!(l[i].state, State::Done { .. })) {
            Some(i) => {
                let old = std::mem::replace(&mut l[i], entry);
                old.read.cancel();
                self.sel.replace(old.id, id);
            }
            None => l.push(entry),
        }
        self.work.push(Work::Watched { id });
    }

    /// Reads a watched source, its extra files with it; one that cannot be read is reported to the watch.
    pub(super) fn read_watched(&mut self, id: u64, cx: &mut Context<Self>) {
        let found = self.list.lock().unwrap().iter().find(|e| e.id == id).and_then(|e| Some((e.read.clone(), e.watched.clone()?)));
        let Some((read, ready)) = found else { return };
        self.probing += 1;
        let tools = self.tools.clone();
        let watch = self.watching.as_ref().map(|w| w.watch.clone());
        cx.spawn(async move |this, cx| {
            let control = read.clone();
            let (w, r) = (watch.clone(), ready.clone());
            let (stamp, job, again) = cx
                .background_executor()
                .spawn(async move {
                    let stamp = saved::stamp(&r.source.path);
                    let job = plan::read(&tools, &r.source, &control);
                    // a script's model found no room: there may be some later
                    let short = job.as_ref().is_err_and(|e| e.starts_with("Script: AI model: ") && e.ends_with("Not enough free memory for this model"));
                    // Some: the watch is to be told, and whether it gives the source again
                    let again = w.filter(|_| job.is_err() && !control.cancelled()).map(|w| short || !r.unchanged() || !w.lock().unwrap().readable());
                    (stamp, job, again)
                })
                .await;
            this.update(cx, |t, cx| {
                t.probing -= 1;
                if !read.cancelled() {
                    t.watched_read(id, stamp, job, again == Some(true), cx);
                }
                // only now that the list is up to date
                if let Some((w, again)) = watch.zip(again) {
                    let how = if again { End::Again } else { End::Failed };
                    cx.background_executor().spawn(async move { w.lock().unwrap().ended(&ready, how) }).detach();
                }
                t.pump(cx);
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn watched_read(&mut self, id: u64, stamp: Option<saved::Stamp>, job: Result<Job, String>, again: bool, cx: &mut Context<Self>) {
        // the watch gives it again
        if again {
            return self.remove(id, cx);
        }
        let mut l = self.list.lock().unwrap();
        let Some(e) = l.iter_mut().find(|e| e.id == id) else { return };
        e.stamp = stamp;
        match job {
            Ok(job) => e.job = Some(job),
            Err(error) => {
                e.error = Some(error);
                e.queued = false;
            }
        }
    }
}

/// Which of the listed rows of a video the watch reads in place: the first finished one, or the first
/// when none is, so that no row is added for it.
fn replaced(listed: &[usize], done: impl Fn(usize) -> bool) -> Option<usize> {
    listed.iter().copied().find(|&i| done(i)).or(listed.first().copied())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_first_finished_duplicate_is_read_again() {
        assert_eq!(replaced(&[1, 3, 4], |i| i > 1), Some(3));
        assert_eq!(replaced(&[1, 3], |_| false), Some(1));
        assert_eq!(replaced(&[], |_| true), None);
    }
}
