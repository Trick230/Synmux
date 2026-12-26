// The list kept across starts: loading it, when it is saved, and reading a saved source again.
use super::*;

/// What the window holds of the saved list.
#[derive(Default)]
pub(super) struct Saving {
    saver: Option<Saver>,       // none: this run does not save the list
    _lock: Option<std::fs::File>, // held for as long as the process lives
    temps: Vec<Temp>,           // of dead runs, not removed yet
    pending: bool,              // a save is on its way
    state: u64,                 // the rows' states at the last save
    said: Option<String>,       // the last thing a save had to say
    pub(super) quiet: bool,     // the next notice of a change is none of the list's: not to be saved
    _changes: Option<Subscription>,
}

pub(super) const UNKNOWN: &str = "Saved by another version of Synmux: kept as it is";

impl MainWindow {
    /// The saved list comes back, all waiting to be asked: nothing starts.
    pub(super) fn load_list(&mut self, cx: &mut Context<Self>) {
        let Some(path) = settings::queue_path() else { return };
        let opened = saved::open(&path);
        self.saving = Saving { saver: opened.saver, _lock: opened.lock, temps: opened.read.temps, ..Saving::default() };
        if let Some(message) = opened.message {
            self.message = message;
        }
        let mut scripts = vec![];
        self.unused = opened.read.unused;
        for row in opened.read.rows {
            let id = self.next_id;
            self.next_id += 1;
            // a script is run to be read: not before it is asked for
            let script = files::script_format(&row.path).is_some();
            let state = match row.state {
                saved::Saved::Waiting => State::Waiting,
                saved::Saved::Cancelled => State::Cancelled,
                saved::Saved::Failed(error) => State::Failed { error },
            };
            if script && !row.unknown {
                scripts.push((id, row.path.clone()));
            } else if !row.unknown {
                self.work.push(Work::Saved { id });
            }
            self.list.lock().unwrap().push(Entry {
                id,
                path: row.path,
                job: None,
                error: row.unknown.then(|| UNKNOWN.to_string()),
                state,
                queued: false,
                in_run: false,
                read: Control::new(),
                trim: row.trim,
                watched: None,
                options: row.options,
                edited: None,
                saved: Some(row.raw),
                later: script && !row.unknown,
                stamp: None,
                note: None,
                profile: row.profile,
                pairs: vec![],
                lacks: vec![],
                held: false,
            });
        }
        if !scripts.is_empty() {
            cx.spawn(async move |this, cx| {
                let gone: Vec<u64> = cx
                    .background_executor()
                    .spawn(async move { scripts.into_iter().filter(|(_, p)| saved::stamp(p).is_none()).map(|(id, _)| id).collect() })
                    .await;
                this.update(cx, |t, cx| {
                    for e in t.list.lock().unwrap().iter_mut().filter(|e| e.later && gone.contains(&e.id)) {
                        e.error = Some(saved::MISSING.to_string());
                        e.later = false;
                    }
                    cx.notify();
                })
                .ok();
            })
            .detach();
        }
        let temps = self.saving.temps.clone();
        if self.saving.saver.is_some() && !temps.is_empty() {
            cx.spawn(async move |this, cx| {
                let kept = cx.background_executor().spawn(async move { saved::clean(temps) }).await;
                this.update(cx, |t, cx| {
                    t.saving.temps = kept;
                    cx.notify();
                })
                .ok();
            })
            .detach();
        }
        self.saving._changes = Some(cx.observe_self(|this, cx| this.list_changed(cx)));
        self.pump(cx);
    }

