// The code window: the VapourSynth script of the rows it was opened for, the bar that asks before code not
// run is left, and what the main window does with that code. The editing is widgets::CodeBox.
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use gpui::{
    div, prelude::*, px, size, App, Bounds, Context, Entity, FocusHandle, Focusable, KeyDownEvent, Subscription, Task,
    TitlebarOptions, Window, WindowBounds, WindowOptions,
};
use synmux_core::batch::saved;
use synmux_core::batch::scripts::{self, Draft, Drafts};
use synmux_core::convert::run;
use synmux_core::filters::filter;
use synmux_core::media::model::{Deint, Filters, Kind, Rotate, State, VideoCodec, Crop};
use synmux_core::tools::Tools;

use super::{change_in, running, Entry, MainWindow, Tab, TabPrev};
use crate::app::frame;
use crate::app::theme::{self, Theme};
use crate::app::widgets::{self, Btn, CodeBox, CodeBoxEvent, TextBox};

/// After the last key, the text not run is kept.
const PAUSE: Duration = Duration::from_secs(1);
/// The largest file that is opened as code.
const LIMIT: u64 = 1 << 20;
/// Said when only some rows took a change.
const KEPT: &str = "Running, finished and removed videos keep their code";

/// What the window is opened for.
pub(super) struct Target {
    shown: Option<u64>,
    ids: Vec<u64>,
    video: String,
    script: Option<PathBuf>,
    filters: Filters,
    removed: Option<PathBuf>, // the script these rows had before it was removed
}

/// Whether the window for `old` has to take up `new`; with `changed` text, that is asked first.
fn reloads(old: &Target, new: &Target, changed: bool) -> bool {
    if new.ids != old.ids {
        return true;
    }
    match (&old.script, &new.script) {
        // the code was written from the rows' filters
        (None, None) => new.filters != old.filters,
        (was, is) => !changed && was != is,
    }
}

/// What waits for the answer about the code not run.
enum Then {
    Close,
    Open,
    Back,
    Rows(Target),
}

/// Code that can be brought back.
enum Offer {
    Draft(Draft),
    Removed(PathBuf),
}

/// The window's draft file, opened at its first write. The jobs are numbered as they are made: an older one never
/// lands after a newer one.
#[derive(Default)]
struct Keeper {
    drafts: Arc<Mutex<Option<Drafts>>>, // only one that did open
    seq: u64,
}

impl Keeper {
    /// `text`: None removes the draft.
    fn job(&mut self, folder: Option<PathBuf>, video: String, origin: Option<PathBuf>, text: Option<String>) -> impl FnOnce() -> Result<(), String> + Send + 'static {
        self.seq += 1;
        let (seq, drafts) = (self.seq, self.drafts.clone());
        move || {
            // nothing was ever written
            if seq == 1 && text.is_none() {
                return Ok(());
            }
            let folder = folder.ok_or("Cannot keep a draft: there is no folder for settings")?;
            let mut held = drafts.lock().unwrap_or_else(|e| e.into_inner());
            let drafts = match held.take() {
                Some(drafts) => held.insert(drafts),
                None => held.insert(Drafts::open(&folder)?),
            };
            match text {
                Some(text) => drafts.write(seq, &video, origin.as_deref(), &text),
                None => drafts.remove(seq),
            }
        }
    }
}

/// The rows that can take a script take it: not a running one, nor a finished one while a batch is live.
pub(super) fn script_rows(l: &mut Vec<Entry>, ids: &[u64], script: &Option<PathBuf>, live: bool) -> Vec<u64> {
    let takes = |e: &&Entry| ids.contains(&e.id) && !running(e) && !(live && matches!(e.state, State::Done { .. }));
    let took: Vec<u64> = l.iter().filter(takes).map(|e| e.id).collect();
    let new = |o: &synmux_core::media::model::Options| {
        let mut o = o.clone();
        o.filters.script.clone_from(script);
        o
    };
    change_in(l, &took, new, None, live);
    took
}

/// The row a Run selects for the preview: none while the main one took the code.
fn preview_row(main: Option<u64>, took: &[u64]) -> Option<u64> {
    took.first().copied().filter(|_| !main.is_some_and(|id| took.contains(&id)))
}

/// The engine's message as the window says it, and the line to mark.
fn said(message: &str) -> (String, Option<usize>) {
    let line = message.strip_prefix("Filters: script: line ").and_then(|r| r.split_once(": "));
    match line.and_then(|(n, said)| Some((n.parse::<usize>().ok()?, said))) {
        Some((n, said)) => (format!("Line {n}: {said}"), Some(n)),
        None => (message.to_string(), None),
    }
}

fn one_line(message: &str) -> String {
    message.lines().collect::<Vec<_>>().join(" ")
}

/// Whether a file's content is `text`, which has "\n" lines and no BOM.
fn same_text(file: &str, text: &str) -> bool {
    file.strip_prefix('\u{feff}').unwrap_or(file).replace("\r\n", "\n").replace('\r', "\n") == text
}

