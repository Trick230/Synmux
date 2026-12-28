// The window's page that joins several files into one: the parts and their order, the reading of
// them, the join and what the page shows.
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use gpui::{
    canvas, div, point, prelude::*, px, Context, Div, Entity, LineCap, LineJoin, PathBuilder, PathStyle, Rgba, Role, SharedString,
    StrokeOptions, Window,
};
use synmux_core::batch::join as rules;
use synmux_core::convert::run::{self, Control};
use synmux_core::media::files;
use synmux_core::media::model::{Media, Options, State};
use synmux_core::media::probe;

use super::view::{act, cross};
use super::{text, Done, MainWindow};
use crate::app::theme::{self, Colors};
use crate::app::widgets::{Btn, IconButton, ScrollView};

/// A part as it was read: None while it is being read.
type Read = Option<Result<Media, String>>;

struct Part {
    id: u64,
    path: PathBuf,
    read: Read,
}

/// The join page.
pub struct Joining {
    parts: Vec<Part>,
    result: PathBuf,
    control: Control,             // of the reads
    run: Arc<Mutex<State>>,       // the live join's, as its thread says it
    said: Option<(String, bool)>, // how the last join ended; true: a warning
}

/// What a part's row says after its name; true: why it cannot be joined.
fn said(first: Option<&Result<Media, String>>, part: Option<&Result<Media, String>>) -> (String, bool) {
    match part {
        None => ("Reading...".into(), false),
        Some(Err(e)) => (e.lines().next().unwrap_or("").to_string(), true),
        Some(Ok(m)) => match first.and_then(|f| f.as_ref().ok()).and_then(|f| rules::mismatch(f, m)) {
            Some(why) => (why, true),
            None => (text::time(m.duration), false),
        },
    }
}

/// At least two parts, all read, and none with a reason.
fn can_join(parts: &[Option<&Result<Media, String>>]) -> bool {
    parts.len() >= 2 && parts.iter().all(|p| matches!(p, Some(Ok(_))) && !said(parts[0], *p).1)
}

/// The length of the parts that could be read; None: some are still being read.
fn total(parts: &[Option<&Result<Media, String>>]) -> Option<f64> {
    parts.iter().try_fold(0.0, |sum, p| p.map(|p| sum + p.as_ref().map_or(0.0, |m| m.duration)))
}

/// The result's path: in the output folder, or beside the first part, under a name that is not taken.
fn result_path(first: &Path, o: &Options, taken: impl Fn(&Path) -> bool) -> PathBuf {
    let dir = files::folder_for(first, o);
    let dir = std::path::absolute(&dir).unwrap_or(dir);
    let name = rules::result_name(first);
    let mut path = dir.join(&name);
    let mut n = 2;
    while taken(&path) {
        path = dir.join(files::with_counter(&name, n));
        n += 1;
    }
    path
}

fn name_of(path: &Path) -> String {
    path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
}

impl Joining {
    fn reads(&self) -> Vec<Option<&Result<Media, String>>> {
        self.parts.iter().map(|p| p.read.as_ref()).collect()
    }

    /// A part is still being read.
    pub(super) fn reading(&self) -> bool {
        self.parts.iter().any(|p| p.read.is_none())
    }

    pub(super) fn can_join(&self) -> bool {
        can_join(&self.reads())
    }

    /// Cancels the reads of the parts.
    pub(super) fn cancel_reads(&self) {
        self.control.cancel();
    }

    /// How far the live join is, and at what; None: none is live.
    pub(super) fn live(&self) -> Option<(String, f32)> {
        match &*self.run.lock().unwrap() {
            State::Running { stage, progress, .. } => Some((stage.clone(), *progress)),
            _ => None,
        }
    }

    /// The footer's text on this page; why a join failed is on the page itself.
    pub(super) fn status(&self) -> (String, bool) {
        let ended = |(text, failed): (String, bool)| if failed { ("The join failed".into(), true) } else { (text, false) };
        self.live().map(|(stage, _)| (stage, false)).or_else(|| self.said.clone().map(ended)).unwrap_or_default()
    }
}

