// The filter engine's state in the window: what is installed and the one operation on it, on its own thread.
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use gpui::{Context, Task};
use synmux::engine::{self, Engine, Error, Outcome};
use synmux::run::Control;
use synmux::tools::Tools;

use super::{Done, MainWindow, RunHandle, Slot};

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Op {
    Install,
    Update,
    /// The automatic check.
    Check,
    GoBack,
}

/// The installed engine as last read from the disk.
pub struct Installed {
    pub version: String,
    pub gpu: bool,
    pub previous: bool,
}

fn installed(tools: &Tools) -> Option<Installed> {
    Engine::find(tools).map(|e| Installed { version: e.version, gpu: e.gpu, previous: engine::has_previous(tools) })
}

/// The result of an operation and what is installed after it; None until then, or after a panic.
type End = Arc<Mutex<Option<(Result<Outcome, Error>, Option<Installed>)>>>;

struct Live {
    op: Op,
    handle: RunHandle,
    progress: Arc<Mutex<(String, u32)>>, // stage, percent
    end: End,
}

pub struct Filters {
    pub installed: Option<Installed>,
    live: Option<Live>,
    pub shown: (String, u32), // the progress on screen
    /// The last operation's result, and whether it is a warning.
    pub note: Option<(String, bool)>,
    pub slot: Slot,
    pub closing: bool,
    poll: Option<Task<()>>,
}

impl Filters {
    pub fn new(tools: &Tools, slot: Slot) -> Filters {
        let installed = if cfg!(windows) { installed(tools) } else { None };
        Filters { installed, live: None, shown: Default::default(), note: None, slot, closing: false, poll: None }
    }

    pub fn op(&self) -> Option<Op> {
        self.live.as_ref().map(|l| l.op)
    }

    /// An operation asked for by a click is running: Start waits for it.
    pub fn clicked(&self) -> bool {
        self.op().is_some_and(|op| op != Op::Check)
    }

    pub fn cancel(&self) {
        if let Some(l) = &self.live {
            l.handle.control.cancel();
        }
    }
}

/// The text for the row after an operation, and whether it is a warning. None: the worker panicked.
fn note(op: Op, end: Option<&Result<Outcome, Error>>) -> Option<(String, bool)> {
    let auto = op == Op::Check;
    let (text, warn) = match end {
        Some(Err(Error::Cancelled)) => return None,
        Some(Ok(Outcome::Busy)) => ("Another Synmux window is updating", false),
        Some(Ok(_)) if op == Op::GoBack => ("Went back", false),
        Some(Ok(Outcome::UpToDate | Outcome::Skipped)) => ("Up to date", false),
        Some(Ok(Outcome::Installed { .. })) if op == Op::Install => ("Installed", false),
        Some(Ok(Outcome::Installed { .. })) => ("Updated", false),
        Some(Err(Error::Failed(m))) if !auto => return Some((m.lines().collect::<Vec<_>>().join(" "), true)),
        Some(Err(Error::Failed(m))) if m.starts_with("The new engine failed its self-test") => {
            ("The new engine failed its self-test; the current one stays", false)
        }
        Some(Err(Error::Failed(_))) => ("Could not check for updates", false),
        None if auto => ("Could not check for updates", false),
        None => ("The operation stopped unexpectedly", true),
    };
    Some((text.to_string(), warn))
}

impl MainWindow {
    /// At start and when a run ends: looks for updates when due. Never the first install.
    pub(super) fn auto_check(&mut self, cx: &mut Context<Self>) {
        // scripted UI runs (drive builds) never update the live install
        if cfg!(feature = "drive") && std::env::var_os("SYNMUX_HIDDEN").is_some() {
            return;
        }
        if !self.filters.closing && self.options.auto_update && self.filters.installed.is_some() && engine::check_due(&self.tools) {
            self.start_filters(Op::Check, cx);
        }
    }

    pub(super) fn start_filters(&mut self, op: Op, cx: &mut Context<Self>) {
        if !cfg!(windows) || self.running || self.filters.live.is_some() {
            return;
        }
        let control = Control::new();
        let finished = Arc::new(AtomicBool::new(false));
        let handle = RunHandle { control: control.clone(), finished: finished.clone() };
        *self.filters.slot.lock().unwrap() = Some(handle.clone());
        let first = match op {
            Op::GoBack => "Going back",
            _ => "Starting",
        };
        let progress = Arc::new(Mutex::new((first.to_string(), 0)));
        let end = End::default();
        let (tools, at, result) = (self.tools.clone(), progress.clone(), end.clone());
        std::thread::spawn(move || {
            let _done = Done(finished);
            let kind = if op == Op::Check { engine::Kind::Check } else { engine::Kind::Install };
            let r = match op {
                Op::GoBack => engine::rollback(&tools).map(|()| Outcome::UpToDate).map_err(Error::Failed),
                _ => engine::update(&tools, kind, &control, &mut |stage, f| {
                    *at.lock().unwrap() = (stage, (f * 100.) as u32);
                }),
            };
            let now = installed(&tools);
            *result.lock().unwrap() = Some((r, now));
        });
        self.filters.note = None;
        self.filters.shown = progress.lock().unwrap().clone();
        self.filters.live = Some(Live { op, handle, progress, end });
        // only while an operation is live
        self.filters.poll = Some(cx.spawn(async move |this, cx| loop {
            cx.background_executor().timer(Duration::from_millis(100)).await;
            match this.update(cx, |t, cx| t.poll_filters(cx)) {
                Ok(true) => {}
                _ => break,
            }
        }));
        cx.notify();
    }

    /// False: the operation is over.
    fn poll_filters(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(live) = &self.filters.live else { return false };
        if !live.handle.finished.load(Ordering::SeqCst) {
            let now = live.progress.lock().unwrap().clone();
            if now != self.filters.shown {
                self.filters.shown = now;
                cx.notify();
            }
            return true;
        }
        let op = live.op;
        let end = live.end.lock().ok().and_then(|mut e| e.take());
        self.filters.live = None;
        self.filters.note = note(op, end.as_ref().map(|e| &e.0));
        if let Some((_, now)) = end {
            self.filters.installed = now;
        }
        cx.notify();
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn automatic_checks_fail_quietly_and_clicks_warn() {
        let failed = |m: &str| Err(Error::Failed(m.into()));
        let text = |op, r: &Result<Outcome, Error>| note(op, Some(r)).unwrap();
        assert_eq!(text(Op::Check, &failed("Download failed")), ("Could not check for updates".into(), false));
        let test = failed("The new engine failed its self-test at plugins");
        assert_eq!(text(Op::Check, &test), ("The new engine failed its self-test; the current one stays".into(), false));
        assert_eq!(text(Op::Update, &failed("a\nb")), ("a b".into(), true));
        assert_eq!(text(Op::Check, &Ok(Outcome::Skipped)).0, "Up to date");
        let new = Ok(Outcome::Installed { version: "82".into() });
        assert_eq!((text(Op::Install, &new).0, text(Op::Check, &new).0), ("Installed".into(), "Updated".into()));
        assert_eq!(text(Op::Install, &Ok(Outcome::Busy)).0, "Another Synmux window is updating");
        assert_eq!(note(Op::Install, Some(&Err(Error::Cancelled))), None);
        assert!(note(Op::Install, None).unwrap().1);
    }
}
