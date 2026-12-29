// The filter engine's state in the window: what is installed, and the one operation on it or on the command-line
// tools, on its own thread.
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use gpui::{Context, Task};
use synmux_core::media::model::{AudioCodec, Row, VideoCodec};
use synmux_core::tools::engine::{self, Engine, Error, Outcome, Steps};
use synmux_core::convert::run::{self, Control};
use synmux_core::tools::pytorch;
use synmux_core::tools::tensorrt;
use synmux_core::tools::Tools;
use synmux_core::tools::updates::{self, cpu, Kind, Report, Status};

use super::{Asked, Dialog, Done, MainWindow, RunHandle, Slot};

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Op {
    Install,
    Update,
    /// The automatic check.
    Check,
    /// An update of the tools; `Kind::Check` is the automatic one.
    Tools(Kind),
    /// Apple's files for qaac, out of `Filters::itunes`.
    AppleFiles,
    TensorRt,
    TensorRtRemove,
    PyTorch,
    PyTorchRemove,
}

impl Op {
    /// It works on the command-line tools, not on the engine.
    pub fn tools(self) -> bool {
        matches!(self, Op::Tools(_) | Op::AppleFiles)
    }

    pub fn tensorrt(self) -> bool {
        matches!(self, Op::TensorRt | Op::TensorRtRemove)
    }

    pub fn pytorch(self) -> bool {
        matches!(self, Op::PyTorch | Op::PyTorchRemove)
    }
}

/// The installed engine as last read from the disk.
pub struct Installed {
    pub version: String,
    pub gpu: bool,
    pub vulkan: bool,
    /// The plugin that runs AI models is there.
    pub ort: bool,
    pub status: Status,
    /// When the last check was; 0: never.
    pub asked: u64,
}

fn installed(tools: &Tools) -> Option<Installed> {
    Engine::find(tools).map(|e| {
        let (status, asked) = engine::status(tools);
        Installed { version: e.version, gpu: e.gpu, vulkan: !e.vulkan.is_empty(), ort: e.ort, status, asked }
    })
}

/// The newest iTunes installer in `dir`, the Downloads folder, where a browser puts it: a file, not a link.
fn itunes_in(dir: &Path) -> Option<(PathBuf, String)> {
    let installers = std::fs::read_dir(dir).ok()?.flatten().filter_map(|e| {
        let name = e.file_name().into_string().ok()?;
        if !name.starts_with("iTunes64Setup") || !name.ends_with(".exe") || !e.file_type().ok()?.is_file() {
            return None;
        }
        let m = e.metadata().ok()?;
        (m.len() > 50_000_000).then_some((m.modified().ok()?, m.len(), e.path()))
    });
    let (time, size, path) = installers.max()?;
    let about = format!("{} ({} MB, {})", path.display(), size / 1_000_000, date(time));
    Some((path, about))
}

/// The day of `time` in UTC, as 2026-12-29.
fn date(time: SystemTime) -> String {
    // Howard Hinnant's civil_from_days: years that start in March, in eras of 400
    let days = time.duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs() / 86_400) + 719_468;
    let (era, doe) = (days / 146_097, days % 146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    format!("{}-{month:02}-{:02}", yoe + era * 400 + u64::from(month <= 2), doy - (153 * mp + 2) / 5 + 1)
}

/// What an operation returned.
enum Ran {
    Engine(Result<Outcome, Error>),
    Tools(Result<Report, Error>),
}

/// The result of an operation, the engine installed after it and what the rows of its tools show; None until then, or
/// after a panic.
type End = Arc<Mutex<Option<(Ran, Option<Installed>, Rows)>>>;