impl MainWindow {
    /// Why files cannot be joined now.
    pub(super) fn join_refused(&self) -> Option<&'static str> {
        if self.running {
            Some("Join files: cancel the run first")
        } else if self.blocked {
            Some("Join files: tools are missing")
        } else if self.filters.clicked() {
            Some("Join files: wait until the update is done")
        } else {
            None
        }
    }

    /// Opens the page on the picked files, in the natural order of their names.
    pub(super) fn open_join(&mut self, mut paths: Vec<PathBuf>, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(why) = self.join_refused() {
            self.message = why.into();
            return;
        }
        if paths.len() < 2 {
            self.message = "Join files: choose two or more files".into();
            return;
        }
        paths.sort_by(|a, b| files::natural_cmp(&name_of(a), &name_of(b)));
        let parts = paths
            .into_iter()
            .map(|path| {
                self.next_id += 1;
                Part { id: self.next_id, path, read: None }
            })
            .collect();
        self.settings = false;
        self.start_when_read = false;
        self.profile_row = None;
        self.join_note = None;
        self.joining = Some(Joining {
            parts,
            result: PathBuf::new(),
            control: Control::new(),
            run: Arc::new(Mutex::new(State::Waiting)),
            said: None,
        });
        self.parts_changed();
        self.read_parts(cx);
        window.focus(&self.focus, cx);
        cx.notify();
    }

    /// Back to the main page; not while joining.
    pub(super) fn close_join(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.running {
            return;
        }
        if let Some(j) = self.joining.take() {
            j.cancel_reads();
        }
        self.message.clear();
        window.focus(&self.focus, cx);
        cx.notify();
    }

    fn parts_changed(&mut self) {
        self.message.clear();
        let Some(j) = &mut self.joining else { return };
        j.said = None;
        if let Some(first) = j.parts.first() {
            j.result = result_path(&first.path, &self.shown, |p| p.exists());
        }
    }

    /// Reads the parts one after the other, in their order.
    fn read_parts(&mut self, cx: &mut Context<Self>) {
        let Some(control) = self.joining.as_ref().map(|j| j.control.clone()) else { return };
        let tools = self.tools.clone();
        cx.spawn(async move |this, cx| loop {
            let next = this.update(cx, |t, _| {
                let j = t.joining.as_ref().filter(|_| !control.cancelled())?;
                j.parts.iter().find(|p| p.read.is_none()).map(|p| (p.id, p.path.clone()))
            });
            let Ok(Some((id, path))) = next else { break };
            let (tools, c) = (tools.clone(), control.clone());
            let read = cx
                .background_executor()
                .spawn(async move {
                    // reading a script would run it
                    match files::script_format(&path) {
                        Some(_) => Err("a script cannot be joined".to_string()),
                        None => probe::probe_with(&tools, &path, &c),
                    }
                })
                .await;
            this.update(cx, |t, cx| {
                // the page may have been closed, or the part removed
                let j = t.joining.as_mut().filter(|_| !control.cancelled());
                if let Some(p) = j.and_then(|j| j.parts.iter_mut().find(|p| p.id == id)) {
                    p.read = Some(read);
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
    }

    fn move_part(&mut self, id: u64, up: bool, cx: &mut Context<Self>) {
        if self.running {
            return;
        }
        let Some(j) = &mut self.joining else { return };
        let Some(i) = j.parts.iter().position(|p| p.id == id) else { return };
        let to = if up { i.checked_sub(1) } else { Some(i + 1).filter(|&k| k < j.parts.len()) };
        if let Some(to) = to {
            j.parts.swap(i, to);
            self.parts_changed();
            cx.notify();
        }
    }

    fn remove_part(&mut self, id: u64, cx: &mut Context<Self>) {
        if self.running {
            return;
        }
        let Some(j) = &mut self.joining else { return };
        j.parts.retain(|p| p.id != id);
        self.parts_changed();
        cx.notify();
    }

    /// Join: a run of one thread, stopped like any other.
    pub(super) fn start_join(&mut self, cx: &mut Context<Self>) {
        if self.running || self.blocked {
            return;
        }
        let Some(j) = &mut self.joining else { return };
        if !j.can_join() {
            return;
        }
        let parts: Vec<Media> = j.parts.iter().filter_map(|p| p.read.clone()?.ok()).collect();
        j.result = result_path(&j.parts[0].path, &self.shown, |p| p.exists());
        j.said = None;
        let started = Instant::now();
        let running = move |stage: String, progress: f32| State::Running { stage, progress, fps: 0., left: None, started };
        let state = Arc::new(Mutex::new(running("Starting".into(), 0.)));
        j.run = state.clone();
        let out = j.result.clone();
        let (control, finished) = self.new_run();
        let (tools, kept) = (self.tools.clone(), self.kept.clone());
        std::thread::spawn(move || {
            let _done = Done(finished);
            kept.end();
            let end = run::join(&tools, &parts, &out, &control, &mut |stage, progress, _| *state.lock().unwrap() = running(stage, progress));
            *state.lock().unwrap() = end;
        });
        self.follow(cx);
    }

    /// The join's thread is over: a result joins the sources; else the page stays and says why.
    pub(super) fn join_ended(&mut self, cx: &mut Context<Self>) {
        let Some(j) = &mut self.joining else { return };
        let end = std::mem::replace(&mut *j.run.lock().unwrap(), State::Waiting);
        self.message.clear();
        match end {
            State::Done { output, note, .. } => {
                j.cancel_reads();
                self.joining = None;
                // an entry of a file that was here before would keep the result out
                let old: Vec<u64> = self.list.lock().unwrap().iter().filter(|e| files::same_path(&e.path, &output)).map(|e| e.id).collect();
                for id in old {
                    self.remove(id, cx);
                }
                self.added(vec![output], vec![], cx);
                self.join_note = Some(note).filter(|n| !n.is_empty());
            }
            State::Failed { error } => j.said = Some((error, true)),
            State::Cancelled => j.said = Some(("Cancelled".into(), false)),
            _ => j.said = Some(("Internal error".into(), true)),
        }
    }

    /// The page's top row and what is under it.
    pub(super) fn join_page(&self, j: &Joining, c: Colors, this: &Entity<Self>) -> (Div, ScrollView) {
        let free = !self.running;
        let top = div()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(8.))
            .child(Btn::new("join-back", "Back").enabled(free).on_click(act(this, |t, w, cx| t.close_join(w, cx))))
            .child("Join files");
        let reads = j.reads();
        let first = reads.first().copied().flatten();
        let count = j.parts.len();
        let rows = j.parts.iter().enumerate().map(|(i, p)| {
            let (says, warn) = said(first, p.read.as_ref());
            let name = name_of(&p.path);
            let id = p.id;
            let step = |key: &'static str, up: bool, on: bool, label: SharedString| {
                IconButton::new((key, id as usize), label)
                    // not off at the list's ends: that would lose the keyboard's focus
                    .enabled(free)
                    .glyph(chevron(if on { c.dim } else { Rgba { a: 0.3, ..c.dim } }, up))
                    .on_click(act(this, move |t, _, cx| t.move_part(id, up, cx)))
            };
            div()
                .id(("join-part", id as usize))
                .role(Role::ListItem)
                .aria_label(SharedString::from(format!("{name}, {says}")))
                .aria_position_in_set(i + 1)
                .aria_size_of_set(count)
                .flex()
                .flex_row()
                .items_center()
                .gap(px(8.))
                .px(px(8.))
                .py(px(4.))
                .child(div().flex_none().w(px(24.)).text_color(c.dim).child((i + 1).to_string()))
                .child(div().flex_1().min_w(px(0.)).overflow_hidden().whitespace_nowrap().text_ellipsis().child(name.clone()))
                .child(div().flex_none().max_w(px(320.)).text_color(if warn { c.warn } else { c.dim }).child(says))
                .child(step("join-up", true, free && i > 0, format!("Move {name} up").into()))
                .child(step("join-down", false, free && i + 1 < count, format!("Move {name} down").into()))
                .child(
                    IconButton::new(("join-remove", id as usize), format!("Remove {name}"))
                        .enabled(free)
                        .glyph(cross(if free { c.dim } else { Rgba { a: 0.3, ..c.dim } }))
                        .on_click(act(this, move |t, w, cx| {
                            t.remove_part(id, cx);
                            w.focus(&t.focus, cx);
                        })),
                )
        });
        let list = div()
            .id("join-parts")
            .flex()
            .flex_col()
            .rounded(px(theme::RADIUS))
            .border_1()
            .border_color(c.edit_line)
            .bg(c.edit)
            .role(Role::List)
            .aria_label("Parts")
            .children(rows);
        let length = total(&reads).map_or("Reading...".to_string(), text::time);
        let line = |caption: &'static str| div().flex().flex_row().gap(px(8.)).child(div().flex_none().w(px(72.)).text_color(c.dim).child(caption));
        let failed = j.said.as_ref().filter(|s| s.1).map(|s| s.0.clone());
        let under = div().flex().flex_col().gap(px(4.)).when(count > 0, |d| {
            d.child(line("Total").child(length)).child(
                line("Result").child(
                    div().flex_1().min_w(px(0.)).overflow_hidden().whitespace_nowrap().text_ellipsis_middle().child(j.result.display().to_string()),
                ),
            )
            .when_some(failed, |d, error| d.child(line("").child(div().flex_1().min_w(px(0.)).text_color(c.warn).child(error))))
        });
        (top, ScrollView::new("join-page").fill(16., 12.).child(list).child(under))
    }
}

/// The mark of the buttons that move a row.
fn chevron(color: Rgba, up: bool) -> impl IntoElement {
    canvas(
        |_, _, _| (),
        move |b, _, window, _| {
            let at = |x: f32, y: f32| b.origin + point(px(x), px(y));
            let (end, tip) = if up { (7., 2.) } else { (3., 8.) };
            let mut path = PathBuilder::stroke(px(1.5)).with_style(PathStyle::Stroke(StrokeOptions {
                line_width: 1.5,
                line_cap: LineCap::Round,
                line_join: LineJoin::Round,
                ..StrokeOptions::default()
            }));
            path.move_to(at(1.5, end));
            path.line_to(at(5., tip));
            path.line_to(at(8.5, end));
            if let Ok(path) = path.build() {
                window.paint_path(path, color);
            }
        },
    )
    .w(px(10.))
    .h(px(10.))
}

#[cfg(test)]
mod tests {
    use super::*;
    use synmux_core::media::model::{Kind, Track, VideoInfo};

    fn part(width: u32, duration: f64) -> Result<Media, String> {
        let video = Some(VideoInfo { width, height: 1080, ..Default::default() });
        let track = Track { kind: Kind::Video, index: 0, mkv_id: Some(0), file: None, codec: "h264".into(), lang: "und".into(), title: String::new(), channels: 0, hz: 0, bits16: false, default: false, forced: false, video, duration: 0.0, keep: true, audio: None, burn: false };
        Ok(Media { path: "a.mkv".into(), matroska: true, duration, start: 0.0, tracks: vec![track], attachments: 0, chapters: 0 })
    }

    #[test]
    fn what_the_rows_say_and_whether_to_join() {
        let (a, b, small, bad) = (part(1920, 2.0), part(1920, 3.5), part(1280, 1.0), Err("cannot be read\nmore".to_string()));
        assert_eq!(said(Some(&a), None), ("Reading...".into(), false));
        assert_eq!(said(Some(&a), Some(&b)), ("0:00:03.500".into(), false));
        assert_eq!(said(Some(&a), Some(&small)), ("1280x1080, the first is 1920x1080".into(), true));
        assert_eq!(said(Some(&a), Some(&bad)), ("cannot be read".into(), true));
        // nothing to compare with
        assert_eq!(said(Some(&bad), Some(&small)), ("0:00:01.000".into(), false));
        assert!(can_join(&[Some(&a), Some(&b)]));
        assert!(!can_join(&[Some(&a)]));
        assert!(!can_join(&[Some(&a), None]));
        assert!(!can_join(&[Some(&a), Some(&small)]));
        assert!(!can_join(&[Some(&bad), Some(&a)]));
        assert_eq!(total(&[Some(&a), Some(&b), Some(&bad)]), Some(5.5));
        assert_eq!(total(&[Some(&a), None]), None);
    }

    #[test]
    fn the_result_takes_a_free_name() {
        let mut o = Options::default();
        let first = std::path::absolute("in/film 1.mp4").unwrap();
        let beside = first.parent().unwrap().to_path_buf();
        assert_eq!(result_path(&first, &o, |_| false), beside.join("film 1 (joined).mkv"));
        o.out_dir = " out ".into();
        let out = std::path::absolute("out").unwrap();
        assert_eq!(result_path(&first, &o, |p| p.ends_with("film 1 (joined).mkv")), out.join("film 1 (joined) (2).mkv"));
    }
}