/// The steps of the rows that run before a script, as filter.py takes them.
fn before(f: &Filters, fps: Option<(u32, u32)>) -> String {
    let deint = match f.deint {
        Deint::Off => None,
        Deint::Ivtc => fps.is_none_or(filter::telecined).then_some("Inverse telecine"),
        Deint::Bwdif | Deint::Qtgmc => Some("Deinterlace"),
    };
    let rest = [(f.deblock, "Deblock"), (f.crop != Crop::Off, "Crop"), (f.rotate != Rotate::Off, "Rotate")];
    let steps: Vec<&str> = deint.into_iter().chain(rest.into_iter().filter_map(|(on, name)| on.then_some(name))).collect();
    if steps.is_empty() {
        "nothing".into()
    } else {
        steps.join(", ")
    }
}

fn name(path: &Path) -> String {
    path.file_name().unwrap_or_default().to_string_lossy().into_owned()
}

/// A script's text without a copy's last line, and the outside file it is from.
fn read(path: &Path) -> Result<(String, Option<PathBuf>), String> {
    let file = scripts::script_file(path);
    let failed = |e: std::io::Error| match e.kind() {
        std::io::ErrorKind::NotFound => format!("The script is gone: {}", name(path)),
        _ => format!("Cannot read {}: {e}", name(path)),
    };
    if std::fs::metadata(&file).map_err(failed)?.len() > LIMIT {
        return Err(format!("{} is over 1 MB", name(path)));
    }
    let text = String::from_utf8(std::fs::read(&file).map_err(failed)?).map_err(|_| format!("{} is not UTF-8 text", name(path)))?;
    let (body, origin) = scripts::split(&file, text.strip_prefix('\u{feff}').unwrap_or(&text));
    let origin = origin.or_else(|| (!scripts::is_copy(&file)).then(|| file.clone()));
    Ok((body.to_string(), origin))
}

/// The script of the rows as they are, by way of a temporary file.
fn generate(tools: &Tools, filters: &Filters) -> Result<(String, Option<PathBuf>), String> {
    static N: AtomicU32 = AtomicU32::new(0);
    let at = std::env::temp_dir().join(format!("synmux-code-{}-{}.vpy", std::process::id(), N.fetch_add(1, Ordering::Relaxed)));
    let text = run::write_script(tools, filters, &at).and_then(|()| read(&at));
    let _ = std::fs::remove_file(&at);
    Ok((text?.0, None))
}

/// The file a Run gives the rows: the outside one while the text is still its own, else a copy.
fn keep(folder: Option<&Path>, text: &str, origin: Option<&Path>) -> Result<PathBuf, String> {
    if let Some(origin) = origin.filter(|o| std::fs::read_to_string(o).is_ok_and(|f| same_text(&f, text))) {
        return Ok(origin.to_path_buf());
    }
    scripts::store(folder.ok_or("Cannot save the code: there is no folder for settings")?, text, origin)
}

/// Whether a Run's file could not be opened again; a copy has a last line naming `origin`.
fn too_big(text: &str, origin: Option<&Path>) -> bool {
    (text.len() + origin.map_or(0, |o| o.as_os_str().len() + 32)) as u64 > LIMIT
}

/// Save as...: never into the app's own folder, whose files rows point at.
fn save_as(folder: Option<&Path>, to: &Path, text: &str) -> Result<(), String> {
    let real = |p: &Path| std::fs::canonicalize(p).ok();
    if folder.and_then(real).is_some_and(|f| to.parent().and_then(real) == Some(f)) {
        return Err("Choose another folder: this one is the app's".into());
    }
    saved::write(to, text).map_err(|e| format!("Cannot save {}: {e}", name(to)))
}

pub struct CodeWindow {
    main: Entity<MainWindow>,
    tools: Tools,
    folder: Option<PathBuf>, // of the app's scripts and drafts
    target: Target,
    code: Entity<CodeBox>,
    find_box: Entity<TextBox>,
    finding: Option<bool>,   // the find bar is open; false: nothing was found
    base: String,            // the text as it was loaded or last run
    loads: u64,
    loading: bool,
    busy: bool, // a Run is writing
    error: Option<String>,
    note: Option<String>,
    copy_of: Option<PathBuf>,                  // the last Run left this file as it was
    ran: Option<(u64, Option<u64>, PathBuf)>, // the last Run: its number, the source shown, the file
    ask: Option<Then>,
    offers: Vec<Offer>,
    keeper: Keeper,
    draft_error: Option<String>,
    pause: Option<Task<()>>,
    focus: FocusHandle,
    _subscriptions: [Subscription; 4],
}