/// Tools read again, and the iTunes installer in Downloads if one of them needs it.
type Rows = (Vec<updates::Item>, Option<(PathBuf, String)>);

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
    /// The same for the tools.
    pub tools_note: Option<(String, bool)>,
    /// The iTunes installer last chosen.
    pub itunes: PathBuf,
    /// It is the one found in Downloads, not one chosen in the dialog.
    itunes_found: bool,
    /// The installer in Downloads and what is said of it, while qaac needs Apple's files.
    pub found: Option<(PathBuf, String)>,
    pub slot: Slot,
    pub closing: bool,
    poll: Option<Task<()>>,
    pub script_saving: bool,
    /// Why the last save of the rows as a script failed.
    pub script_error: Option<String>,
    /// The chosen script's file was not there when last looked for.
    pub script_gone: bool,
    /// The AI models' files that were not there.
    pub model_gone: Vec<PathBuf>,
    /// Those that need PyTorch models, which were not there.
    pub model_no_pytorch: Vec<PathBuf>,
    /// What there is of TensorRT; None: not offered, or not looked at yet.
    pub tensorrt: Option<tensorrt::State>,
    /// Like `note`, for TensorRT.
    pub tensorrt_note: Option<(String, bool)>,
    /// The same two for PyTorch models.
    pub pytorch: Option<pytorch::State>,
    pub pytorch_note: Option<(String, bool)>,
}

impl Filters {
    pub fn new(tools: &Tools, slot: Slot) -> Filters {
        let installed = installed(tools);
        Filters {
            installed,
            live: None,
            shown: Default::default(),
            note: None,
            tools_note: None,
            itunes: PathBuf::new(),
            itunes_found: false,
            found: None,
            slot,
            closing: false,
            poll: None,
            script_saving: false,
            script_error: None,
            script_gone: false,
            model_gone: Vec::new(),
            model_no_pytorch: Vec::new(),
            tensorrt: None,
            tensorrt_note: None,
            pytorch: None,
            pytorch_note: None,
        }
    }

    pub fn op(&self) -> Option<Op> {
        self.live.as_ref().map(|l| l.op)
    }

    /// The live operation's stage, with its percentage.
    pub fn progress(&self) -> Option<String> {
        self.live.as_ref()?;
        let (stage, percent) = &self.shown;
        Some(format!("{stage} {percent}%"))
    }

    /// An operation asked for by a click is running: Start waits for it.
    pub fn clicked(&self) -> bool {
        self.op().is_some_and(|op| !matches!(op, Op::Check | Op::Tools(Kind::Check)))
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
        Some(Ok(_)) if matches!(op, Op::TensorRtRemove | Op::PyTorchRemove) => ("Removed", false),
        Some(Ok(Outcome::UpToDate | Outcome::Skipped)) => ("Up to date", false),
        Some(Ok(Outcome::Installed { .. })) if matches!(op, Op::Install | Op::TensorRt | Op::PyTorch) => ("Installed", false),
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

/// `note` for an operation on the tools.
fn tools_note(op: Op, end: Option<&Ran>) -> Option<(String, bool)> {
    let auto = op == Op::Tools(Kind::Check);
    let line = |m: &str| m.lines().collect::<Vec<_>>().join(" ");
    let (text, warn) = match end {
        Some(Ran::Tools(Err(Error::Cancelled))) => return None,
        Some(Ran::Tools(Ok(r))) if r.busy => ("Another Synmux window is updating".to_string(), false),
        Some(Ran::Tools(Ok(r))) => {
            let failed = r.tools.iter().find_map(|(t, o)| match o {
                updates::Outcome::Failed(m) => Some((t.name(), m)),
                _ => None,
            });
            let new: Vec<_> = r
                .tools
                .iter()
                .filter_map(|(t, o)| match o {
                    updates::Outcome::Updated { version } => Some((t.name(), version)),
                    _ => None,
                })
                .collect();
            match failed {
                Some((name, m)) if auto && m.starts_with("The new ") => (format!("The new {name} failed; the current one stays"), false),
                Some(_) if auto => ("Could not check for updates".to_string(), false),
                Some((name, m)) if m.starts_with(name) || m.starts_with("The new ") => (line(m), true),
                Some((name, m)) => (format!("{name}: {}", line(m)), true),
                None if op == Op::AppleFiles => ("qaac has Apple's files".to_string(), false),
                None => match new.as_slice() {
                    [] => ("Up to date".to_string(), false),
                    [(name, version)] if matches!(op, Op::Tools(Kind::One(_))) => (format!("Installed {name} {version}"), false),
                    _ => (format!("{} updated", new.len()), false),
                },
            }
        }
        Some(Ran::Tools(Err(Error::Failed(m)))) if !auto => (line(m), true),
        None if !auto => ("The operation stopped unexpectedly".to_string(), true),
        _ => ("Could not check for updates".to_string(), false),
    };
    Some((text, warn))
}

/// The days since a check, after the first.
fn age(asked: u64, now: u64) -> String {
    match now.saturating_sub(asked) / 86_400 {
        0 => String::new(),
        1 => ", checked 1 day ago".to_string(),
        n => format!(", checked {n} days ago"),
    }
}

/// What a row says about its version.
pub(super) fn status_text(status: &Status, asked: u64, now: u64) -> String {
    match status {
        Status::Unknown => "Not checked yet".to_string(),
        Status::Current => format!("Up to date{}", age(asked, now)),
        Status::Newer(v) => format!("{v} available"),
        Status::Skipped(v) if v.is_empty() => "Newer version skipped".to_string(),
        Status::Skipped(v) => format!("{v} skipped"),
        Status::Misfit => "For another processor".to_string(),
    }
}

/// One line for all that is installed, and whether to highlight it. None: nothing is.
pub(super) fn summary<'a>(all: impl IntoIterator<Item = (&'a Status, u64)>, now: u64) -> Option<(String, bool)> {
    let (all, asked): (Vec<&Status>, Vec<u64>) = all.into_iter().unzip();
    let age = age(asked.into_iter().min().unwrap_or(0), now);
    let newer = all.iter().filter(|s| matches!(s, Status::Newer(_))).count();
    let skipped = all.iter().filter(|s| matches!(s, Status::Skipped(_))).count();
    let unknown = all.iter().filter(|s| matches!(s, Status::Unknown)).count();
    // only x265 can be
    let misfit = all.iter().any(|s| matches!(s, Status::Misfit));
    let text = match newer {
        _ if all.is_empty() => return None,
        _ if misfit => "x265 is for another processor".to_string(),
        1 => "1 update available".to_string(),
        2.. => format!("{newer} updates available"),
        0 if unknown == all.len() => "Not checked yet".to_string(),
        0 if unknown > 0 => format!("{unknown} not checked yet"),
        0 if skipped > 0 => format!("Up to date, {skipped} skipped{age}"),
        0 => format!("Everything is up to date{age}"),
    };
    Some((text, newer > 0 || misfit))
}