    /// Saves a second after a change, one save for all that came in it.
    fn list_changed(&mut self, cx: &mut Context<Self>) {
        if std::mem::take(&mut self.saving.quiet) || self.saving.saver.is_none() || self.saving.pending {
            return;
        }
        self.saving.pending = true;
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(Duration::from_secs(1)).await;
            this.update(cx, |t, cx| {
                t.saving.pending = false;
                t.save_list(cx);
            })
            .ok();
        })
        .detach();
    }

    /// While a run is live: a row that changed state, or a new temporary folder, is saved at once.
    pub(super) fn save_on_state(&mut self, cx: &mut Context<Self>) {
        use std::hash::{Hash, Hasher};
        if self.saving.saver.is_none() {
            return;
        }
        let mut h = std::collections::hash_map::DefaultHasher::new();
        for e in self.list.lock().unwrap().iter() {
            e.id.hash(&mut h);
            std::mem::discriminant(&e.state).hash(&mut h);
        }
        self.run_control().and_then(|c| c.temp()).map(|t| t.path).hash(&mut h);
        let state = h.finish();
        if state != self.saving.state {
            self.saving.state = state;
            self.save_list(cx);
        }
    }

    /// The list as it is to be written, and whether a row had to be left out of it.
    fn snapshot_list(&self) -> (saved::Snapshot, bool) {
        let mut left_out = false;
        let mut rows = vec![];
        for e in self.list.lock().unwrap().iter() {
            // the finished ones and the watch's are not saved
            if e.watched.is_some() || matches!(e.state, State::Done { .. }) {
                continue;
            }
            // those still waiting or being read, until they are attached
            let waiting = self.work.iter().filter_map(|w| match w {
                Work::Extra { to, extra } => Some((to, extra)),
                _ => None,
            });
            let extras = waiting
                .chain(self.reading.iter().map(|(to, extra)| (to, extra)))
                .filter(|(to, x)| to.takes(e) && !self.replacing.iter().any(|r| r.0 == e.id && r.1 == x.path) && !e.job.iter().flat_map(|j| &j.media.tracks).any(|t| t.file.as_ref() == Some(&x.path)))
                .map(|(_, x)| x.clone());
            let built = saved::Built {
                path: e.path.clone(),
                stamp: e.stamp,
                options: e.options.clone(),
                trim: e.trim.clone(),
                state: match &e.state {
                    State::Cancelled => saved::Saved::Cancelled,
                    State::Failed { error } => saved::Saved::Failed(error.clone()),
                    _ => saved::Saved::Waiting,
                },
                job: e.job.clone(),
                profile: e.profile.clone(),
                pairs: e.pairs.clone(),
                extras: extras.collect(),
            };
            let savable = built.savable();
            left_out |= !savable;
            match e.saved.as_ref().filter(|_| e.job.is_none()) {
                Some(raw) if savable && e.saved_row().is_some() => rows.push(saved::Row::Edited(raw.clone(), Box::new(built))),
                Some(raw) => rows.push(saved::Row::Raw(raw.clone())),
                None if savable => rows.push(saved::Row::Built(Box::new(built))),
                None => {}
            }
        }
        let mut temps = self.saving.temps.clone();
        temps.extend(self.run_control().and_then(|c| c.temp()));
        // a file that is to take another's place is still not used
        let waiting = self.borrowed.iter().filter(|u| self.replacing.iter().any(|r| r.1 == u.path));
        let all: Vec<&Unused> = self.unused.iter().chain(waiting).collect();
        let unused: Vec<Unused> = all.iter().filter(|u| u.path.to_str().is_some()).map(|&u| u.clone()).collect();
        left_out |= unused.len() < all.len();
        (saved::Snapshot { rows, temps, unused }, left_out)
    }

    fn save_list(&mut self, cx: &mut Context<Self>) {
        let (snapshot, left_out) = self.snapshot_list();
        let Some(saver) = &self.saving.saver else { return };
        let written = saver.save(snapshot);
        cx.spawn(async move |this, cx| {
            cx.background_executor().spawn(async move { written.recv().ok() }).await;
            this.update(cx, |t, cx| t.list_written(left_out, cx)).ok();
        })
        .detach();
    }

    /// Says how the write went, when that is news.
    fn list_written(&mut self, left_out: bool, cx: &mut Context<Self>) {
        let Some(saver) = &self.saving.saver else { return };
        let said = match saver.error() {
            Some(e) => Some(format!("Cannot save the list: {e}")),
            None => left_out.then(|| "A source is not saved: its path is not Unicode".to_string()),
        };
        if saver.error().is_some() && self.cancel_ending() {
            self.saving.quiet = true;
            cx.notify();
        }
        if said != self.saving.said {
            self.saving.said = said.clone();
            if let Some(said) = said {
                self.message = said;
                self.saving.quiet = true;
                cx.notify();
            }
        }
    }

    /// Saves the list as it is now. None: this run does not save it.
    pub(super) fn save_now(&self) -> Option<std::sync::mpsc::Receiver<()>> {
        Some(self.saving.saver.as_ref()?.save(self.snapshot_list().0))
    }

    /// Why rows left to do would not be there after the PC is off.
    pub(super) fn not_kept(&self) -> Option<&'static str> {
        let unfinished = self.list.lock().unwrap().iter().any(|e| e.watched.is_none() && !matches!(e.state, State::Done { .. }));
        super::ending::lost(self.saving.saver.is_some(), self.snapshot_list().1, unfinished)
    }

    /// Why the last write of the list failed.
    pub(super) fn save_error(&self) -> Option<String> {
        self.saving.saver.as_ref()?.error()
    }

    /// The window is going: the list is saved, and no more after this, so that what stopping the run does is
    /// not written.
    pub(super) fn close_list(&mut self) {
        self.cancel_ending();
        let (snapshot, _) = self.snapshot_list();
        if let Some(e) = self.saving.saver.take().and_then(|s| s.finish(snapshot)) {
            eprintln!("cannot save the list: {e}");
        }
    }

    /// Asks for the reading of a saved script, the first time it is needed, and again for a saved source
    /// whose reading failed.
    pub(super) fn read_later(&mut self, wanted: impl Fn(&Entry) -> bool, cx: &mut Context<Self>) {
        let mut asked = false;
        let failed = |e: &Entry| e.error.is_some() && e.saved_row().is_some();
        for e in self.list.lock().unwrap().iter_mut().filter(|e| (e.later || failed(e)) && wanted(e)) {
            (e.later, e.error) = (false, None);
            self.work.push(Work::Saved { id: e.id });
            asked = true;
        }
        if asked {
            self.pump(cx);
            cx.notify();
        }
    }

    /// Reads a saved source again, its choices put back on it.
    pub(super) fn read_saved(&mut self, id: u64, cx: &mut Context<Self>) {
        let found = self.list.lock().unwrap().iter().find(|e| e.id == id).and_then(|e| Some((e.read.clone(), e.saved.clone()?)));
        let Some((read, raw)) = found else { return };
        self.probing += 1;
        let tools = self.tools.clone();
        cx.spawn(async move |this, cx| {
            let found = cx.background_executor().spawn(async move { saved::rebuild(&tools, &raw, &read) }).await;
            this.update(cx, |t, cx| {
                t.probing -= 1;
                t.rebuilt(id, found);
                t.pump(cx);
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn rebuilt(&mut self, id: u64, found: Result<saved::Rebuilt, String>) {
        let mut l = self.list.lock().unwrap();
        let Some(e) = l.iter_mut().find(|e| e.id == id) else { return };
        match found {
            Ok(saved::Rebuilt { mut job, pairs, stamp, changed }) => {
                e.pairs = pairs;
                if changed {
                    e.trim = Default::default();
                    e.note = Some("File changed: tracks and trim reset");
                }
                job.trim = text::trim_of(&e.trim, job.media.duration);
                (e.job, e.stamp, e.saved) = (Some(job), stamp, None);
                // held until the retried pairs are settled: `pump` follows
                e.held = true;
                drop(l);
                self.settle_only();
            }
            // the row keeps what was saved of it
            Err(error) => {
                e.error = Some(error);
                e.queued = false;
            }
        }
    }
}