impl CodeWindow {
    fn new(main: Entity<MainWindow>, tools: Tools, target: Target, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let code = cx.new(|cx| CodeBox::new(window, cx));
        let find_box = cx.new(|cx| {
            let mut b = TextBox::new(window, cx);
            b.configure("Find".into(), "Find".into(), true);
            b
        });
        let focus = cx.focus_handle();
        window.focus(&focus, cx);
        let subscriptions = [
            cx.observe_in(&main, window, |t, main, _, cx| {
                if let Some(said) = main.update(cx, |m, _| m.code_said.take()) {
                    t.result(said, cx);
                }
                cx.notify();
            }),
            cx.observe_window_appearance(window, |_, window, cx| {
                Theme::system_changed(window, cx);
                window.defer(cx, |window, cx| theme::apply_caption(window, cx));
                cx.notify();
            }),
            cx.subscribe(&code, |t, _, e: &CodeBoxEvent, cx| {
                if matches!(e, CodeBoxEvent::Changed) {
                    t.note = None;
                    t.pause = Some(cx.spawn(async move |this, cx| {
                        cx.background_executor().timer(PAUSE).await;
                        this.update(cx, |t, cx| t.save(cx)).ok();
                    }));
                }
                cx.notify();
            }),
            cx.observe(&find_box, |_, _, cx| cx.notify()),
        ];
        let folder = scripts::folder();
        if let Some(folder) = folder.clone() {
            cx.spawn(async move |this, cx| {
                let found = cx.background_executor().spawn(async move { scripts::drafts(&folder) }).await;
                this.update(cx, |t, cx| {
                    t.offers.extend(found.into_iter().map(Offer::Draft));
                    cx.notify();
                })
                .ok();
            })
            .detach();
        }
        let first = Target { shown: None, ids: Vec::new(), video: String::new(), script: None, filters: Filters::default(), removed: None };
        let mut this = CodeWindow {
            main,
            tools,
            folder,
            target: first,
            code,
            find_box,
            finding: None,
            base: String::new(),
            loads: 0,
            loading: false,
            busy: false,
            error: None,
            note: None,
            copy_of: None,
            ran: None,
            ask: None,
            offers: Vec::new(),
            keeper: Keeper::default(),
            draft_error: None,
            pause: None,
            focus,
            _subscriptions: subscriptions,
        };
        this.load(target, window, cx);
        this
    }

    fn title(&self) -> String {
        format!("Synmux code - {}", self.target.video)
    }

    fn changed(&self, cx: &App) -> bool {
        self.code.read(cx).text() != self.base
    }

    /// The outside file the text is from.
    fn origin(&self, cx: &App) -> Option<PathBuf> {
        self.code.read(cx).source().map(Path::to_path_buf)
    }