impl MainWindow {
    /// At start and when a run ends: looks for updates when due, for the engine and then for the tools. Never the
    /// first install.
    pub(super) fn auto_check(&mut self, cx: &mut Context<Self>) {
        if self.counting() {
            return;
        }
        // scripted UI runs (drive builds) never update the live install, nor do captures as another processor
        if cfg!(feature = "drive") && (std::env::var_os("SYNMUX_HIDDEN").is_some() || std::env::var_os("SYNMUX_CPU").is_some()) {
            return;
        }
        if !self.filters.closing && self.shown.auto_update && self.filters.installed.is_some() && engine::check_due(&self.tools) {
            self.start_filters(Op::Check, cx);
        } else {
            self.auto_check_tools(cx);
        }
    }

    /// At start, after `auto_check`, whatever "Update automatically" says: removes the old versions still left, off
    /// the UI thread. A check that is running does it itself.
    pub(super) fn clean_old(&self, cx: &mut Context<Self>) {
        if (cfg!(feature = "drive") && std::env::var_os("SYNMUX_HIDDEN").is_some()) || self.filters.live.is_some() {
            return;
        }
        let tools = self.tools.clone();
        cx.background_executor()
            .spawn(async move {
                updates::clean(&tools);
                engine::clean(&tools);
                tensorrt::clean(&tools);
                pytorch::clean(&tools);
            })
            .detach();
    }

    fn auto_check_tools(&mut self, cx: &mut Context<Self>) {
        if !self.counting() && !self.filters.closing && self.shown.auto_update && updates::check_due(&self.tools) {
            self.start_filters(Op::Tools(Kind::Check), cx);
        }
    }