    fn draft_job(&mut self, cx: &App) -> impl FnOnce() -> Result<(), String> + Send + 'static {
        self.pause = None;
        let text = self.changed(cx).then(|| self.code.read(cx).text().to_string());
        let origin = self.origin(cx);
        self.keeper.job(self.folder.clone(), self.target.video.clone(), origin, text)
    }

    /// Keeps the text not run, or removes the draft when there is none.
    fn save(&mut self, cx: &mut Context<Self>) {
        let job = self.draft_job(cx);
        cx.spawn(async move |this, cx| {
            let end = cx.background_executor().spawn(async move { job() }).await;
            this.update(cx, |t, cx| {
                t.draft_error = end.err();
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// The same, before the window or the app goes.
    fn save_now(&mut self, cx: &App) -> bool {
        let end = self.draft_job(cx)();
        if let Err(e) = &end {
            eprintln!("{e}");
        }
        self.draft_error = end.err();
        self.draft_error.is_none()
    }

    /// The window was asked to close: code not run is asked about once.
    fn may_close(&mut self, cx: &mut Context<Self>) -> bool {
        if self.changed(cx) && !matches!(self.ask, Some(Then::Close)) {
            self.ask = Some(Then::Close);
            cx.notify();
            return false;
        }
        // stays open rather than lose the text
        if !self.save_now(cx) && self.changed(cx) {
            cx.notify();
            return false;
        }
        true
    }

    /// Edit code... while the window is there.
    fn wants(&mut self, target: Target, window: &mut Window, cx: &mut Context<Self>) {
        let changed = self.changed(cx);
        if self.busy || !reloads(&self.target, &target, changed) {
            return;
        }
        if changed {
            self.ask = Some(Then::Rows(target));
            cx.notify();
        } else {
            self.load(target, window, cx);
        }
    }

    /// Shows the code of `target`: its script, or one written from its rows. The text before it was run or discarded.
    fn load(&mut self, target: Target, window: &mut Window, cx: &mut Context<Self>) {
        self.loads += 1;
        self.loading = true;
        (self.error, self.note, self.copy_of, self.ran, self.ask) = (None, None, None, None, None);
        self.base.clear();
        self.code.update(cx, |c, cx| {
            c.set_text("", window, cx);
            c.set_enabled(false, cx);
        });
        self.save(cx);
        self.offers.retain(|o| matches!(o, Offer::Draft(_)));
        self.offers.extend(target.removed.clone().map(Offer::Removed));
        let (script, filters, shown) = (target.script.clone(), target.filters.clone(), target.shown);
        self.target = target;
        window.set_window_title(&self.title());
        let written = script.is_none();
        if written {
            self.main.update(cx, |m, cx| {
                (m.filters.script_saving, m.filters.script_error) = (true, None);
                cx.notify();
            });
        }
        let (main, tools, load) = (self.main.clone(), self.tools.clone(), self.loads);
        cx.spawn_in(window, async move |this, cx| {
            let end = cx.background_executor().spawn(async move { script.map_or_else(|| generate(&tools, &filters), |p| read(&p)) }).await;
            if written {
                main.update(cx, |m, cx| {
                    m.filters.script_saving = false;
                    if let Err(e) = &end {
                        if m.opts_for == shown {
                            m.filters.script_error = Some(one_line(e));
                        }
                    }
                    cx.notify();
                });
            }
            this.update_in(cx, |t, window, cx| {
                if t.loads != load {
                    return;
                }
                t.loading = false;
                t.code.update(cx, |c, cx| {
                    c.set_enabled(true, cx);
                    if let Ok((text, _)) = &end {
                        c.set_text(text, window, cx);
                    }
                });
                match end {
                    Ok((_, origin)) => {
                        t.base = t.code.read(cx).text().to_string();
                        t.code.update(cx, |c, _| c.set_source(origin));
                        let focus = t.code.focus_handle(cx);
                        window.focus(&focus, cx);
                    }
                    Err(e) => t.error = Some(one_line(&e)),
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn can_run(&self, cx: &App) -> bool {
        !self.loading && !self.busy && !self.code.read(cx).text().trim().is_empty()
    }

    fn run(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.can_run(cx) {
            return;
        }
        if too_big(self.code.read(cx).text(), self.code.read(cx).source()) {
            (self.error, self.ask) = (Some("The code is over 1 MB".into()), None);
            return cx.notify();
        }
        self.busy = true;
        (self.error, self.note) = (None, None);
        self.code.update(cx, |c, cx| c.mark_line(None, cx));
        self.main.update(cx, |m, cx| {
            m.filters.script_saving = true;
            cx.notify();
        });
        let (folder, origin, text) = (self.folder.clone(), self.origin(cx), self.code.read(cx).text().to_string());
        let main = self.main.clone();
        cx.spawn_in(window, async move |this, cx| {
            let (end, text, origin) = cx
                .background_executor()
                .spawn(async move { (keep(folder.as_deref(), &text, origin.as_deref()), text, origin) })
                .await;
            main.update(cx, |m, cx| {
                m.filters.script_saving = false;
                cx.notify();
            });
            this.update_in(cx, |t, window, cx| {
                t.busy = false;
                match end {
                    Ok(path) => t.give(path, text, origin, window, cx),
                    Err(e) => (t.error, t.ask) = (Some(e), None),
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// The file is written: the rows take it, and only then is the text no longer a draft.
    fn give(&mut self, path: PathBuf, text: String, origin: Option<PathBuf>, window: &mut Window, cx: &mut Context<Self>) {
        let ids = self.target.ids.clone();
        match self.main.update(cx, |m, cx| m.run_code(&ids, path.clone(), cx)) {
            Err(why) => (self.note, self.ask) = (Some(why.into()), None),
            Ok((took, number, shown)) => {
                self.note = (took < ids.len()).then(|| KEPT.into());
                self.copy_of = origin.filter(|o| *o != path);
                self.ran = Some((number, shown, path.clone()));
                self.base = text;
                self.target.script = Some(path);
                let then = self.ask.take();
                self.save(cx);
                // typed during the write: nothing is left behind
                if let Some(then) = then.filter(|_| !self.changed(cx)) {
                    self.proceed(then, window, cx);
                }
            }
        }
    }

    /// How the preview's request for a Run's file ended.
    fn result(&mut self, (number, shown, path, error): (u64, Option<u64>, PathBuf, Option<String>), cx: &mut Context<Self>) {
        if self.ran != Some((number, shown, path)) {
            return;
        }
        let (error, line) = error.map(|e| said(&e)).map_or((None, None), |(e, line)| (Some(e), line));
        self.error = error;
        self.code.update(cx, |c, cx| c.mark_line(line, cx));
    }

    /// What was asked for, with the text run or discarded.
    fn proceed(&mut self, then: Then, window: &mut Window, cx: &mut Context<Self>) {
        match then {
            Then::Close => {
                self.base = self.code.read(cx).text().to_string();
                self.save_now(cx);
                window.remove_window();
            }
            Then::Open => self.open(window, cx),
            Then::Back => self.back(window, cx),
            Then::Rows(target) => self.load(target, window, cx),
        }
    }

    /// Goes on with `then`, after asking when there is code not run.
    fn leave_for(&mut self, then: Then, window: &mut Window, cx: &mut Context<Self>) {
        if self.changed(cx) {
            self.ask = Some(then);
            cx.notify();
        } else {
            self.proceed(then, window, cx);
        }
    }

    fn back(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (ids, script) = (self.target.ids.clone(), self.target.script.clone());
        let refused = self.main.update(cx, |m, cx| {
            let Some(took) = m.set_script(&ids, None, cx) else { return Some(m.script_refusal(&ids)) };
            // this window closes: the main one says it
            if took.len() < ids.len() {
                m.message = KEPT.into();
            }
            if let Some(script) = script {
                m.removed.push((ids.clone(), script));
            }
            None
        });
        match refused {
            Some(why) => self.note = Some(why.into()),
            None => self.proceed(Then::Close, window, cx),
        }
        cx.notify();
    }

    /// A file dialog, with the main window's others held off until it is answered.
    fn dialog(&mut self, save: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.main.read(cx).browsing {
            return;
        }
        // scripted UI runs answer it themselves (`pick:PATH`)
        #[cfg(feature = "drive")]
        let given = crate::app::drive::PICK.lock().unwrap().take();
        #[cfg(not(feature = "drive"))]
        let given: Option<PathBuf> = None;
        let dialog = given.is_none().then(|| rfd::AsyncFileDialog::new().set_parent(&*window).add_filter("VapourSynth script", &["vpy"]));
        self.main.update(cx, |m, _| m.browsing = true);
        let (main, folder, text) = (self.main.clone(), self.folder.clone(), self.code.read(cx).text().to_string());
        cx.spawn_in(window, async move |this, cx| {
            let picked = match dialog {
                Some(d) if save => d.save_file().await.map(|f| f.path().to_path_buf()),
                Some(d) => d.pick_file().await.map(|f| f.path().to_path_buf()),
                None => given,
            };
            main.update(cx, |m, cx| {
                m.browsing = false;
                cx.notify();
            });
            let Some(path) = picked else { return };
            let at = path.clone();
            let end = cx
                .background_executor()
                .spawn(async move {
                    if save {
                        save_as(folder.as_deref(), &at, &text).map(|()| None)
                    } else {
                        read(&at).map(Some)
                    }
                })
                .await;
            this.update_in(cx, |t, window, cx| {
                match end {
                    Ok(None) => {
                        t.note = Some(format!("Saved as {}", name(&path)));
                        t.code.update(cx, |c, _| c.set_source(Some(path)));
                        t.save(cx);
                    }
                    Ok(Some((text, origin))) => t.replace(&text, origin, window, cx),
                    Err(e) => t.error = Some(e),
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn open(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.ask = None;
        self.dialog(false, window, cx);
    }

    /// Another file's text, as one undo step.
    fn replace(&mut self, text: &str, origin: Option<PathBuf>, window: &mut Window, cx: &mut Context<Self>) {
        (self.error, self.copy_of, self.ran) = (None, None, None);
        self.code.update(cx, |c, cx| {
            c.mark_line(None, cx);
            c.replace_all(text, window, cx);
            c.set_source(origin);
        });
        let focus = self.code.focus_handle(cx);
        window.focus(&focus, cx);
    }

    /// The first offer's answer: brought back, or not.
    fn answer(&mut self, restore: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.offers.is_empty() {
            return;
        }
        match self.offers.remove(0) {
            Offer::Draft(draft) if restore => {
                self.replace(&draft.text, draft.origin, window, cx);
                // the old draft goes once this window's holds the text
                let job = self.draft_job(cx);
                cx.background_executor()
                    .spawn(async move {
                        if job().is_ok() {
                            let _ = scripts::discard(&draft.file);
                        }
                    })
                    .detach();
            }
            Offer::Draft(draft) => {
                cx.background_executor().spawn(async move { drop(scripts::discard(&draft.file)) }).detach();
            }
            Offer::Removed(path) if restore => {
                cx.spawn_in(window, async move |this, cx| {
                    let end = cx.background_executor().spawn(async move { read(&path) }).await;
                    this.update_in(cx, |t, window, cx| {
                        match end {
                            Ok((text, origin)) => t.replace(&text, origin, window, cx),
                            Err(e) => t.error = Some(e),
                        }
                        cx.notify();
                    })
                    .ok();
                })
                .detach();
            }
            Offer::Removed(_) => {}
        }
        cx.notify();
    }

    fn find(&mut self, forward: bool, window: &mut Window, cx: &mut Context<Self>) {
        let query = self.find_box.read(cx).text().to_string();
        let found = self.code.update(cx, |c, cx| if forward { c.find_next(&query, window, cx) } else { c.find_prev(&query, window, cx) });
        self.finding = Some(found || query.is_empty());
        cx.notify();
    }

    /// Why a Run shows no picture; the code is kept all the same.
    fn no_picture(&self, cx: &App) -> Option<&'static str> {
        let m = self.main.read(cx);
        if let Some(why) = m.preview_paused() {
            Some(why)
        } else if !m.has_preview_source() {
            Some("No picture: select a video that is re-encoded")
        } else if m.main_options().video == VideoCodec::Copy {
            Some("No picture: the video is copied")
        } else if !m.preview_opening && m.preview.is_none_or(|p| p.read(cx).is_err()) {
            Some("No picture: the preview is closed")
        } else {
            None
        }
    }

    fn runs_before(&self, cx: &App) -> String {
        let m = self.main.read(cx);
        let id = self.target.shown.or_else(|| self.target.ids.first().copied());
        let l = m.list.lock().unwrap();
        let row = l.iter().find(|e| Some(e.id) == id);
        let fps = row.and_then(|e| e.job.as_ref()).and_then(|j| j.media.tracks.iter().find(|t| t.kind == Kind::Video && t.keep)?.video.as_ref()?.fps);
        format!("Runs before this code: {}", before(row.map_or(&m.shown.filters, |e| &e.options.filters), fps))
    }
}

impl Render for CodeWindow {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let c = theme::colors(cx);
        let this = cx.entity();
        let row = || div().flex().flex_row().flex_none().items_center().gap(px(8.));
        let button = |id: &'static str, text: &'static str, f: fn(&mut Self, &mut Window, &mut Context<Self>)| {
            let t = this.downgrade();
            Btn::new(id, text).on_click(move |window, cx| {
                t.update(cx, |t, cx| f(t, window, cx)).ok();
            })
        };
        let idle = !self.loading && !self.busy;
        let run_key = if cfg!(target_os = "macos") { "Cmd+Enter" } else { "Ctrl+Enter" };
        let toolbar = row()
            .flex_wrap()
            .child(button("code-run", "Run", |t, window, cx| t.run(window, cx)).solid(true).enabled(self.can_run(cx)))
            .child(div().flex_1().text_color(c.dim).child(run_key))
            .child(button("code-open", "Open...", |t, window, cx| t.leave_for(Then::Open, window, cx)).enabled(idle))
            .child(button("code-save-as", "Save as...", |t, window, cx| t.dialog(true, window, cx)).enabled(idle))
            .child(button("code-back", "Back to the rows", |t, window, cx| t.leave_for(Then::Back, window, cx)).enabled(idle));

        let said = |text: String| div().flex_1().min_w(px(0.)).child(text);
        let bar = if self.ask.is_some() {
            Some(
                row()
                    .flex_wrap()
                    .child(said("The code was changed and not run".into()))
                    .child(button("code-ask-run", "Run", |t, window, cx| t.run(window, cx)).enabled(self.can_run(cx)))
                    .child(button("code-ask-discard", "Discard", |t, window, cx| {
                        if let Some(then) = t.ask.take() {
                            t.proceed(then, window, cx);
                        }
                    })
                    .enabled(idle))
                    .child(button("code-ask-keep", "Keep editing", |t, window, cx| {
                        t.ask = None;
                        let focus = t.code.focus_handle(cx);
                        window.focus(&focus, cx);
                        cx.notify();
                    })),
            )
        } else {
            self.offers.first().map(|offer| {
                let (text, no) = match offer {
                    Offer::Draft(d) => (format!("Code not run was kept for {}", d.video), "Discard"),
                    Offer::Removed(_) => ("This code was removed from these videos".to_string(), "Not now"),
                };
                row()
                    .flex_wrap()
                    .child(said(text))
                    .child(button("code-restore", "Restore", |t, window, cx| t.answer(true, window, cx)).enabled(idle))
                    .child(button("code-offer-no", no, |t, window, cx| t.answer(false, window, cx)))
            })
        };

        let find = self.finding.map(|found| {
            row()
                .child(div().w(px(260.)).child(self.find_box.clone()))
                .when(!found, |d| d.child(div().text_color(c.warn).child("Not found")))
        });

        let mut notes: Vec<(String, bool)> = Vec::new();
        if self.loading {
            notes.push((if self.target.script.is_none() { "Writing the code..." } else { "Reading the code..." }.into(), false));
        }
        notes.extend(self.note.clone().map(|n| (n, true)));
        if !self.loading && self.changed(cx) {
            notes.push(("Changes not run: conversions use the last version you ran".into(), false));
        }
        notes.extend(self.copy_of.as_deref().map(|f| (format!("A copy: {} is not changed", name(f)), false)));
        if self.ran.is_some() {
            notes.extend(self.no_picture(cx).map(|w| (w.to_string(), false)));
        }
        notes.extend(self.draft_error.clone().map(|e| (e, true)));
        let (line, column) = self.code.read(cx).cursor();
        let status = row()
            .items_start()
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.))
                    .flex()
                    .flex_row()
                    .flex_wrap()
                    .gap_x(px(16.))
                    .text_color(c.dim)
                    .child(self.runs_before(cx))
                    .children(notes.into_iter().map(|(n, warn)| div().when(warn, |d| d.text_color(c.warn)).child(n))),
            )
            .child(div().flex_none().text_color(c.dim).child(format!("Line {line}, column {column}")));

        let page = div()
            .id("code-root")
            .track_focus(&self.focus)
            .on_action(cx.listener(|_, _: &Tab, window, cx| {
                widgets::set_keyboard(true, cx);
                window.focus_next(cx);
            }))
            .on_action(cx.listener(|_, _: &TabPrev, window, cx| {
                widgets::set_keyboard(true, cx);
                window.focus_prev(cx);
            }))
            // before the code box or a button can take them
            .capture_key_down(cx.listener(|t, e: &KeyDownEvent, window, cx| {
                let m = &e.keystroke.modifiers;
                let command = m.secondary(cx) && !m.shift && !m.alt;
                match e.keystroke.key.as_str() {
                    "enter" if command => {
                        if !e.is_held {
                            t.run(window, cx);
                        }
                    }
                    "f" if command => {
                        t.finding = Some(true);
                        let focus = t.find_box.focus_handle(cx);
                        window.focus(&focus, cx);
                        cx.notify();
                    }
                    "enter" if t.finding.is_some() && t.find_box.focus_handle(cx).is_focused(window) => {
                        t.find(!m.shift, window, cx);
                    }
                    "escape" if t.finding.is_some() => {
                        t.finding = None;
                        let focus = t.code.focus_handle(cx);
                        window.focus(&focus, cx);
                        cx.notify();
                    }
                    _ => return,
                }
                cx.stop_propagation();
            }))
            .size_full()
            .flex()
            .flex_col()
            .p(px(12.))
            .gap(px(8.))
            .bg(c.window)
            .map(|d| frame::round_bottom(d, window))
            .text_color(c.text)
            .text_size(px(13.))
            .child(toolbar)
            .children(bar)
            .children(find)
            .child(div().flex_1().min_h(px(0.)).flex().flex_col().child(self.code.clone()))
            .children(self.error.clone().map(|e| div().flex_none().text_color(c.warn).child(e)))
            .child(status);
        let shut = this.downgrade();
        frame::framed(window, cx, self.title(), move |_, cx| shut.update(cx, |t, cx| t.may_close(cx)).unwrap_or(true), page)
    }
}

impl MainWindow {
    /// What Edit code... is for: the rows the tabs show.
    fn code_target(&self) -> Target {
        let asked = self.asked();
        let script = self.shown.filters.script.clone();
        let video = {
            let l = self.list.lock().unwrap();
            l.iter().find(|e| Some(e.id) == asked.shown).map_or_else(|| "new videos".into(), |e| name(&e.path))
        };
        let same = |ids: &[u64]| ids.len() == asked.ids.len() && ids.iter().all(|id| asked.ids.contains(id));
        let removed = script.is_none().then(|| self.removed.iter().rev().find(|r| same(&r.0)).map(|r| r.1.clone())).flatten();
        Target { shown: asked.shown, ids: asked.ids, video, script, filters: self.shown.filters.clone(), removed }
    }

    /// Opens the code window, or brings the open one forward.
    pub(super) fn open_code(&mut self, cx: &mut Context<Self>) {
        #[cfg(feature = "drive")]
        let hidden = std::env::var_os("SYNMUX_HIDDEN").is_some();
        #[cfg(not(feature = "drive"))]
        let hidden = false;
        let target = self.code_target();
        if let Some(open) = self.code {
            if open.update(cx, |_, _, _| ()).is_ok() {
                let _ = open.update(cx, |_, window, cx| {
                    if !hidden {
                        window.activate_window();
                    }
                    // not now: it reads this window
                    cx.defer_in(window, move |t, window, cx| t.wants(target, window, cx));
                });
                return;
            }
            self.code = None;
        }
        if self.code_opening {
            return;
        }
        self.code_opening = true;
        let (main, tools) = (cx.entity(), self.tools.clone());
        let bounds = Bounds::centered(None, size(px(860.), px(640.)), cx);
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            window_min_size: Some(size(px(560.), px(400.))),
            focus: !hidden,
            show: !hidden,
            titlebar: Some(TitlebarOptions { title: Some("Synmux code".into()), ..Default::default() }),
            app_id: Some(super::APP_ID.into()),
            #[cfg(target_os = "linux")]
            low_power_frame_interval: None,
            ..Default::default()
        };
        let open = cx.open_window(options, move |window, cx| {
            Theme::install(window, cx);
            #[cfg(target_os = "linux")]
            crate::app::frame::opening(window, bounds.size);
            #[cfg(all(windows, feature = "drive"))]
            {
                if hidden {
                    crate::app::winapi::show_off(window, bounds.size, cx);
                }
            }
            let view = cx.new(|cx| CodeWindow::new(main, tools, target, window, cx));
            let closing = view.clone();
            window.on_window_should_close(cx, move |_, cx: &mut App| closing.update(cx, |t, cx| t.may_close(cx)));
            window.defer(cx, |window, cx| theme::apply_caption(window, cx));
            view
        });
        cx.spawn(async move |this, cx| {
            let opened = open.await;
            this.update(cx, |t, cx| {
                t.code_opening = false;
                match opened {
                    Ok(window) => t.code = Some(window),
                    Err(e) => t.message = format!("Cannot open the code window: {e:#}"),
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// The app quits: the code not run is written before it does.
    pub(super) fn save_code(&mut self, cx: &mut Context<Self>) {
        if let Some(open) = self.code {
            let _ = open.update(cx, |t, _, cx| t.save_now(cx));
        }
    }

    /// The main window goes: the code window goes with it, its draft written.
    pub(super) fn close_code(&mut self, cx: &mut Context<Self>) {
        if let Some(open) = self.code.take() {
            let _ = open.update(cx, |t, window, cx| {
                t.save_now(cx);
                window.remove_window();
            });
        }
    }

    /// Gives `script` to the rows that can take it; with no row, to what the tabs show. Returns the rows that took it
    /// (none with no row), or None when it went nowhere.
    fn set_script(&mut self, ids: &[u64], script: Option<PathBuf>, cx: &mut Context<Self>) -> Option<Vec<u64>> {
        if self.watching.is_some() || self.locked() || ids.is_empty() && self.opts_for.is_some() {
            return None;
        }
        let (took, shown) = if ids.is_empty() {
            (Vec::new(), true)
        } else {
            let live = self.live();
            let took = script_rows(&mut self.list.lock().unwrap(), ids, &script, live);
            if took.is_empty() {
                return None;
            }
            let shown = self.opts_for.is_some_and(|id| took.contains(&id));
            (took, shown)
        };
        if shown {
            self.shown.filters.script = script;
            self.filters.script_error = None;
            self.forget_script_gone();
            self.check_script(cx);
        }
        cx.notify();
        Some(took)
    }

    /// Why no row took it.
    fn script_refusal(&self, ids: &[u64]) -> &'static str {
        if self.watching.is_some() {
            return "Not changed: a watch keeps its options";
        }
        if self.locked() {
            return "Not changed: the selected video is being converted";
        }
        if ids.is_empty() {
            return "Not changed: the selection changed since this window was opened, press Edit code... again";
        }
        let l = self.list.lock().unwrap();
        let mut rows = l.iter().filter(|e| ids.contains(&e.id)).peekable();
        if rows.peek().is_none() {
            "Not changed: these videos are not in the list any more"
        } else if rows.all(running) {
            "Not changed: this video is being converted"
        } else {
            "This video is done: its code can be changed after the queue"
        }
    }

    /// Run: the rows take the file, and the preview makes their picture anew. Returns how many took it, the Run's
    /// number and the source shown.
    fn run_code(&mut self, ids: &[u64], path: PathBuf, cx: &mut Context<Self>) -> Result<(usize, u64, Option<u64>), &'static str> {
        let Some(took) = self.set_script(ids, Some(path), cx) else { return Err(self.script_refusal(ids)) };
        if let Some(id) = preview_row(self.sel.main(), &took) {
            self.sel.set(vec![id]);
        }
        self.code_run += 1;
        let shut = self.preview.is_none_or(|p| p.read(cx).is_err());
        if shut && self.preview_paused().is_none() && self.has_preview_source() && self.main_options().video != VideoCodec::Copy {
            self.open_preview(cx);
        }
        cx.notify();
        Ok((took.len(), self.code_run, self.sel.main()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_line_of_the_script_is_marked() {
        assert_eq!(said("Filters: script: line 10: name 'Grainer' is not defined"), ("Line 10: name 'Grainer' is not defined".into(), Some(10)));
        for other in ["Filters: script: it ended without an answer", "Filters: script: line x: no", "Filters: exit code 1"] {
            assert_eq!(said(other), (other.to_string(), None));
        }
    }

    #[test]
    fn a_files_line_ends_and_bom_are_no_change() {
        assert!(same_text("\u{feff}a\r\nb\r\n", "a\nb\n") && same_text("a\rb", "a\nb"));
        assert!(!same_text("a\nb", "a\nb\n") && !same_text("a\tb", "a    b"));
    }

    #[test]
    fn only_the_steps_that_run_are_named() {
        let mut f = Filters { deint: Deint::Ivtc, crop: Crop::Auto, ..Default::default() };
        assert_eq!(before(&f, Some((30000, 1001))), "Inverse telecine, Crop");
        assert_eq!(before(&f, Some((25, 1))), "Crop");
        (f.deint, f.crop) = (Deint::Off, Crop::Off);
        assert_eq!(before(&f, None), "nothing");
    }

    #[test]
    fn a_draft_file_that_could_not_be_opened_is_tried_again() {
        let folder = std::env::temp_dir().join(format!("synmux-keeper-again-{}", std::process::id()));
        std::fs::write(&folder, "in the way").unwrap();
        let mut keeper = Keeper::default();
        let mut write = || keeper.job(Some(folder.clone()), "a.mkv".into(), None, Some("typed".into()))();
        assert!(write().is_err());
        std::fs::remove_file(&folder).unwrap();
        assert_eq!(write(), Ok(()));
        drop(keeper);
        assert_eq!(scripts::drafts(&folder).len(), 1);
        std::fs::remove_dir_all(&folder).unwrap();
    }

    #[test]
    fn the_previewed_row_is_one_that_took_the_code() {
        assert_eq!(preview_row(Some(2), &[1, 2]), None);
        assert_eq!(preview_row(Some(3), &[1, 2]), Some(1));
        assert_eq!(preview_row(None, &[2]), Some(2));
        assert_eq!(preview_row(Some(3), &[]), None);
    }

    #[test]
    fn other_filters_write_the_code_anew() {
        let target = |ids: &[u64], script: Option<&str>, deblock| Target { shown: None, ids: ids.to_vec(), video: String::new(), script: script.map(PathBuf::from), filters: Filters { deblock, ..Default::default() }, removed: None };
        let old = target(&[1], None, false);
        for changed in [false, true] {
            assert!(!reloads(&old, &target(&[1], None, false), changed));
            assert!(reloads(&old, &target(&[1], None, true), changed));
            assert!(reloads(&old, &target(&[2], None, false), changed));
        }
        // a script of their own: the rows behind it do not matter, and typed text stays
        let own = target(&[1], Some("a.vpy"), false);
        assert!(!reloads(&own, &target(&[1], Some("a.vpy"), true), false));
        assert!(reloads(&own, &target(&[1], Some("b.vpy"), false), false));
        assert!(!reloads(&own, &target(&[1], Some("b.vpy"), false), true));
    }

    #[test]
    fn a_run_is_held_to_what_can_be_opened() {
        let text = "a".repeat(LIMIT as usize);
        assert!(!too_big(&text, None));
        assert!(too_big(&format!("{text}a"), None));
        assert!(too_big(&text, Some(Path::new("a.vpy"))));
    }

    #[test]
    fn a_late_draft_write_does_not_undo_a_removal() {
        let folder = std::env::temp_dir().join(format!("synmux-keeper-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&folder);
        let mut keeper = Keeper::default();
        let mut job = |text: Option<&str>| keeper.job(Some(folder.clone()), "a.mkv".into(), None, text.map(String::from));
        assert_eq!(job(None)(), Ok(()));
        assert!(!folder.exists());
        let (write, remove) = (job(Some("typed")), job(None));
        assert_eq!((remove(), write()), (Ok(()), Ok(())));
        assert!(scripts::drafts(&folder).is_empty());
        assert_eq!(std::fs::read_dir(&folder).unwrap().filter(|e| e.as_ref().unwrap().path().extension().is_some_and(|x| x == "txt")).count(), 0);
        assert_eq!(job(Some("kept"))(), Ok(()));
        drop(job);
        drop(keeper);
        assert_eq!(scripts::drafts(&folder).first().map(|d| d.text.as_str()), Some("kept"));
        std::fs::remove_dir_all(&folder).unwrap();
    }
}