    /// Reads what there is of each tool, off the UI thread: it runs programs.
    pub(super) fn read_tools(&mut self, cx: &mut Context<Self>) {
        self.listing += 1;
        let (number, tools) = (self.listing, self.tools.clone());
        cx.spawn(async move |this, cx| {
            let read = async move {
                let items = updates::list(&tools, &Control::new());
                let needs = items.iter().any(|i| i.needs_files);
                let found = needs.then(|| itunes_in(&dirs::download_dir()?)).flatten();
                (items, found)
            };
            let (items, found) = cx.background_executor().spawn(read).await;
            this.update(cx, |t, cx| {
                // a later read may be on its way
                if t.listing == number {
                    // only running qaac tells that AAC cannot be made
                    let lacking = items.iter().any(|i| i.needs_files || i.needs_wine);
                    t.audio_formats = AudioCodec::installed(&t.tools);
                    t.audio_formats.retain(|c| *c != AudioCodec::Aac || !lacking);
                    t.filters.found = found;
                    t.tool_items = Some(items);
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
    }

    /// Looks what there is of TensorRT and PyTorch models, off the UI thread: TensorRT's runs the engine's Python.
    pub(super) fn read_tensorrt(&mut self, cx: &mut Context<Self>) {
        let tools = self.tools.clone();
        cx.spawn(async move |this, cx| {
            // PyTorch's first: it only looks at files
            let at = tools.clone();
            let pth = cx.background_executor().spawn(async move { pytorch::status(&at) }).await;
            this.update(cx, |t, cx| {
                t.filters.pytorch = pth;
                cx.notify();
            })
            .ok();
            let state = cx.background_executor().spawn(async move { tensorrt::status(&tools) }).await;
            this.update(cx, |t, cx| {
                t.filters.tensorrt = state;
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Looks whether the chosen script is still there, off the UI thread: never while drawing.
    pub(super) fn check_script(&mut self, cx: &mut Context<Self>) {
        let Some(path) = self.shown.filters.script.clone() else { return };
        cx.spawn(async move |this, cx| {
            let at = path.clone();
            let gone = cx.background_executor().spawn(async move { !at.is_file() }).await;
            this.update(cx, |t, cx| {
                if t.shown.filters.script.as_ref() == Some(&path) {
                    t.filters.script_gone = gone;
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
    }

    /// The footer's word about a script that is gone is over once another is chosen or it is removed.
    pub(super) fn forget_script_gone(&mut self) {
        self.filters.script_gone = false;
        if self.message.starts_with("The script is gone") {
            self.message.clear();
        }
    }

    /// Looks whether the chosen AI models are still there and can be opened, like `check_script`.
    pub(super) fn check_model_file(&mut self, cx: &mut Context<Self>) {
        let f = &self.shown.filters;
        for path in [&f.model, &f.model2].into_iter().flatten().cloned().collect::<Vec<_>>() {
            let tools = self.tools.clone();
            cx.spawn(async move |this, cx| {
                let at = path.clone();
                let (gone, unopened) = cx.background_executor().spawn(async move { (!at.is_file(), run::pytorch_ready(&tools, &at).is_err()) }).await;
                this.update(cx, |t, cx| {
                    let f = &t.shown.filters;
                    if [&f.model, &f.model2].into_iter().flatten().any(|p| *p == path) {
                        t.filters.model_gone.retain(|p| *p != path);
                        t.filters.model_no_pytorch.retain(|p| *p != path);
                        if unopened {
                            t.filters.model_no_pytorch.push(path.clone());
                        }
                        if gone {
                            t.filters.model_gone.push(path);
                        }
                        cx.notify();
                    }
                })
                .ok();
            })
            .detach();
        }
    }

    pub(super) fn forget_model_gone(&mut self) {
        let f = &self.shown.filters;
        self.filters.model_gone.retain(|p| [&f.model, &f.model2].into_iter().flatten().any(|m| m == p));
        if self.message.starts_with("The model is gone") || self.message.starts_with("Install PyTorch models") {
            self.message.clear();
        }
    }

    /// What the model dialog of `row` answered.
    pub(super) fn picked_model(&mut self, asked: &Asked, row: Row, path: PathBuf, cx: &mut Context<Self>) {
        self.forget_model_gone();
        self.answer(asked, |o| o.filters.set_model(row, path));
        self.check_model_file(cx);
        cx.notify();
    }

    pub(super) fn picked_itunes(&mut self, path: PathBuf, found: bool, cx: &mut Context<Self>) {
        // a conversion or an update may have begun while the dialog was open
        if self.running || self.filters.live.is_some() {
            self.filters.tools_note = Some(("Synmux was busy: choose the installer again when it is done".to_string(), true));
            return cx.notify();
        }
        self.filters.itunes = path;
        self.filters.itunes_found = found;
        self.start_filters(Op::AppleFiles, cx);
    }

    /// What a script dialog answered.
    pub(super) fn picked_script(&mut self, asked: Asked, what: Dialog, path: PathBuf, cx: &mut Context<Self>) {
        self.filters.script_error = None;
        self.forget_script_gone();
        if !matches!(what, Dialog::SaveScript) {
            self.answer(&asked, |o| o.filters.script = Some(path));
            self.check_script(cx);
            cx.notify();
            return;
        }
        // writing runs the engine: off the UI thread
        let (tools, filters) = (self.tools.clone(), asked.base.filters.clone());
        self.filters.script_saving = true;
        cx.spawn(async move |this, cx| {
            let at = path.clone();
            let done = cx.background_executor().spawn(async move { run::write_script(&tools, &filters, &at) }).await;
            this.update(cx, |t, cx| {
                t.filters.script_saving = false;
                // what the tab says about a script is about the source it shows
                let shown = t.opts_for == asked.shown;
                match done {
                    Ok(()) => {
                        t.answer(&asked, |o| o.filters.script = Some(path));
                        if shown {
                            t.filters.script_gone = false;
                        }
                    }
                    Err(e) if shown => t.filters.script_error = Some(e.lines().collect::<Vec<_>>().join(" ")),
                    Err(_) => {}
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
        cx.notify();
    }

    pub(super) fn start_filters(&mut self, op: Op, cx: &mut Context<Self>) {
        if self.running || self.filters.live.is_some() {
            return;
        }
        let clicked = !matches!(op, Op::Check | Op::Tools(Kind::Check));
        if clicked {
            self.cancel_ending();
            self.message.clear(); // the footer has the progress to show
            // the preview is paused meanwhile: its worker must not start the filters again
            if let Some(r) = self.preview_slot.lock().unwrap().as_ref() {
                r.control.cancel();
            }
        }
        let control = Control::new();
        let finished = Arc::new(AtomicBool::new(false));
        let handle = RunHandle { control: control.clone(), finished: finished.clone() };
        *self.filters.slot.lock().unwrap() = Some(handle.clone());
        let progress = Arc::new(Mutex::new(("Starting".to_string(), 0)));
        let end = End::default();
        let (tools, kept, at, result) = (self.tools.clone(), self.kept.clone(), progress.clone(), end.clone());
        let (itunes, found) = (self.filters.itunes.clone(), self.filters.itunes_found);
        std::thread::spawn(move || {
            let _done = Done(finished);
            let tools = tools; // let go of before the end is told
            if clicked {
                kept.end();
            }
            let kind = if op == Op::Check { engine::Kind::Check } else { engine::Kind::Install };
            let mut report = |stage, f: f32| *at.lock().unwrap() = (stage, (f * 100.) as u32);
            let r = match op {
                Op::Tools(kind) => Ran::Tools(updates::update(&tools, kind, &control, &mut report)),
                // Windows can tell whose a file is that no one chose
                Op::AppleFiles if cfg!(windows) && found && !engine::Real.apple(&itunes) => Ran::Tools(Err(Error::Failed(
                    "The iTunes installer in Downloads is not signed by Apple: download it again".into(),
                ))),
                Op::AppleFiles => Ran::Tools(updates::apple_files(&tools, &itunes, &control, &mut report)),
                Op::TensorRt => Ran::Engine(tensorrt::install(&tools, &control, &mut report)),
                Op::TensorRtRemove => Ran::Engine(tensorrt::remove(&tools)),
                Op::PyTorch => Ran::Engine(pytorch::install(&tools, &control, &mut report)),
                Op::PyTorchRemove => Ran::Engine(pytorch::remove(&tools)),
                _ => Ran::Engine(engine::update(&tools, kind, &control, &mut report)),
            };
            let now = installed(&tools);
            // the rows of these change with the note: reading all the tools takes longer
            let changed: Vec<_> = match (&r, op) {
                (Ran::Tools(Ok(r)), _) if r.busy => Vec::new(),
                (Ran::Tools(Ok(_)), Op::AppleFiles) => vec![updates::Tool::Qaac],
                // also when nothing was newer: it was checked, and qaac may have got its Wine
                (Ran::Tools(Ok(_)), Op::Tools(Kind::One(t))) => vec![t],
                (Ran::Tools(Ok(r)), _) => r.tools.iter().filter(|(_, o)| matches!(o, updates::Outcome::Updated { .. })).map(|(t, _)| *t).collect(),
                _ => Vec::new(),
            };
            let mut items = updates::list_of(&tools, &changed, &control);
            // a read that was cancelled may be wrong
            if control.cancelled() {
                items.clear();
            }
            let found = items.iter().any(|i| i.needs_files).then(|| itunes_in(&dirs::download_dir()?)).flatten();
            *result.lock().unwrap() = Some((r, now, (items, found)));
        });
        if op.tools() {
            self.filters.tools_note = None;
        } else if op.tensorrt() {
            self.filters.tensorrt_note = None;
        } else if op.pytorch() {
            self.filters.pytorch_note = None;
        } else {
            self.filters.note = None;
        }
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
        let cancelled = live.handle.control.cancelled();
        let end = live.end.lock().ok().and_then(|mut e| e.take());
        self.filters.live = None;
        let ran = end.as_ref().map(|e| &e.0);
        if op.tools() {
            self.filters.tools_note = tools_note(op, ran);
            // also after a failure or a cancel: some tools may have changed
            let before = std::mem::replace(&mut self.tools, Tools::find());
            if self.tools.ffmpeg != before.ffmpeg || self.tools.nvencc != before.nvencc || self.tools.vceencc != before.vceencc || self.tools.qsvencc != before.qsvencc {
                self.find_hardware(cx);
            }
            self.missing = super::lacked(&self.tools);
            self.software = VideoCodec::software(&self.tools, cpu());
            self.audio_formats = AudioCodec::installed(&self.tools);
            self.blocked = !self.tools.missing_required().is_empty();
            // the window held the versions a clicked update replaced: they can go only now
            drop(before);
            if op != Op::Tools(Kind::Check) {
                let tools = self.tools.clone();
                cx.background_executor().spawn(async move { updates::clean(&tools) }).detach();
            }
            self.read_tools(cx);
        } else {
            let ran = ran.and_then(|r| match r {
                Ran::Engine(r) => Some(r),
                _ => None,
            });
            if op.tensorrt() {
                self.filters.tensorrt_note = note(op, ran);
            } else if op.pytorch() {
                self.filters.pytorch_note = note(op, ran);
            } else {
                self.filters.note = note(op, ran);
            }
            if self.settings {
                self.read_tensorrt(cx);
            }
            if op.pytorch() {
                self.check_model_file(cx);
            }
        }
        if let Some((_, now, (items, found))) = end {
            self.filters.installed = now;
            if items.iter().any(|i| i.needs_files) {
                self.filters.found = found;
            }
            for new in items {
                if let Some(item) = self.tool_items.iter_mut().flatten().find(|i| i.tool == new.tool) {
                    *item = new;
                }
            }
        }
        // off the settings page a failure would go unseen
        let said = match op {
            _ if op.tools() => &self.filters.tools_note,
            _ if op.tensorrt() => &self.filters.tensorrt_note,
            _ if op.pytorch() => &self.filters.pytorch_note,
            _ => &self.filters.note,
        };
        if let Some((text, true)) = said.as_ref().filter(|_| !self.settings) {
            self.message = text.clone();
        }
        if op == Op::Check && !cancelled {
            self.auto_check_tools(cx);
        }
        cx.notify();
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use synmux_core::tools::updates::Tool;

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

    #[test]
    fn a_row_says_its_state_and_the_days_since_the_check() {
        let day = 86_400;
        let text = |s: Status, ago| status_text(&s, 10 * day, 10 * day + ago);
        assert_eq!(text(Status::Unknown, 0), "Not checked yet");
        assert_eq!(text(Status::Current, day - 1), "Up to date");
        assert_eq!(text(Status::Current, day), "Up to date, checked 1 day ago");
        assert_eq!(text(Status::Current, 2 * day), "Up to date, checked 2 days ago");
        assert_eq!(status_text(&Status::Current, day, 0), "Up to date");
        assert_eq!(text(Status::Newer("2".into()), 0), "2 available");
        assert_eq!(text(Status::Skipped("2".into()), 0), "2 skipped");
        assert_eq!(text(Status::Skipped(String::new()), 0), "Newer version skipped");
    }

    #[test]
    fn the_summary_puts_updates_first_then_unknown_then_skipped() {
        let (unknown, current) = (Status::Unknown, Status::Current);
        let (newer, skipped) = (Status::Newer("2".into()), Status::Skipped("2".into()));
        let text = |all: &[&Status]| summary(all.iter().map(|s| (*s, 90_000)), 90_000);
        assert_eq!(text(&[]), None);
        assert_eq!(text(&[&newer, &unknown]), Some(("1 update available".into(), true)));
        assert_eq!(text(&[&newer, &current, &newer]), Some(("2 updates available".into(), true)));
        assert_eq!(text(&[&unknown, &unknown]), Some(("Not checked yet".into(), false)));
        assert_eq!(text(&[&unknown, &skipped]), Some(("1 not checked yet".into(), false)));
        assert_eq!(text(&[&current, &skipped]), Some(("Up to date, 1 skipped".into(), false)));
        assert_eq!(text(&[&current]), Some(("Everything is up to date".into(), false)));
        let misfit = Status::Misfit;
        assert_eq!(status_text(&misfit, 0, 0), "For another processor");
        assert_eq!(text(&[&newer, &misfit]), Some(("x265 is for another processor".into(), true)));
        let old = summary([(&current, 200_000), (&current, 90_000)], 200_000).unwrap().0;
        assert_eq!(old, "Everything is up to date, checked 1 day ago");
    }

    #[test]
    fn tool_updates_show_the_count_or_the_first_failure() {
        use updates::Outcome as O;
        let ran = |tools| Ran::Tools(Ok(Report { busy: false, tools }));
        let new = || O::Updated { version: "2".into() };
        let text = |kind, r: &Ran| tools_note(Op::Tools(kind), Some(r)).unwrap();
        let two = ran(vec![(Tool::X264, new()), (Tool::X265, new()), (Tool::Qaac, O::NotInstalled)]);
        assert_eq!(text(Kind::All, &two), ("2 updated".into(), false));
        assert_eq!(text(Kind::All, &ran(vec![(Tool::X264, O::Skipped)])).0, "Up to date");
        assert_eq!(text(Kind::One(Tool::X264), &ran(vec![(Tool::X264, new())])).0, "Installed x264 2");
        let failed = ran(vec![(Tool::X264, new()), (Tool::X265, O::Failed("Download\nfailed".into()))]);
        assert_eq!(text(Kind::All, &failed), ("x265: Download failed".into(), true));
        assert_eq!(text(Kind::Check, &failed), ("Could not check for updates".into(), false));
        assert_eq!(tools_note(Op::Tools(Kind::All), Some(&Ran::Tools(Err(Error::Cancelled)))), None);
    }

    #[test]
    fn the_newest_installer_in_downloads_is_found() {
        let dir = std::env::temp_dir().join(format!("synmux-itunes-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("iTunes64Setup-folder.exe")).unwrap();
        let put = |name: &str, size: u64, day: u64| {
            let file = std::fs::File::create(dir.join(name)).unwrap();
            file.set_len(size).unwrap();
            file.set_modified(UNIX_EPOCH + Duration::from_secs(day * 86_400)).unwrap();
        };
        put("iTunes64Setup.exe", 60_000_000, 100);
        put("iTunes64Setup (1).exe", 60_000_000, 20_816);
        put("iTunes64Setup-small.exe", 1000, 30_000);
        put("other.exe", 60_000_000, 30_000);
        #[cfg(unix)]
        std::os::unix::fs::symlink(dir.join("other.exe"), dir.join("iTunes64Setup-link.exe")).unwrap();
        let (path, about) = itunes_in(&dir).unwrap();
        assert_eq!(path, dir.join("iTunes64Setup (1).exe"));
        assert!(about.ends_with("(60 MB, 2026-12-29)"), "{about}");
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
