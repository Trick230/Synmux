// What the window draws: the main page (top row, list, tabs), the settings page and the footer; the join page is in
// joining.rs, the match page in matching.rs.
use std::path::Path;
use std::time::Instant;

use gpui::{
    canvas, div, fill, point, prelude::*, px, relative, size, AnyElement, App, Bounds, Context, Div, ElementId, Entity, ExternalPaths, FontWeight, IntoElement, KeyDownEvent, LineCap, LineJoin,
    MouseButton, PathBuilder, PathStyle, Render, Rgba, Role, SharedString, StrokeOptions, TextRun, Window,
};
use super::ending::Then;
use synmux_core::batch::{pairs::Problem, profiles, settings};
use synmux_core::convert::run;
use synmux_core::tools::apple_dir;
use synmux_core::tools::engine;
use synmux_core::tools::pytorch;
use synmux_core::tools::tensorrt;
use synmux_core::tools::updates::{cpu, Cpu, Kind as Updates, Status, Tool, NO_SVT};
use synmux_core::media::model::{
    Aa, AudioCodec, AudioPick, Container, Content, Crop, Deband, Deint, Denoise, Field, Grade, Job, Kind, Kernel, Mode, Options, Rate, RateMode, Rotate, State, Strength, Track, VideoCodec,
    Row as FilterRow, Volume, CROP_MAX, FLAC_BITS, FRAME_RATES, HEIGHTS,
};

use super::filters::{status_text, summary, Op};
use super::matching::judge;
use super::{grouped, text, Dialog, MainWindow, Pane, ProfileRow, Tab, TabPrev};
use crate::app::frame;
use crate::app::theme::{self, Colors};
use crate::app::widgets::{self, Btn, CheckBox, Dropdown, IconButton, Radios, ScrollView, Section, Slider, Stepper, Tabs, TextBox};

type Me = Entity<MainWindow>;

/// The languages an external track can be set to (the current one is added when it is another).
const LANGS: [&str; 9] = ["und", "eng", "por", "pt-BR", "jpn", "spa", "fre", "ger", "ita"];

/// Apple's own link to the desktop installer: the one of the Microsoft Store has no files for qaac.
const ITUNES: &str = "https://www.apple.com/itunes/download/win64";
const NO_ENGINE_YET: &str = if cfg!(windows) {
    "VapourSynth is not installed (440 MB download, 1 GB on disk)"
} else if cfg!(target_os = "macos") {
    "VapourSynth is not installed"
} else {
    "VapourSynth is not installed (about 250 MB download and 750 MB on disk; about twice that with an NVIDIA card)"
};

const LEAD: f32 = 72.; // the width of a row's caption
const FILTER_LEAD: f32 = 84.; // the same in the filters' rows
const GRIP: f32 = 16.; // the width of what a filter's row is dragged by
/// The room for the text in the profiles' menu: its width less the padding, the gap and the arrow.
const CAPTION: f32 = 120.;

/// What an item of the profiles' menu does; it goes with the name, as the list may be read again.
#[derive(Clone, Copy)]
enum ProfileAct {
    Choose,
    SaveAs,
    Update,
    Delete,
}

/// The "Add filter" menu's groups.
const FILTER_GROUPS: [(&str, &[&str]); 4] = [
    ("Picture", &["Crop", "Rotate", "Resize"]),
    ("Repair", &["Deinterlace", "Deblock", "Denoise", "Dehalo", "Anti-aliasing", "Deband"]),
    ("Enhance", &["AI model", "AI model 2", "Sharpen", "Grain"]),
    ("Color", &["Color", "HDR to SDR"]),
];

/// The menu's items that `can` be added, and the name of each group that has any with the place of its first item.
fn filter_menu(can: impl Fn(&str) -> bool) -> (Vec<&'static str>, Vec<(usize, SharedString)>) {
    let (mut items, mut groups) = (Vec::new(), Vec::new());
    for (group, names) in FILTER_GROUPS {
        let at = items.len();
        items.extend(names.iter().copied().filter(|name| can(name)));
        if items.len() > at {
            groups.push((at, group.into()));
        }
    }
    (items, groups)
}

/// A choice's name in its list; one that stays only because it is chosen says so.
fn marked(label: &str, installed: bool) -> SharedString {
    match installed {
        true => label.to_string().into(),
        false => format!("{label}, missing").into(),
    }
}

fn audio_label(codec: AudioCodec, installed: &[AudioCodec]) -> SharedString {
    marked(codec.label(), codec == AudioCodec::Copy || installed.contains(&codec))
}

/// What an item of the footer's "Queue" menu does.
#[derive(Clone, Copy)]
enum QueueAct {
    Skip,
    StopAfter,
    Then(Then),
    Match,
    Clear,
}

/// The menu's caption: the name, cut so that " (changed)" always fits after it.
fn profile_caption(name: &str, changed: bool, window: &Window) -> SharedString {
    let tail = if changed { " (changed)" } else { "" };
    let style = window.text_style();
    let mut font = style.font();
    font.weight = FontWeight::SEMIBOLD;
    let width = |s: &str| {
        let run = TextRun { len: s.len(), font: font.clone(), color: style.color, background_color: None, underline: None, strikethrough: None };
        window.text_system().shape_line(SharedString::from(s.to_string()), px(13.), &[run], None).width
    };
    let short: String = name.chars().take(60).collect();
    let mut full = if short.len() < name.len() { format!("{}\u{2026}{tail}", short.trim_end()) } else { format!("{name}{tail}") };
    let mut cut = short.chars();
    while width(&full) > px(CAPTION) && cut.next_back().is_some() {
        full = format!("{}\u{2026}{tail}", cut.as_str().trim_end());
    }
    full.into()
}

/// A handler for a button: runs on the window and repaints it.
pub(super) fn act(this: &Me, f: impl Fn(&mut MainWindow, &mut Window, &mut Context<MainWindow>) + 'static) -> impl Fn(&mut Window, &mut App) + 'static {
    let t = this.downgrade();
    move |window, cx| {
        t.update(cx, |t, cx| {
            f(t, window, cx);
            cx.notify();
        })
        .ok();
    }
}

/// The same for a control that hands over a value.
fn act1<A: 'static>(
    this: &Me,
    f: impl Fn(&mut MainWindow, A, &mut Window, &mut Context<MainWindow>) + 'static,
) -> impl Fn(A, &mut Window, &mut App) + 'static {
    let t = this.downgrade();
    move |a, window, cx| {
        t.update(cx, |t, cx| {
            f(t, a, window, cx);
            cx.notify();
        })
        .ok();
    }
}

/// A handler for a drop: the same as `act`, with what was dropped.
fn act_on<A: 'static>(this: &Me, f: impl Fn(&mut MainWindow, &A) + 'static) -> impl Fn(&A, &mut Window, &mut App) + 'static {
    let t = this.downgrade();
    move |a, _, cx| {
        t.update(cx, |t, cx| {
            f(t, a);
            cx.notify();
        })
        .ok();
    }
}

/// A dropdown that sets one of the filters; `all` are the choices with their names.
fn choice<T: Copy + PartialEq + 'static>(
    id: &'static str,
    label: &'static str,
    all: Vec<(T, SharedString)>,
    current: T,
    this: &Me,
    set: impl Fn(&mut synmux_core::media::model::Filters, T) + 'static,
) -> Dropdown {
    let at = all.iter().position(|(v, _)| *v == current).unwrap_or(0);
    let (values, names): (Vec<T>, Vec<SharedString>) = all.into_iter().unzip();
    Dropdown::new(id, label, names, at).on_select(act1(this, move |t, i: usize, _, _| {
        if values[i] != current {
            t.edit_options(|o| set(&mut o.filters, values[i]));
        }
    }))
}

/// The choices that can be taken: without the engine those that need it are only shown while chosen.
fn allowed<T: Copy + PartialEq>(all: &[T], current: T, engine: bool, needs: impl Fn(T) -> bool, name: impl Fn(T) -> SharedString) -> Vec<(T, SharedString)> {
    all.iter().filter(|v| engine || **v == current || !needs(**v)).map(|v| (*v, name(*v))).collect()
}

/// A strength's profile and value.
fn strength(
    row: Div,
    ids: (&'static str, &'static str),
    s: Strength,
    value: u32,
    enabled: bool,
    this: &Me,
    set: fn(&mut synmux_core::media::model::Filters, u32),
) -> Div {
    let mut names: Vec<SharedString> = vec!["Light".into(), "Medium".into(), "Strong".into()];
    let at = s.profiles.iter().position(|p| *p == value).unwrap_or(3);
    if at == 3 {
        names.push("Custom".into());
    }
    row.child(
        Dropdown::new(ids.0, "Profile", names, at)
            .width(100.)
            .enabled(enabled)
            .on_select(act1(this, move |t, i: usize, _, _| {
                if let Some(v) = s.profiles.get(i) {
                    t.edit_options(|o| set(&mut o.filters, *v));
                }
            })),
    )
    .child(
        Stepper::new(ids.1, "Strength", value as i32, 1, s.max as i32)
            .enabled(enabled)
            .on_change(act1(this, move |t, v: i32, _, _| t.edit_options(|o| set(&mut o.filters, v as u32)))),
    )
}

fn open_dir(dir: &Path) {
    #[cfg(windows)]
    let _ = std::process::Command::new("explorer").arg(dir).spawn();
    #[cfg(not(windows))]
    if let Ok(mut child) = synmux_core::tools::command(Path::new(if cfg!(target_os = "macos") { "open" } else { "xdg-open" })).arg(dir).spawn() {
        // some wait until the file manager closes
        std::thread::spawn(move || child.wait());
    }
}

/// Notepad, never the file association (which could run the script); not under `Control`, so it outlives a run.
#[cfg(windows)]
fn edit_script(path: &Path) {
    let _ = std::process::Command::new(engine::system_dir().join("notepad.exe")).arg(path).spawn();
}

/// TextEdit, never the file association, for the same reason.
#[cfg(target_os = "macos")]
fn edit_script(path: &Path) {
    if let Ok(mut child) = synmux_core::tools::command(Path::new("open")).arg("-e").arg(path).spawn() {
        std::thread::spawn(move || child.wait());
    }
}

/// The first of the desktops' text editors that is there, for the same reason; without one, the script's folder.
#[cfg(target_os = "linux")]
fn edit_script(path: &Path) {
    for editor in ["gnome-text-editor", "gedit", "kate", "kwrite", "mousepad", "xed", "pluma", "featherpad", "lxqt-notepad"] {
        if let Ok(mut child) = synmux_core::tools::command(Path::new(editor)).arg(path).spawn() {
            std::thread::spawn(move || child.wait());
            return;
        }
    }
    open_dir(path.parent().unwrap_or(path));
}

#[derive(Clone, Copy, PartialEq)]
enum Tone {
    Normal,
    Dim,
    Warn,
}

/// One source as the list draws it.
struct Row {
    id: u64,
    name: String,
    summary: String,
    summary_warn: bool,
    status: String,
    tone: Tone,
    progress: Option<f32>,
    running: bool,
    selected: bool,
    copies: bool, // it has the Duplicate button
    profile: Option<String>,
    info: String, // what a row of one line says after the name
    info_warn: bool,
    check: bool, // it is to be checked
    unread: bool, // it is still being read, or a script not asked for yet
    lone: bool,   // it is the one selected row
}

/// The selected source, for the Tracks tab.
struct Picked {
    id: u64,
    name: String,
    job: Option<Job>,
    error: Option<String>,
    running: bool,
}

/// The list as the frame needs it, taken under the lock so that nothing is held while drawing.
struct Snap {
    rows: Vec<Row>,
    picked: Option<Picked>,
    runs: usize,   // sources in the current or last run
    done: usize,   // of them done
    failed: usize, // of them failed
    retry: bool,   // some listed source can be retried
    overall: f32,
    total: Option<u64>, // seconds until a live run ends
    own_codecs: Vec<AudioCodec>, // the formats other than Copy that kept audio tracks have of their own
    burned: bool,                // some kept subtitle track is burned in
    grouped: bool,               // a header stands before the rows of each profile
    problems: Vec<Vec<Problem>>, // what is to be checked in each row
}

impl MainWindow {
    fn snapshot(&self) -> Snap {
        let now = self.run_control().map_or_else(Instant::now, |c| c.now());
        let paused = self.paused();
        let l = self.list.lock().unwrap();
        let mut snap =
            Snap { rows: vec![], picked: None, runs: 0, done: 0, failed: 0, retry: false, overall: 0., total: None, own_codecs: vec![], burned: false, grouped: grouped(&l), problems: vec![] };
        let mut sum = 0.;
        let mut timed = vec![];
        let one = self.sel.ids().len() == 1;
        // a file is not missed while files are still being read
        let problems = judge(&l, !self.busy());
        for (e, found) in l.iter().zip(&problems) {
            if let Some(j) = &e.job {
                snap.burned |= j.media.tracks.iter().any(|t| t.keep && t.kind == Kind::Subtitle && t.burn);
                for c in j.media.tracks.iter().filter(|t| t.keep).filter_map(|t| t.audio).map(|a| a.codec) {
                    if c != AudioCodec::Copy && !snap.own_codecs.contains(&c) {
                        snap.own_codecs.push(c);
                    }
                }
            }
            let name = e.path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            let (mut summary, mut summary_warn) = match (&e.job, &e.error) {
                (Some(j), _) => match text::bad_trim(j, e.options.mode) {
                    Some(why) => (why.to_string(), true),
                    None => {
                        let mut line = text::summary(&j.media, text::trimmed(j, e.options.mode), text::stretch(j, &e.options));
                        let extras = text::extras(j);
                        if !extras.is_empty() {
                            line = format!("{line}{}{extras}", text::GAP);
                        }
                        // last, so that a narrow row cuts it before the file's facts
                        let does = text::job_summary(j, &e.options);
                        if !does.is_empty() {
                            line = format!("{line}{}{does}", text::GAP);
                        }
                        (line, false)
                    }
                },
                (None, Some(err)) => (err.lines().next().unwrap_or("").to_string(), true),
                (None, None) if e.later => ("Click to read the script".to_string(), false),
                (None, None) => ("Reading...".to_string(), false),
            };
            let why = text::problems(found);
            let (info, info_warn) = match (&e.job, e.note) {
                (_, Some(note)) => (note.to_string(), true),
                (None, None) => (summary.clone(), summary_warn),
                (Some(j), None) => match text::bad_trim(j, e.options.mode) {
                    Some(bad) => (bad.to_string(), true),
                    None if why.is_empty() => (text::extras(j), false),
                    None => (why.clone(), true),
                },
            };
            if !why.is_empty() {
                (summary, summary_warn) = (format!("{why}{}{summary}", text::GAP), true);
            }
            if let Some(note) = e.note {
                (summary, summary_warn) = (format!("{note}{}{summary}", text::GAP), true);
            }
            let selected = self.sel.contains(e.id);
            if self.sel.main() == Some(e.id) {
                snap.picked = Some(Picked {
                    id: e.id,
                    name: name.clone(),
                    job: e.job.clone(),
                    error: e.error.clone(),
                    running: matches!(e.state, State::Running { .. }),
                });
            }
            let (tone, progress) = match &e.state {
                State::Failed { .. } => (Tone::Warn, None),
                State::Cancelled => (Tone::Dim, None),
                State::Running { progress, .. } => (Tone::Normal, Some(*progress)),
                _ => (Tone::Normal, None),
            };
            snap.retry |= matches!(e.runs(), Some(State::Failed { .. }));
            if e.in_run {
                snap.runs += 1;
                // one that could not be read is not converted
                if self.running && e.error.is_none() {
                    timed.push((&e.state, text::cost(e.job.as_ref(), e.options.mode), settings::speed_key(&e.options)));
                }
                match &e.state {
                    State::Done { .. } => {
                        snap.done += 1;
                        sum += 1.;
                    }
                    State::Failed { .. } | State::Cancelled => {
                        snap.failed += usize::from(matches!(e.state, State::Failed { .. }));
                        sum += 1.;
                    }
                    State::Running { progress, .. } => sum += progress.clamp(0., 1.),
                    State::Waiting => {}
                }
            }
            snap.rows.push(Row {
                id: e.id,
                name,
                summary,
                summary_warn,
                status: match &e.state {
                    State::Running { progress, .. } if paused => text::paused(*progress),
                    state => text::status(state),
                },
                tone,
                progress,
                running: progress.is_some(),
                selected,
                copies: self.can_copy(e),
                profile: e.profile.clone(),
                info,
                info_warn,
                check: !found.is_empty(),
                unread: e.job.is_none() && e.error.is_none(),
                lone: one && selected,
            });
        }
        if snap.runs > 0 {
            snap.overall = sum / snap.runs as f32;
        }
        if self.running && !paused {
            snap.total = text::total_left(&timed, now);
        }
        snap.problems = problems;
        snap
    }
}

/// The line before the rows of one profile: a click selects them, the chevron hides or shows them. `flat`: the one
/// line of a list without groups, which has no chevron. `each`: what all its rows say.
#[allow(clippy::too_many_arguments)]
fn group_header(profile: Option<String>, nth: usize, ids: Vec<u64>, each: Option<String>, flat: bool, closed: bool, selected: bool, first: bool, c: Colors, this: &Me, window: &mut Window, cx: &mut App) -> AnyElement {
    let name = profile.clone().unwrap_or_else(|| "No profile".into());
    let title = match &profile {
        Some(_) => format!("{name} \u{b7} {}", text::count_files(ids.len())),
        None if flat => text::count_files(ids.len()),
        None => name,
    };
    let each = each.map(|info| format!("{info} each"));
    let said = each.as_ref().map_or_else(|| title.clone(), |each| format!("{title}, {each}"));
    let id = ElementId::from(SharedString::from(format!("group-{nth}-{profile:?}")));
    let focus = window.use_keyed_state(id.clone(), cx, |_, cx| cx.focus_handle().tab_stop(true)).read(cx).clone();
    let ring = focus.is_focused(window) && widgets::keyboard(cx);
    let (select, keys, fold) = (this.downgrade(), this.downgrade(), this.downgrade());
    let (clicked, pressed, key) = (ids.clone(), ids, profile.clone());
    div()
        .id(id)
        .track_focus(&focus)
        .relative()
        .flex_none()
        .h(px(26.))
        .px(px(12.))
        .flex()
        .flex_row()
        .items_center()
        .gap(px(6.))
        .text_size(px(12.))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(c.dim)
        .role(Role::Button)
        .aria_label(SharedString::from(said))
        .when(!flat, |d| d.aria_expanded(!closed))
        .when(first, |d| d.rounded_t(px(theme::RADIUS)))
        .when(!selected, |d| d.hover(|s| s.bg(c.ctl_hover)))
        // selected rows hidden by it show here
        .when(selected, |d| d.bg(c.pick))
        .child(div().absolute().left_0().right_0().bottom_0().h(px(1.)).bg(c.panel_line))
        .on_mouse_down(MouseButton::Left, |_, _, cx| widgets::set_keyboard(false, cx))
        .on_click(move |e, window, cx| {
            if !e.is_keyboard() {
                select
                    .update(cx, |t, cx| {
                        t.select_group(clicked.clone(), cx);
                        window.focus(&t.list_focus, cx);
                    })
                    .ok();
            }
        })
        .on_key_down(move |e: &KeyDownEvent, _, cx| {
            widgets::set_keyboard(true, cx);
            match e.keystroke.key.as_str() {
                "enter" | "space" => keys.update(cx, |t, cx| t.select_group(pressed.clone(), cx)).ok(),
                "left" if !flat => keys.update(cx, |t, cx| t.collapse(&key, true, cx)).ok(),
                "right" if !flat => keys.update(cx, |t, cx| t.collapse(&key, false, cx)).ok(),
                _ => return,
            };
            cx.stop_propagation();
        })
        .when(!flat, |d| {
            d.child(
                div()
                    .id("chevron")
                    .flex_none()
                    .size(px(16.))
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(chevron(closed, c.dim))
                    .on_click(move |e, _, cx| {
                        // or the click would reach the header and select the group
                        cx.stop_propagation();
                        if !e.is_keyboard() {
                            fold.update(cx, |t, cx| t.collapse(&profile, !closed, cx)).ok();
                        }
                    }),
            )
        })
        .child(div().flex_1().min_w(px(0.)).overflow_hidden().whitespace_nowrap().text_ellipsis().child(title))
        .when_some(each, |d, each| d.child(div().flex_none().max_w(px(300.)).overflow_hidden().whitespace_nowrap().text_ellipsis().font_weight(FontWeight::NORMAL).child(each)))
        .when(ring, |d| d.child(div().absolute().inset_0().border_2().border_color(c.accent)))
        .into_any_element()
}

/// Points right when its group is closed, down when it is open.
fn chevron(closed: bool, color: Rgba) -> impl IntoElement {
    canvas(
        |_, _, _| (),
        move |b, _, window, _| {
            let at = |x: f32, y: f32| b.origin + point(px(x), px(y));
            let mut path = PathBuilder::stroke(px(1.5)).with_style(PathStyle::Stroke(StrokeOptions {
                line_width: 1.5,
                line_cap: LineCap::Round,
                line_join: LineJoin::Round,
                ..StrokeOptions::default()
            }));
            let [a, m, z] = if closed { [(3., 1.5), (7., 5.), (3., 8.5)] } else { [(1.5, 3.), (5., 7.), (8.5, 3.)] };
            path.move_to(at(a.0, a.1));
            path.line_to(at(m.0, m.1));
            path.line_to(at(z.0, z.1));
            if let Ok(path) = path.build() {
                window.paint_path(path, color);
            }
        },
    )
    .w(px(10.))
    .h(px(10.))
}

fn file_row(r: Row, pos: usize, total: usize, headed: bool, c: Colors, this: &Me) -> impl IntoElement {
    let id = r.id;
    // a long list takes one line for each
    let compact = total > 4;
    let small = move |b: IconButton| if compact { b.with(|d| d.h(px(26.))) } else { b };
    // duplicates share a name: the summary tells them apart
    let said = format!("{}, {}", r.name, r.summary);
    let select = this.downgrade();
    let remove = act(this, move |t, _, cx| t.remove(id, cx));
    let duplicate = act(this, move |t, _, cx| {
        // or the click would reach the row and select this one again
        cx.stop_propagation();
        t.duplicate(&[id], cx);
    });
    let tone = match r.tone {
        Tone::Normal => c.text,
        Tone::Dim => c.dim,
        Tone::Warn => c.warn,
    };
    let drag = SourceDrag { id, pos, name: r.name.clone().into() };
    let accent = c.accent;
    // a row's buttons show under the pointer, on the one selected row and with the keyboard on them
    let group = SharedString::from(format!("row-{id}"));
    let hides = !r.lone;
    let quiet = {
        let group = group.clone();
        move |b: IconButton| if hides { b.reveal(group.clone()) } else { b }
    };
    div()
        .id(ElementId::from(SharedString::from(format!("source-{id}"))))
        .group(group)
        .relative()
        .flex_none()
        .h(px(if compact { 28. } else { 48. }))
        .px(px(12.))
        .flex()
        .flex_row()
        .items_center()
        .gap(px(10.))
        .role(Role::ListItem)
        .aria_label(SharedString::from(said.clone()))
        .aria_selected(r.selected)
        .aria_position_in_set(pos + 1)
        .aria_size_of_set(total)
        // the first one stays inside the frame's corners
        .when(pos == 0 && !headed, |d| d.rounded_t(px(theme::RADIUS)))
        .when(!r.selected, |d| d.hover(|s| s.bg(c.ctl_hover)))
        .when(r.selected, |d| d.bg(c.pick))
        .child(div().absolute().left_0().right_0().bottom_0().h(px(1.)).bg(c.panel_line))
        .on_mouse_down(MouseButton::Left, |_, _, cx| widgets::set_keyboard(false, cx))
        .on_click(move |e, window, cx| {
            let held = e.modifiers();
            select.update(cx, |t, cx| t.select(id, held.secondary(cx), held.shift, window, cx)).ok();
        })
        .when(!r.running, |d| d.on_drag(drag, |drag, _, _, cx| cx.new(|_| drag.clone())))
        // the line is on the side the dragged row will land
        .drag_over::<SourceDrag>(move |s, from, _, _| match from.pos.cmp(&pos) {
            std::cmp::Ordering::Greater => s.border_t_2().border_color(accent),
            std::cmp::Ordering::Less => s.border_b_2().border_color(accent),
            std::cmp::Ordering::Equal => s,
        })
        .on_drop(act_on(this, move |t, from: &SourceDrag| t.drop_source(from.id, id)))
        .child(if compact {
            div()
                .flex_1()
                .min_w(px(0.))
                .flex()
                .flex_row()
                .items_center()
                .gap(px(10.))
                .child(div().flex_1().min_w(px(0.)).overflow_hidden().whitespace_nowrap().text_ellipsis().font_weight(FontWeight::SEMIBOLD).child(r.name.clone()))
                .child(
                    div()
                        .flex_none()
                        .max_w(px(300.))
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .text_ellipsis()
                        .text_size(px(12.))
                        .text_color(if r.info_warn { c.warn } else { c.dim })
                        .child(r.info),
                )
        } else {
            div()
                .flex_1()
                .min_w(px(0.))
                .flex()
                .flex_col()
                .child(div().overflow_hidden().whitespace_nowrap().text_ellipsis().font_weight(FontWeight::SEMIBOLD).child(r.name.clone()))
                .child(
                    div()
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .text_ellipsis()
                        .text_size(px(12.))
                        .text_color(if r.summary_warn { c.warn } else { c.dim })
                        .child(r.summary),
                )
        })
        .when(!r.status.is_empty(), |d| {
            d.child(
                div()
                    .flex_none()
                    .max_w(px(320.))
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_ellipsis()
                    .text_color(tone)
                    .child(r.status),
            )
        })
        .when(r.copies, |d| {
            d.child(small(quiet(IconButton::new(format!("duplicate-{id}"), format!("Duplicate {said}")).glyph(two_pages(c.dim)).on_click(duplicate))))
        })
        .when(!r.running, |d| {
            d.child(small(quiet(
                IconButton::new(format!("remove-{id}"), format!("Remove {said}"))
                    .glyph(cross(c.dim))
                    .on_click(remove),
            )))
        })
        .when_some(r.progress, |d, p| {
            d.child(
                div()
                    .absolute()
                    .left(px(12.))
                    .right(px(12.))
                    .bottom_0()
                    .h(px(2.))
                    .bg(c.track)
                    .child(div().h_full().w(relative(p.clamp(0., 1.))).bg(c.accent)),
            )
        })
}

/// `pos`: its place in the output's order; `mark`: said after its columns; `edit`: whether its edit line is open,
/// None where there is no such button.
#[allow(clippy::too_many_arguments)]
fn track_row(pos: usize, i: usize, t: &Track, mark: &str, edit: Option<bool>, id: u64, locked: bool, o: &Options, installed: &[AudioCodec], c: Colors, this: &Me) -> impl IntoElement {
    let convert = o.mode == Mode::Convert;
    let mut parts = text::track_label(t);
    if let Some(last) = parts.last_mut() {
        last.push_str(mark);
    }
    if let Some(name) = t.file.as_ref().and_then(|f| f.file_name()) {
        parts.push(name.to_string_lossy().into_owned());
    }
    let label = parts.iter().filter(|p| !p.is_empty()).cloned().collect::<Vec<_>>().join(", ");
    let said = label.clone();
    // the kind, the language and the format line up from row to row
    let widths = [56., 40., 88.].into_iter().chain(std::iter::repeat(0.));
    let columns = widths.zip(parts).map(|(w, p)| (w, p.into())).collect();
    let mut langs: Vec<String> = LANGS.iter().map(|l| l.to_string()).collect();
    if !langs.contains(&t.lang) {
        langs.push(t.lang.clone());
    }
    let at = langs.iter().position(|l| *l == t.lang).unwrap_or(0);
    let items: Vec<SharedString> = langs.iter().map(|l| SharedString::from(l.clone())).collect();
    div()
        .flex_none()
        .min_h(px(theme::HEIGHT))
        .flex()
        .flex_row()
        .flex_wrap()
        .items_center()
        .gap(px(8.))
        .child(
            div().flex_1().min_w(px(250.)).overflow_hidden().child(
                CheckBox::new(format!("track-{id}-{i}"), label, t.keep)
                    .columns(columns)
                    .enabled(!locked)
                    .on_change(act1(this, move |t, on: bool, _, _| t.set_keep(id, i, on))),
            ),
        )
        // on a second line where the window is too narrow for the track's name beside them
        .child(
            div()
                .flex_none()
                .ml_auto()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(8.))
                .when(convert && t.kind == Kind::Audio, |d| {
                    let mut formats: Vec<SharedString> = vec!["Same as output".into()];
                    let offered = AudioCodec::offered(installed, t.audio.map_or(AudioCodec::Copy, |own| own.codec));
                    formats.extend(offered.iter().map(|a| audio_label(*a, installed)));
                    let at = t.audio.map_or(0, |own| 1 + offered.iter().position(|a| *a == own.codec).unwrap_or(0));
                    let enabled = !locked && t.keep;
                    // a newly chosen format starts in the Output tab's mode
                    let picks: Vec<AudioPick> = offered.iter().map(|c| o.pick(*c, o.rate(*c), t.audio.map(|own| own.number))).collect();
                    d.child(
                        Dropdown::new(format!("audio-{id}-{i}"), "Audio format", formats, at)
                            .width(140.)
                            .enabled(enabled)
                            .on_select(act1(this, move |t, to: usize, _, _| {
                                t.set_audio(id, i, to.checked_sub(1).map(|n| picks[n]))
                            })),
                    )
                    .when_some(t.audio.filter(|own| !own.codec.choices(own.rate).is_empty()), |d, own| {
                        let AudioPick { codec, rate, number, bits } = own;
                        let modes = codec.rates();
                        let picks: Vec<AudioPick> = modes.iter().map(|r| o.pick(codec, Some(*r), Some(number))).collect();
                        let mode_labels: Vec<SharedString> = modes.iter().map(|r| SharedString::from(r.label())).collect();
                        let choices = codec.choices(rate);
                        let labels: Vec<SharedString> = choices.iter().map(|n| SharedString::from(codec.choice_label(rate, *n))).collect();
                        d.child(if codec == AudioCodec::Flac {
                            Dropdown::new(format!("audio-bits-{id}-{i}"), "Bit depth", bit_depths(), bits_at(bits))
                                .width(150.)
                                .enabled(enabled)
                                .on_select(act1(this, move |t, to: usize, _, _| t.set_audio(id, i, Some(AudioPick { bits: FLAC_BITS[to], ..own }))))
                        } else {
                            Dropdown::new(format!("audio-rate-{id}-{i}"), "Rate mode", mode_labels, modes.iter().position(|r| Some(*r) == rate).unwrap_or(0))
                                .width(150.)
                                .enabled(enabled)
                                .on_select(act1(this, move |t, to: usize, _, _| t.set_audio(id, i, Some(picks[to]))))
                        })
                        .child(
                            Dropdown::new(format!("audio-number-{id}-{i}"), number_name(codec), labels, choices.iter().position(|b| *b == number).unwrap_or(0))
                                .width(100.)
                                .enabled(enabled)
                                .on_select(act1(this, move |t, to: usize, _, _| t.set_audio(id, i, Some(AudioPick { number: choices[to], ..own })))),
                        )
                    })
                })
                .when(convert && t.kind == Kind::Subtitle, |d| {
                    d.child(
                        Dropdown::new(format!("burn-{id}-{i}"), "Subtitles", vec!["Copy".into(), "Burn in".into()], (t.burn && o.video != VideoCodec::Copy) as usize)
                            .width(140.)
                            .enabled(!locked && t.keep && o.video != VideoCodec::Copy)
                            .on_select(act1(this, move |t, to: usize, _, _| t.set_burn(id, i, to == 1))),
                    )
                })
                .when(t.file.is_some(), |d| {
                    d.child(
                        Dropdown::new(format!("lang-{id}-{i}"), "Language", items, at)
                            .width(90.)
                            .enabled(!locked)
                            .on_select(act1(this, move |t, to: usize, _, _| t.set_lang(id, i, langs[to].clone()))),
                    )
                    .child(
                        IconButton::new(format!("track-remove-{id}-{i}"), "Remove track")
                            .glyph(cross(c.dim))
                            .on_click(act(this, move |t, _, _| t.remove_track(id, i))),
                    )
                })
                // last, so that Tab goes from it into the line it opens
                .when_some(edit, |d, open| {
                    let said = format!("{} name and flags of {said}", if open { "Close the" } else { "Edit the" });
                    d.child(
                        IconButton::new(format!("track-edit-{id}-{i}"), said)
                            .glyph(pencil(if open { c.accent } else { c.dim }))
                            .on_click(act(this, move |t, w, cx| t.toggle_track(id, i, pos, w, cx))),
                    )
                }),
        )
}

/// A line under the tracks for a file the output gets besides them: what it is and a button that takes it out.
fn added_line(key: String, what: &str, file: &Path, locked: bool, c: Colors, remove: impl Fn(&mut Window, &mut App) + 'static) -> AnyElement {
    let name = file.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let said = format!("{what}: {name}");
    div()
        .flex_none()
        .h(px(theme::HEIGHT))
        .flex()
        .flex_row()
        .items_center()
        .gap(px(8.))
        .child(div().flex_1().min_w(px(0.)).overflow_hidden().whitespace_nowrap().text_ellipsis().child(said.clone()))
        .child(IconButton::new(key, format!("Remove {said}")).enabled(!locked).glyph(cross(c.dim)).on_click(remove))
        .into_any_element()
}

/// FLAC_BITS by name.
fn bit_depths() -> Vec<SharedString> {
    vec!["Same as source".into(), "16-bit".into(), "24-bit".into()]
}

fn bits_at(bits: u32) -> usize {
    FLAC_BITS.iter().position(|b| *b == bits).unwrap_or(0)
}

/// What `AudioCodec::choices` are.
fn number_name(codec: AudioCodec) -> &'static str {
    if codec == AudioCodec::Flac { "Compression" } else { "Audio bitrate" }
}

/// The Output tab's rate mode of an encoder, or FLAC's bit depth.
fn rate_pick(codec: AudioCodec, rate: Option<RateMode>, bits: u32, enabled: bool, this: &Me) -> Dropdown {
    if codec == AudioCodec::Flac {
        return Dropdown::new("flac-bits", "Bit depth", bit_depths(), bits_at(bits))
            .width(150.)
            .enabled(enabled)
            .on_select(act1(this, |t, i: usize, _, _| t.edit_options(|o| o.flac_bits = FLAC_BITS[i])));
    }
    let rates = codec.rates();
    let labels: Vec<SharedString> = rates.iter().map(|r| SharedString::from(r.label())).collect();
    let id = if codec == AudioCodec::Opus { "opus-rate" } else { "aac-rate" };
    Dropdown::new(id, "Rate mode", labels, rates.iter().position(|r| Some(*r) == rate).unwrap_or(0))
        .width(150.)
        .enabled(enabled)
        .on_select(act1(this, move |t, i: usize, _, _| {
            if codec == AudioCodec::Opus {
                t.edit_options(|o| o.opus_rate = rates[i]);
            } else {
                t.edit_options(|o| o.aac_rate = rates[i]);
            }
        }))
}

impl MainWindow {
    /// The filter engine: not installed, installed, or being worked on.
    fn filters_row(&self, row: Div, c: Colors, this: &Me) -> Div {
        let f = &self.filters;
        let free = !self.running && f.op().is_none();
        let click = |op: Op| act(this, move |t, _, cx| t.start_filters(op, cx));
        if f.op().is_some_and(|op| !op.tools() && !op.tensorrt() && !op.pytorch()) {
            return row
                .child(div().flex_none().child(f.progress().unwrap_or_default()))
                .child(Btn::new("engine-cancel", "Cancel").on_click(act(this, |t, _, _| t.filters.cancel())));
        }
        let row = match &f.installed {
            _ if !engine::runs_here() => row.child(div().flex_none().text_color(c.dim).child("Needs a processor with SSE4.2")),
            None => row
                .child(div().flex_none().text_color(c.dim).child(NO_ENGINE_YET))
                .child(Btn::new("engine-install", "Install").enabled(free).on_click(click(Op::Install))),
            Some(e) => {
                let gpu = if e.gpu { " (GPU)" } else if e.vulkan { " (Vulkan)" } else { "" };
                let said = status_text(&e.status, e.asked, engine::now());
                let stale = engine::now().saturating_sub(e.asked) > 86_400;
                row.child(div().flex_none().child(format!("VapourSynth R{}{gpu}", e.version)))
                    .child(div().flex_none().text_color(c.dim).child(said))
                    // "Update all" is for the tools only, and an automatic check may have failed
                    .when(e.status != Status::Current || stale || !self.shown.auto_update, |d| {
                        d.child(Btn::new("engine-update", "Update").enabled(free).on_click(click(Op::Update)))
                    })
            }
        };
        // the status says "Up to date" already
        row.when_some(f.note.clone().filter(|(note, _)| note != "Up to date"), |d, (note, warn)| {
            d.child(
                div()
                    .id("engine-note")
                    .flex_1()
                    .min_w(px(0.))
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_ellipsis()
                    .text_color(if warn { c.warn } else { c.dim })
                    .aria_label(SharedString::from(note.clone()))
                    .child(note),
            )
        })
    }

    /// TensorRT, under the filter engine where the graphics card can use it.
    fn tensorrt_row(&self, c: Colors, this: &Me) -> Option<Div> {
        let f = &self.filters;
        let state = f.tensorrt.filter(|_| f.installed.is_some())?;
        let free = !self.running && f.op().is_none();
        let click = |op: Op| act(this, move |t, _, cx| t.start_filters(op, cx));
        let row = div().flex().flex_row().flex_wrap().items_center().gap(px(8.)).min_h(px(theme::HEIGHT));
        if f.op().is_some_and(Op::tensorrt) {
            return Some(
                row.child(div().flex_none().child(f.progress().unwrap_or_default())).when(!matches!(f.op(), Some(Op::TensorRtRemove)), |d| {
                    d.child(Btn::new("tensorrt-cancel", "Cancel").on_click(act(this, |t, _, _| t.filters.cancel())))
                }),
            );
        }
        let text = |t: &'static str| div().min_w(px(0.)).text_color(c.dim).child(t);
        let install = |row: Div| row.child(Btn::new("tensorrt-install", "Install").enabled(free).on_click(click(Op::TensorRt)));
        let remove = |row: Div| row.child(Btn::new("tensorrt-remove", "Remove").enabled(free).on_click(click(Op::TensorRtRemove)));
        let row = match state {
            tensorrt::State::Absent => install(row.child(text(
                "TensorRT is not installed (2 GB download, 600 to 900 MB on disk). Faster AI models on this NVIDIA card.",
            ))),
            tensorrt::State::Outdated => remove(install(row.child(text("TensorRT must be installed again (2 GB download, 600 to 900 MB on disk).")))),
            tensorrt::State::OldDriver { installed } => row
                .child(text("TensorRT can make AI models faster on this card. Update the NVIDIA driver first."))
                .when(installed, remove),
            tensorrt::State::Unusable => remove(row.child(text("TensorRT cannot be used on this PC now. If the card should support it, restart the PC."))),
            tensorrt::State::Installed => remove(row.child(div().flex_none().child(format!("TensorRT {}", tensorrt::VERSION)))),
        };
        Some(row.when_some(f.tensorrt_note.clone(), |d, (note, warn)| {
            d.child(div().min_w(px(0.)).text_color(if warn { c.warn } else { c.dim }).child(note))
        }))
    }

    /// PyTorch models, under TensorRT where the filter engine runs AI models.
    fn pytorch_row(&self, c: Colors, this: &Me) -> Option<Div> {
        let f = &self.filters;
        let state = f.pytorch.filter(|_| f.installed.is_some())?;
        let free = !self.running && f.op().is_none();
        let click = |op: Op| act(this, move |t, _, cx| t.start_filters(op, cx));
        let row = div().flex().flex_row().flex_wrap().items_center().gap(px(8.)).min_h(px(theme::HEIGHT));
        if f.op().is_some_and(Op::pytorch) {
            return Some(
                row.child(div().flex_none().child(f.progress().unwrap_or_default())).when(!matches!(f.op(), Some(Op::PyTorchRemove)), |d| {
                    d.child(Btn::new("pytorch-cancel", "Cancel").on_click(act(this, |t, _, _| t.filters.cancel())))
                }),
            );
        }
        let text = |t: String| div().min_w(px(0.)).text_color(c.dim).child(t);
        let install = |row: Div| row.child(Btn::new("pytorch-install", "Install").enabled(free).on_click(click(Op::PyTorch)));
        let remove = |row: Div| row.child(Btn::new("pytorch-remove", "Remove").enabled(free).on_click(click(Op::PyTorchRemove)));
        let row = match state {
            pytorch::State::Absent => install(row.child(text(format!(
                "PyTorch models are not installed ({}). Opens .pth and .safetensors AI models.",
                pytorch::SIZE
            )))),
            pytorch::State::Outdated => remove(install(row.child(text(format!("PyTorch models must be installed again ({}).", pytorch::SIZE))))),
            pytorch::State::Unusable => remove(row.child(text("PyTorch models cannot be used with this filter engine.".into()))),
            pytorch::State::Installed => remove(row.child(div().flex_none().child(format!("PyTorch {}", pytorch::VERSION)))),
        };
        Some(row.when_some(f.pytorch_note.clone(), |d, (note, warn)| {
            d.child(div().min_w(px(0.)).text_color(if warn { c.warn } else { c.dim }).child(note))
        }))
    }

    /// The command-line tools: the automatic updates (the engine's too), and what the last operation did.
    fn tools_row(&self, row: Div, c: Colors, this: &Me) -> Div {
        let f = &self.filters;
        let free = !self.running && f.op().is_none();
        if f.op().is_some_and(|op| op.tools()) {
            return row
                .child(div().min_w(px(0.)).overflow_hidden().whitespace_nowrap().text_ellipsis().child(f.progress().unwrap_or_default()))
                .child(Btn::new("tools-cancel", "Cancel").on_click(act(this, |t, _, _| t.filters.cancel())));
        }
        // the summary stands where there is nothing else to say
        let said = match &f.tools_note {
            Some((note, warn)) if note != "Up to date" && (*warn || !self.misfit()) => Some((note.clone(), if *warn { c.warn } else { c.dim })),
            _ => self.versions().map(|(text, new)| (text, if self.misfit() { c.warn } else if new { c.accent } else { c.dim })),
        };
        row.child(
            CheckBox::new("auto-update", "Update automatically", self.shown.auto_update)
                .on_change(act1(this, |t, on: bool, _, _| t.shown.auto_update = on)),
        )
        .child(
            Btn::new("tools-update", "Update all")
                .enabled(free)
                .on_click(act(this, |t, _, cx| t.start_filters(Op::Tools(Updates::All), cx))),
        )
        .when_some(said, |d, (note, color)| {
            d.child(
                div()
                    .id("tools-note")
                    .flex_1()
                    .min_w(px(0.))
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_ellipsis()
                    .text_color(color)
                    .aria_label(SharedString::from(note.clone()))
                    .child(note),
            )
        })
    }

    /// A row for each tool.
    fn tool_rows(&self, c: Colors, this: &Me) -> Vec<Div> {
        let row = || div().flex().flex_row().items_center().gap(px(8.));
        let Some(items) = &self.tool_items else {
            return vec![row().child(div().text_color(c.dim).child("Reading..."))];
        };
        let free = !self.running && self.filters.op().is_none();
        let cell = |width: f32, text: String| div().flex_none().w(px(width)).overflow_hidden().whitespace_nowrap().text_ellipsis().child(text);
        let now = engine::now();
        items
            .iter()
            .enumerate()
            .map(|(i, item)| {
                let tool = item.tool;
                let button = |id: &str, label: &'static str, op: Op| {
                    Btn::new(SharedString::from(format!("tool-{id}-{i}")), label)
                        .enabled(free)
                        .on_click(act(this, move |t, _, cx| t.start_filters(op, cx)))
                };
                let update = Op::Tools(Updates::One(tool));
                let row = row().flex_wrap().min_h(px(theme::HEIGHT)).child(cell(if cfg!(windows) { 90. } else { 110. }, item.name.to_string()));
                if !item.present {
                    let row = row.child(cell(110., "Not installed".into()).text_color(c.dim));
                    let why = match tool {
                        Tool::SvtAv1 if cpu() != Cpu::Avx2 => Some("Needs a processor with AVX2"),
                        // they cannot be tested, nor used, without their brand of graphics
                        Tool::Nvencc if !item.card => Some("Needs an NVIDIA graphics card"),
                        Tool::Vceencc if !item.card => Some("Needs an AMD graphics card"),
                        Tool::Qsvencc if !item.card => Some("Needs Intel graphics"),
                        _ => None,
                    };
                    return match why {
                        Some(why) => row.child(div().flex_1().min_w(px(0.)).text_color(c.dim).child(why)),
                        None => row.child(cell(210., String::new())).child(button("update", "Install", update)),
                    };
                }
                // Synmux can only put its own beside it
                if item.system {
                    let version = if item.version.is_empty() { "Unknown version".to_string() } else { item.version.clone() };
                    let row = row.child(cell(110., version)).child(cell(210., "The system's".into()).text_color(c.dim));
                    return row.when(item.card, |d| d.child(button("update", "Install Synmux's", update)));
                }
                let version = if item.version.is_empty() { "Unknown version".to_string() } else { item.version.clone() };
                let color = match item.status {
                    Status::Newer(_) => c.accent,
                    Status::Misfit => c.warn,
                    _ => c.dim,
                };
                let (status, color) = match item.needs_files {
                    true => ("Needs Apple's files".to_string(), c.warn),
                    false if item.needs_wine => ("Needs Wine".to_string(), c.warn),
                    // the line above the list says it for all that are up to date
                    false if item.status == Status::Current => (String::new(), color),
                    false => (status_text(&item.status, item.asked, now), color),
                };
                row.child(cell(110., version))
                    .child(cell(210., status).text_color(color))
                    .when(item.status != Status::Current || item.needs_wine, |d| d.child(button("update", "Update", update)))
                    .when(item.needs_files, |d| {
                        let choose = act(this, |t, window, cx| t.browse(Dialog::ITunes, window, cx));
                        let d = d.child(Btn::new("qaac-get", "Get iTunes").on_click(act(this, |_, _, cx| cx.open_url(ITUNES))));
                        let d = d.child(Btn::new("qaac-itunes", "Choose installer...").enabled(free).on_click(choose));
                        let d = d.when_some(self.filters.found.clone(), |d, (path, about)| {
                            let take = act(this, move |t, _, cx| t.picked_itunes(path.clone(), true, cx));
                            let d = d.child(Btn::new("qaac-found", "Use the one in Downloads").enabled(free).on_click(take));
                            // Windows checks its signature at the click; elsewhere the user judges by this
                            d.when(!cfg!(windows), |d| d.child(div().text_color(c.dim).child(about)))
                        });
                        d.child(Btn::new("qaac-folder", "Open folder").on_click(act(this, |t, _, _| {
                            // qaac looks beside its exe before the PATH
                            let beside = t.tools.qaac.with_file_name("QTfiles64");
                            let dir = if beside.is_dir() { beside } else { apple_dir(&t.tools.qaac) };
                            let _ = std::fs::create_dir_all(&dir);
                            open_dir(&dir);
                        })))
                    })
            })
            .collect()
    }

    /// One line for all that is installed, and whether an update is among it.
    fn versions(&self) -> Option<(String, bool)> {
        let items = self.tool_items.as_deref()?;
        let tools = items.iter().filter(|i| i.present && !i.system).map(|i| (&i.status, i.asked));
        summary(tools.chain(self.filters.installed.as_ref().map(|e| (&e.status, e.asked))), engine::now())
    }

    /// Whether a tool cannot run on this processor.
    fn misfit(&self) -> bool {
        self.tool_items.iter().flatten().any(|i| i.present && i.status == Status::Misfit)
    }

    /// The selected source's tracks.
    fn tracks_tab(&self, mut panel: Section, picked: &Option<Picked>, sources: usize, c: Colors, this: &Me) -> Section {
        let o = &self.shown;
        let row = || div().flex().flex_row().items_center().gap(px(8.));
        let header = {
            let (id, can) = picked.as_ref().map_or((0, false), |p| (p.id, p.job.is_some() && !p.running));
            row()
                .min_h(px(theme::HEIGHT))
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.))
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .text_ellipsis()
                        .text_color(c.dim)
                        .child(picked.as_ref().map_or("No source selected".to_string(), |p| p.name.clone())),
                )
                // Extract is for the tracks a source already has
                .when(o.mode == Mode::Convert, |d| {
                    let items = vec!["Track".into(), "Attachment".into(), "Chapters file".into()];
                    d.child(Dropdown::menu("tracks-add", "Add track", items).width(112.).of(Some(id)).enabled(can).on_select(act1(this, move |t, to: usize, w, cx| {
                        t.browse([Dialog::Track(id), Dialog::Attach(id), Dialog::Chapters(id)][to], w, cx)
                    })))
                })
                .when(sources > 1, |d| {
                    d.child(Btn::new("apply-all", "Apply to all").enabled(can).on_click(act(this, |t, _, _| t.apply_to_all())))
                })
        };
        panel = panel.child(header);
        match picked {
            Some(Picked { id, job: Some(job), running: locked, .. }) => {
                let (id, locked) = (*id, *locked);
                let mut rows: Vec<gpui::AnyElement> = vec![];
                let line = |b: CheckBox| div().flex_none().h(px(theme::HEIGHT)).flex().items_center().child(div().flex_1().min_w(px(0.)).child(b)).into_any_element();
                for (pos, i) in job.track_order().into_iter().enumerate() {
                    rows.push(self.track_item(pos, i, job, id, locked, c, this));
                }
                if job.media.chapters > 0 {
                    rows.push(line(
                        CheckBox::new(format!("chapters-{id}"), format!("Chapters ({})", job.media.chapters), job.keep_chapters)
                            .enabled(!locked)
                            .on_change(act1(this, move |t, on: bool, _, _| t.edit_tracks(id, |j| j.keep_chapters = on))),
                    ));
                }
                if job.media.attachments > 0 {
                    rows.push(line(
                        CheckBox::new(format!("attachments-{id}"), format!("Attachments ({})", job.media.attachments), job.keep_attachments)
                            .enabled(!locked)
                            .on_change(act1(this, move |t, on: bool, _, _| t.edit_tracks(id, |j| j.keep_attachments = on))),
                    ));
                }
                // Extract writes the source's tracks as they are
                if o.mode == Mode::Convert {
                    for (k, file) in job.edits.attach.iter().enumerate() {
                        let path = file.clone();
                        let remove = act(this, move |t, _, _| t.remove_attachment(id, &path));
                        rows.push(added_line(format!("attach-remove-{id}-{k}"), "Attachment", file, locked, c, remove));
                    }
                    if let Some(file) = &job.edits.chapters {
                        let remove = act(this, move |t, _, _| t.set_chapters_file(id, None));
                        rows.push(added_line(format!("chapters-file-remove-{id}"), "Chapters file", file, locked, c, remove));
                    }
                    if o.container == Container::Mp4 && !job.edits.attach.is_empty() {
                        rows.push(div().flex_none().text_color(c.dim).child(text::NO_MP4_ATTACHMENTS).into_any_element());
                    }
                }
                panel = panel.child(
                    div().id("tracks").max_h(px(170.)).flex().flex_col().gap(px(4.)).overflow_y_scroll().track_scroll(&self.track_scroll).children(rows),
                );
                if o.mode == Mode::Convert && job.media.duration > 0. {
                    panel = self.trim_rows(panel, job, id, locked, c, this);
                }
            }
            Some(Picked { error: Some(e), .. }) => {
                panel = panel.child(div().text_color(c.warn).child(e.lines().next().unwrap_or("").to_string()));
            }
            Some(_) => panel = panel.child(div().text_color(c.dim).child("Reading...")),
            None => {}
        }
        panel
    }

    /// One track of the list: its row, which is dragged or moved with alt-up and alt-down, and the line with
    /// its name and flags when that is open. Extract has neither.
    #[allow(clippy::too_many_arguments)]
    fn track_item(&self, pos: usize, i: usize, job: &Job, id: u64, locked: bool, c: Colors, this: &Me) -> AnyElement {
        let o = &self.shown;
        let t = &job.media.tracks[i];
        let edits = o.mode == Mode::Convert;
        let movable = edits && !locked;
        let open = edits && self.track_open.as_ref().is_some_and(|o| o.id == id && o.at == i && o.holds(job));
        let row = track_row(pos, i, t, text::default_mark(job, i), edits.then_some(open), id, locked, o, &self.audio_formats, c, this);
        let name = text::track_label(t).into_iter().filter(|p| !p.is_empty()).collect::<Vec<_>>().join(", ");
        let drag = TrackDrag { id, pos, track: i, name: name.into() };
        let accent = c.accent;
        let keys = this.downgrade();
        div()
            .id(ElementId::from(SharedString::from(format!("track-item-{id}-{i}"))))
            .flex_none()
            .flex()
            .flex_col()
            .gap(px(4.))
            // before the controls of the row, which have their own use for up and down
            .when(movable, |d| {
                d.capture_key_down(move |e: &KeyDownEvent, _, cx| {
                    let up = match e.keystroke.key.as_str() {
                        "up" if e.keystroke.modifiers.alt => true,
                        "down" if e.keystroke.modifiers.alt => false,
                        _ => return,
                    };
                    widgets::set_keyboard(true, cx);
                    cx.stop_propagation();
                    keys.update(cx, |t, cx| {
                        t.step_track(id, i, up);
                        cx.notify();
                    })
                    .ok();
                })
            })
            .when(open, |d| {
                let close = this.downgrade();
                d.on_key_down(move |e: &KeyDownEvent, window, cx| {
                    if e.keystroke.key != "escape" {
                        return;
                    }
                    widgets::set_keyboard(true, cx);
                    let closed = close.update(cx, |t, cx| {
                        // a countdown to shut down is cancelled first, further up
                        if t.counting() {
                            return false;
                        }
                        t.close_track(window, cx);
                        cx.notify();
                        true
                    });
                    if closed.unwrap_or(false) {
                        cx.stop_propagation();
                    }
                })
            })
            .child(
                div()
                    .id(ElementId::from(SharedString::from(format!("track-drag-{id}-{i}"))))
                    .flex_none()
                    .when(movable, |d| d.on_drag(drag, |drag, _, _, cx| cx.new(|_| drag.clone())))
                    // the line is on the side the dragged row will land
                    .drag_over::<TrackDrag>(move |s, from, _, _| match from.pos.cmp(&pos) {
                        std::cmp::Ordering::Greater => s.border_t_2().border_color(accent),
                        std::cmp::Ordering::Less => s.border_b_2().border_color(accent),
                        std::cmp::Ordering::Equal => s,
                    })
                    .on_drop(act_on(this, move |t, from: &TrackDrag| {
                        if from.id == id {
                            t.move_track(id, from.track, pos);
                        }
                    }))
                    .child(row),
            )
            .when(open, |d| {
                let flag = |key: &str, label: &'static str, on: bool| CheckBox::new(format!("{key}-{id}-{i}"), label, on).enabled(!locked);
                d.child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(8.))
                        .pl(px(24.))
                        .child(div().flex_none().text_color(c.dim).child("Name"))
                        .child(div().flex_1().min_w(px(120.)).flex().child(self.title_box.clone()))
                        .child(div().flex_none().child(flag("default", "Default", t.default).on_change(act1(this, move |t, on: bool, _, _| t.set_default(id, i, on)))))
                        .when(t.kind != Kind::Video, |d| {
                            d.child(div().flex_none().child(flag("forced", "Forced", t.forced).on_change(act1(this, move |t, on: bool, _, _| t.set_forced(id, i, on)))))
                        }),
                )
            })
            .into_any_element()
    }

    /// The kept part of the selected source: its start and end, and what is wrong or where a copied video is
    /// really cut.
    fn trim_rows(&self, panel: Section, job: &Job, id: u64, locked: bool, c: Colors, this: &Me) -> Section {
        let cap = |t: &'static str| div().flex_none().text_color(c.dim).child(t);
        let field = |b: &Entity<TextBox>| div().flex_none().flex().w(px(120.)).child(b.clone());
        let bad = text::bad_trim(job, self.shown.mode);
        let length = text::trimmed(job, self.shown.mode).unwrap_or(job.media.duration);
        // a trim that cannot run is never hidden
        let open = self.trim_open || bad.is_some();
        let panel = panel.child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(8.))
                .child(Btn::new("trim", "Trim").disclosure(open, chevron(!open, c.dim)).on_click(act(this, |t, _, _| t.trim_open = !t.trim_open)))
                .when(!open, |d| d.child(div().min_w(px(0.)).text_color(c.dim).child(text::trim_note(job)))),
        );
        if !open {
            return panel;
        }
        let panel = panel.child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(8.))
                .child(cap("Start"))
                .child(field(&self.trim_boxes[0]))
                .child(cap("End"))
                .child(field(&self.trim_boxes[1]))
                .child(Btn::new("trim-clear", "Whole file").enabled(!locked && job.trim.is_some()).on_click(act(this, move |t, _, cx| {
                    t.set_trim(id, 0, String::new());
                    t.set_trim(id, 1, String::new());
                    cx.notify();
                })))
                .when(bad.is_none(), |d| d.child(div().min_w(px(0.)).text_color(c.dim).child(format!("Length {}", text::time(length))))),
        );
        let line = |said: String, warn: bool| div().text_color(if warn { c.warn } else { c.dim }).child(said);
        match (bad, &self.real) {
            (Some(why), _) => panel.child(line(why.into(), true)),
            (None, Some(real)) => panel.child(match &real.found {
                None => line("Finding the key pictures...".into(), false),
                Some(Err(e)) => line(e.lines().next().unwrap_or("").to_string(), true),
                Some(Ok((start, end))) => line(text::cut_at(*start, *end, job.media.duration), false),
            }),
            (None, None) => panel,
        }
    }

    /// The menu of the named profiles, in the top row.
    fn profile_menu(&self, window: &Window, this: &Me) -> Dropdown {
        // the chosen one and whether the options no longer match it
        let chosen = self.profile.as_deref().map(|name| {
            let listed = self.profiles.get(name);
            let changed = !listed.is_some_and(|(_, text)| settings::matches_profile(text, &self.shown));
            (listed.map_or(name, |(n, _)| n), changed)
        });
        let mut acts: Vec<(ProfileAct, String)> = self.profiles.names().into_iter().map(|n| (ProfileAct::Choose, n.to_string())).collect();
        let mut items: Vec<SharedString> = acts.iter().map(|(_, n)| n.clone().into()).collect();
        let mut add = |act: ProfileAct, name: &str, text: &'static str| {
            acts.push((act, name.to_string()));
            items.push(text.into());
        };
        add(ProfileAct::SaveAs, "", "Save as new...");
        if let Some((name, changed)) = chosen {
            if changed {
                add(ProfileAct::Update, name, "Update");
            }
            add(ProfileAct::Delete, name, "Delete...");
        }
        let caption = chosen.map_or_else(|| "Profiles".into(), |(name, changed)| profile_caption(name, changed, window));
        let on = !self.locked() && !self.filters.script_saving && !self.browsing && self.profiles_path.is_some();
        Dropdown::menu("profile", caption, items).width(160.).enabled(on).on_select(act1(this, move |t, i: usize, w, cx| {
            let (act, name) = &acts[i];
            match act {
                ProfileAct::Choose => t.choose_profile(name, w, cx),
                ProfileAct::SaveAs => t.ask_profile_name(w, cx),
                ProfileAct::Update => t.update_profile(name),
                ProfileAct::Delete => t.ask_delete_profile(name.clone(), w, cx),
            }
        }))
    }

    /// The row under the top row that names a profile to save, or asks before one is deleted.
    fn profile_ask(&self, c: Colors, this: &Me, cx: &mut Context<Self>) -> Option<Div> {
        let row = div().flex().flex_row().items_center().gap(px(8.));
        let cancel = Btn::new("profile-cancel", "Cancel").on_click(act(this, |t, w, cx| t.close_profile_row(w, cx)));
        let error = self.profile_error.clone().map(|e| div().min_w(px(0.)).overflow_hidden().whitespace_nowrap().text_ellipsis().text_color(c.warn).child(e));
        Some(match self.profile_row.as_ref()? {
            ProfileRow::Save => {
                self.name_box.update(cx, |t, _| t.configure("Profile name".into(), "Profile name".into(), true));
                let typed = self.name_box.read(cx).text().to_string();
                let name = profiles::valid_name(&typed);
                let known = name.is_some_and(|n| self.profiles.get(n).is_some());
                row.child(self.name_box.clone())
                    .children(error)
                    .child(
                        Btn::new("profile-save", if known { "Replace" } else { "Save" })
                            .enabled(name.is_some())
                            .on_click(act(this, |t, w, cx| t.save_profile(w, cx))),
                    )
                    .child(cancel)
                    // only the box lets Enter through: the buttons keep theirs
                    .on_key_down(cx.listener(|t, e: &KeyDownEvent, window, cx| {
                        if e.keystroke.key == "enter" && !e.is_held {
                            t.save_profile(window, cx);
                        }
                    }))
            }
            ProfileRow::Delete(name) => row
                .child(div().min_w(px(0.)).overflow_hidden().whitespace_nowrap().text_ellipsis().child(format!("Delete {name}?")))
                .children(error)
                .child(Btn::new("profile-delete", "Delete").on_click(act(this, |t, w, cx| t.delete_profile(w, cx))))
                .child(cancel.focus(&self.delete_cancel)),
        })
    }

    /// The row under the top row while a folder is watched.
    fn watch_row(&self, converting: bool, c: Colors) -> Option<Div> {
        let w = self.watching.as_ref()?;
        let (state, note) = text::watching(converting, w.unreadable, w.copying, w.done, w.note.as_deref(), w.notes);
        let part = || div().min_w(px(0.)).overflow_hidden().whitespace_nowrap();
        let row = div()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(8.))
            .child(div().flex_none().child("Watching"))
            // a long folder gives way first
            .child(part().min_w(px(120.)).text_ellipsis_middle().child(w.dir.display().to_string()))
            .when(!state.is_empty(), |d| d.child(div().flex_none().text_color(c.dim).child(state)));
        Some(
            div()
                .flex()
                .flex_col()
                .gap(px(4.))
                .child(row)
                .when(!note.is_empty(), |d| d.child(part().text_ellipsis().text_color(c.warn).child(note))),
        )
    }

    /// The row that shows the choice for after the queue, and its countdown.
    fn ending_row(&self, c: Colors, this: &Me) -> Option<Div> {
        // a watch and a join never lead to it; a countdown stays in sight
        if !self.counting() && (self.watching.is_some() || self.joining.is_some()) {
            return None;
        }
        let does = match self.ending.then {
            Then::Nothing => return None,
            Then::Sleep => "goes to sleep",
            Then::ShutDown => "shuts down",
        };
        let cancel = || Btn::new("ending-cancel", "Cancel").label(if self.ending.then == Then::Sleep { "Cancel sleep" } else { "Cancel shutdown" });
        let (said, button) = match (self.ending.left, self.ending.held) {
            (Some(left), _) => (format!("The PC {does} in {left} s"), cancel()),
            (None, Some(until)) => (format!("The PC {does} once {until}"), cancel()),
            _ => (format!("When the queue is done, the PC {does}"), Btn::new("ending-off", "Do nothing")),
        };
        Some(
            div()
                .flex_none()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(8.))
                .child(
                    div()
                        .id("ending-said")
                        .flex_1()
                        .min_w(px(0.))
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .text_ellipsis()
                        .text_color(c.warn)
                        .aria_label(SharedString::from(said.clone()))
                        .child(said),
                )
                .child(button.on_click(act(this, |t, w, cx| {
                    t.choose_then(Then::Nothing, cx);
                    w.focus(&t.focus, cx);
                }))),
        )
    }

    /// What is written and where.
    fn output_tab(&self, mut panel: Section, own_codecs: &[AudioCodec], c: Colors, this: &Me, cx: &mut Context<Self>) -> Section {
        let o = &self.shown;
        let locked = self.locked();
        let row = || div().flex().flex_row().items_center().gap(px(8.));
        let lead = |t: &'static str| div().flex_none().w(px(LEAD)).text_color(c.dim).child(t);
        let cap = |t: &'static str| div().flex_none().text_color(c.dim).child(t);
        let convert = o.mode == Mode::Convert;
        let encoding = convert && o.video != VideoCodec::Copy;
        if convert {
            let vo = o.vo();
            let (lo, hi) = o.video.quality_range();
            let found = [&self.hardware[..], &self.software[..]].concat();
            let offered = VideoCodec::offered(&found, o.video);
            let codecs: Vec<SharedString> = offered
                .iter()
                // the hardware is still being looked for at the start
                .map(|v| marked(v.label(), *v == VideoCodec::Copy || found.contains(v) || v.hardware() && !self.hardware_found))
                .collect();
            let at = offered.iter().position(|v| *v == o.video).unwrap_or(0);
            panel = panel.child(
                row()
                    .child(lead("Video"))
                    .child(Dropdown::new("video-codec", "Video codec", codecs, at).width(160.).enabled(!locked).on_select(act1(
                        this,
                        move |t, i: usize, w, cx| {
                            t.edit_options(|o| o.video = offered[i]);
                            t.sync_extra(w, cx);
                        },
                    )))
                    .when(encoding, |d| {
                        d.when(!o.auto_quality, |d| {
                            d.child(cap("Quality")).child(
                                Stepper::new("quality", "Quality", vo.quality, lo, hi)
                                    .enabled(!locked)
                                    .on_change(act1(this, |t, v: i32, _, _| t.edit_options(|o| o.vo_mut().quality = v))),
                            )
                        })
                        .child(
                            CheckBox::new("auto-quality", "Auto", o.auto_quality)
                                .said("Auto quality")
                                .enabled(!locked)
                                .on_change(act1(this, |t, on: bool, _, _| t.edit_options(|o| o.auto_quality = on))),
                        )
                    }),
            );
            if o.video == VideoCodec::SvtAv1 && cpu() != Cpu::Avx2 {
                panel = panel.child(div().text_color(c.warn).child(NO_SVT));
            }
            let formats = AudioCodec::offered(&self.audio_formats, o.audio);
            let audios: Vec<SharedString> = formats.iter().map(|a| audio_label(*a, &self.audio_formats)).collect();
            let (codec, rate) = (o.audio, o.rate(o.audio));
            let choices = codec.choices(rate);
            let numbers: Vec<SharedString> = choices.iter().map(|n| SharedString::from(codec.choice_label(rate, *n))).collect();
            panel = panel.child(
                row()
                    .child(lead("Audio"))
                    .child(
                        Dropdown::new("audio-codec", "Audio codec", audios, formats.iter().position(|a| *a == o.audio).unwrap_or(0))
                            .width(160.)
                            .enabled(!locked)
                            .on_select(act1(this, move |t, i: usize, _, _| t.edit_options(|o| o.audio = formats[i]))),
                    )
                    .when(!choices.is_empty(), |d| {
                        d.child(rate_pick(codec, rate, o.flac_bits, !locked, this)).child(
                            Dropdown::new("bitrate", number_name(codec), numbers, choices.iter().position(|b| *b == o.number(codec, rate)).unwrap_or(0))
                                .width(160.)
                                .enabled(!locked)
                                .on_select(act1(this, move |t, i: usize, _, _| {
                                    t.edit_options(|o| {
                                        if codec == AudioCodec::Flac {
                                            o.flac_level = choices[i];
                                        } else if codec == AudioCodec::Aac && o.aac_rate == RateMode::Vbr {
                                            o.aac_level = choices[i];
                                        } else {
                                            o.bitrate = choices[i];
                                        }
                                    });
                                })),
                        )
                    }),
            );
        }
        if convert {
            let at = match o.rate {
                Rate::Keep => 0,
                Rate::Convert => 1,
                Rate::Speed => 2,
            };
            let rates: Vec<SharedString> = FRAME_RATES.iter().map(|&r| SharedString::from(text::rate(r))).collect();
            panel = panel.child(
                row()
                    .child(lead("Frame rate"))
                    .child(
                        Dropdown::new("frame-rate", "Frame rate", vec!["Keep".into(), "Convert".into(), "Change speed".into()], at)
                            .width(160.)
                            .enabled(!locked)
                            .on_select(act1(this, |t, i: usize, _, _| t.edit_options(|o| o.rate = [Rate::Keep, Rate::Convert, Rate::Speed][i]))),
                    )
                    .when(o.rate != Rate::Keep, |d| {
                        d.child(cap("New rate")).child(
                            Dropdown::new("new-rate", "New rate", rates, FRAME_RATES.iter().position(|r| *r == o.rate_to).unwrap_or(0))
                                .width(100.)
                                .enabled(!locked)
                                .on_select(act1(this, |t, i: usize, _, _| t.edit_options(|o| o.rate_to = FRAME_RATES[i]))),
                        )
                    })
                    .when(o.rate == Rate::Speed, |d| {
                        d.child(cap("Sound")).child(
                            Dropdown::new("rate-sound", "Sound", vec!["Follows the speed".into(), "Keeps its pitch".into()], usize::from(o.rate_pitch))
                                .width(170.)
                                .enabled(!locked)
                                .on_select(act1(this, |t, i: usize, _, _| t.edit_options(|o| o.rate_pitch = i == 1))),
                        )
                    }),
            );
            let hint = match o.rate {
                Rate::Convert if !encoding => Some("Convert needs an encoder"),
                Rate::Speed if o.audio == AudioCodec::Copy => Some("Copied sound is not resampled: it may click or drift at the new speed"),
                _ => None,
            };
            if let Some(hint) = hint {
                panel = panel.child(div().text_color(c.warn).child(hint));
            }
        }
        self.out_box.update(cx, |t, _| t.configure("Output folder".into(), "Next to each source".into(), !locked));
        panel = panel.child(
            row()
                .child(lead(if convert { "Save as" } else { "Save to" }))
                .when(convert, |d| {
                    d.child(
                        Dropdown::new("container", "Container", vec!["MKV".into(), "MP4".into()], usize::from(o.container == Container::Mp4))
                            .width(160.)
                            .enabled(!locked)
                            .on_select(act1(this, |t, i: usize, _, _| t.edit_options(|o| o.container = if i == 0 { Container::Mkv } else { Container::Mp4 }))),
                    )
                })
                .child(self.out_box.clone())
                .child(Btn::new("browse", "Change...").enabled(!locked).on_click(act(this, |t, w, cx| t.browse(Dialog::Output, w, cx)))),
        );
        // the formats some audio is re-encoded to
        let used: Vec<AudioCodec> = AudioCodec::ALL
            .into_iter()
            .filter(|a| convert && *a != AudioCodec::Copy && (*a == o.audio || own_codecs.contains(a)))
            .collect();
        if !encoding && used.is_empty() {
            return panel;
        }

        let more = self.more;
        // what is set behind the closed button
        let set = text::more_set(o, &used);
        let spacer = || div().flex_none().w(px(LEAD));
        panel = panel.child(
            row()
                .child(spacer())
                .child(
                    Btn::new("more-options", "Advanced")
                        .disclosure(more, chevron(!more, c.dim))
                        .on_click(act(this, |t, _, _| t.more = !t.more)),
                )
                .when(!more && !set.is_empty(), |d| {
                    d.child(
                        div()
                            .flex_1()
                            .min_w(px(0.))
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_ellipsis()
                            .text_color(c.dim)
                            .child(set.join(text::GAP)),
                    )
                }),
        );
        if more && encoding {
            let vo = o.vo();
            let presets: Vec<SharedString> = o.video.preset_labels().into_iter().map(SharedString::from).collect();
            let preset = vo.preset.min(presets.len().saturating_sub(1));
            self.extra_box.update(cx, |t, _| t.configure("Extra encoder arguments".into(), "Extra encoder arguments".into(), !locked));
            let contents: Vec<SharedString> = Content::ALL.iter().map(|k| SharedString::from(k.label())).collect();
            panel = panel
                .child(
                    row()
                        .child(lead("Content"))
                        .child(
                            Dropdown::new("content", "Content", contents, Content::ALL.iter().position(|k| *k == o.content).unwrap_or(0))
                                .width(160.)
                                .enabled(!locked)
                                .on_select(act1(this, |t, i: usize, _, _| t.edit_options(|o| o.content = Content::ALL[i]))),
                        )
                        .child(cap("Preset").w(px(56.)))
                        .child(
                            Dropdown::new("preset", "Preset", presets, preset)
                                .width(150.)
                                .enabled(!locked)
                                .on_select(act1(this, |t, i: usize, _, _| t.edit_options(|o| o.vo_mut().preset = i))),
                        )
                        .child(
                            CheckBox::new("ten-bit", "10-bit", vo.ten_bit)
                                .enabled(!locked && o.video.ten_bit_ok())
                                .on_change(act1(this, |t, on: bool, _, _| t.edit_options(|o| o.vo_mut().ten_bit = on))),
                        ),
                )
                .child(row().child(spacer()).child(self.extra_box.clone()));
        }
        if more && !used.is_empty() {
            let volumes: Vec<SharedString> = Volume::ALL.iter().map(|v| SharedString::from(v.label())).collect();
            panel = panel.child(
                row()
                    .child(lead("Channels"))
                    .child(
                        Dropdown::new("channels", "Channels", vec!["Original".into(), "Stereo".into()], usize::from(o.stereo))
                            .width(160.)
                            .enabled(!locked)
                            .on_select(act1(this, |t, i: usize, _, _| t.edit_options(|o| o.stereo = i == 1))),
                    )
                    .child(cap("Volume").w(px(56.)))
                    .child(
                        Dropdown::new("volume", "Volume", volumes, Volume::ALL.iter().position(|v| *v == o.volume).unwrap_or(0))
                            .width(150.)
                            .enabled(!locked)
                            .on_select(act1(this, |t, i: usize, _, _| t.edit_options(|o| o.volume = Volume::ALL[i]))),
                    ),
            );
            for (a, input, name) in
                [(AudioCodec::Opus, &self.opus_box, "Extra opusenc arguments"), (AudioCodec::Aac, &self.qaac_box, "Extra qaac arguments")]
            {
                if used.contains(&a) {
                    input.update(cx, |t, _| t.configure(name.into(), name.into(), !locked));
                    panel = panel.child(row().child(spacer()).child(input.clone()));
                }
            }
        }
        panel
    }

    /// The video filters: a menu to add one, and a row for each in use.
    fn filters_tab(&self, mut panel: Section, c: Colors, this: &Me) -> Section {
        let f = &self.shown.filters;
        let dim = |t: &'static str| div().min_w(px(0.)).text_color(c.dim).child(t);
        if self.shown.video == VideoCodec::Copy {
            let preview = Btn::new("preview", "Preview...").enabled((!self.running || self.holding()) && self.has_preview_source()).on_click(act(this, |t, _, cx| t.open_preview(cx)));
            return panel.child(dim("Filters need a video encoder. With Copy the video stays as it is.")).child(div().flex().child(preview));
        }
        let engine = self.filters.installed.is_some();
        let engine_busy = self.filters.op().is_some_and(|op| !op.tools() && !op.tensorrt() && !op.pytorch());
        let free = !self.locked();
        let line = || div().flex().flex_row().items_center().gap(px(8.));
        let row = |t: &'static str| line().child(div().flex_none().w(px(FILTER_LEAD)).text_color(c.dim).child(t));
        let cap = |t: &'static str| div().flex_none().text_color(c.dim).child(t);
        // a list of one choice has nothing to pick
        let pick = |d: Dropdown, n: usize| d.width(160.).enabled(free && n > 1);
        // the name of the only method, where the others have their list
        let method = |t: &'static str, name: &'static str| row(t).child(div().flex_none().w(px(160.)).pl(px(8.)).child(name));
        // the button that ends a row
        let remove = |row: Div, id: &'static str, label: &'static str, off: fn(&mut MainWindow)| {
            row.when(free, |d| {
                d.child(IconButton::new(id, label).glyph(cross(c.dim)).on_click(act(this, move |t, w, cx| {
                    off(t);
                    w.focus(&t.focus, cx);
                })))
            })
        };
        // a file's name or what is wrong with it, cut short when the row has no room
        let named = |id: &'static str, said: String, warn: bool| {
            div()
                .id(id)
                .flex_1()
                .min_w(px(0.))
                .overflow_hidden()
                .whitespace_nowrap()
                .text_ellipsis()
                .when(warn, |d| d.text_color(c.warn))
                .aria_label(SharedString::from(said.clone()))
                .child(said)
        };

        if !engine || engine_busy {
            panel = panel.child(self.filters_row(line(), c, this));
        }

        let used = text::in_use(f);
        let script = f.script.clone();
        let saving = self.filters.script_saving;

        // what is not in use and can be taken; a script leaves only the first four and the last
        let rows_free = script.is_none();
        let ort = self.filters.installed.as_ref().is_some_and(|e| e.ort);
        let (add, groups) = filter_menu(|name| {
            !used.contains(&name)
                && match name {
                    "Rotate" | "Deinterlace" | "HDR to SDR" => true,
                    "Crop" | "Deblock" => engine,
                    "AI model" => ort && rows_free,
                    "AI model 2" => ort && rows_free && f.model.is_some(),
                    _ => engine && rows_free,
                }
        });
        let items: Vec<SharedString> = add.iter().map(|name| (*name).into()).collect();
        let any = !add.is_empty();
        panel = panel.child(
            line()
                .child(Dropdown::menu("filter-add", "Add filter", items).headings(groups).width(130.).enabled(free && any).on_select(act1(
                    this,
                    move |t, i: usize, w, cx| {
                        // added once a file is picked
                        if let Some(of) = [FilterRow::Model, FilterRow::Model2].into_iter().find(|r| r.label() == add[i]) {
                            return t.browse(Dialog::Model(of), w, cx);
                        }
                        t.edit_options(|o| {
                            let f = &mut o.filters;
                            match add[i] {
                                "Crop" => f.crop = Crop::Auto,
                                "Rotate" => f.rotate = Rotate::Right,
                                "Deinterlace" => f.deint = if engine { Deint::Qtgmc } else { Deint::Bwdif },
                                "Deblock" => {
                                    f.deblock = true;
                                    f.deblock_strength = Strength::DEBLOCK.profiles[1];
                                }
                                "Denoise" => {
                                    f.denoise = Denoise::Dfttest;
                                    f.denoise_strength = Denoise::Dfttest.strength().profiles[1];
                                }
                                "Dehalo" => {
                                    f.dehalo = true;
                                    f.dehalo_strength = Strength::DEHALO.profiles[1];
                                }
                                "Anti-aliasing" => {
                                    f.aa = Aa::Nnedi3;
                                    f.aa_strength = Strength::AA.profiles[1];
                                }
                                "Resize" => f.height = 1080,
                                "Sharpen" => {
                                    f.sharpen = true;
                                    f.sharpen_strength = Strength::SHARPEN.profiles[1];
                                }
                                "Deband" => {
                                    f.deband = Deband::F3k;
                                    f.deband_strength = Deband::F3k.strength().profiles[1];
                                }
                                "Color" => f.grade = Grade { on: true, ..Grade::default() },
                                "HDR to SDR" => f.sdr = true,
                                _ => {
                                    f.grain = true;
                                    f.grain_strength = Strength::GRAIN.profiles[1];
                                }
                            }
                        });
                    },
                )))
                .child(Btn::new("preview", "Preview...").enabled((!self.running || self.holding()) && self.has_preview_source()).on_click(act(this, |t, _, cx| t.open_preview(cx))))
                // the dialog takes a .vpy, which the engine reads
                .when(rows_free && engine, |d| {
                    d.child(
                        Btn::new("script-load", "Load script...")
                            .enabled(free && !saving)
                            .on_click(act(this, |t, w, cx| t.browse(Dialog::Script, w, cx))),
                    )
                })
                .when(rows_free && engine, |d| {
                    d.child(
                        Btn::new("script-save", "Save as script...")
                            .enabled(free && !engine_busy && !saving)
                            .on_click(act(this, |t, w, cx| t.browse(Dialog::SaveScript, w, cx))),
                    )
                })
                .when(f.reordered(), |d| {
                    d.child(Btn::new("order-reset", "Reset order").enabled(free).on_click(act(this, |t, w, cx| {
                        t.edit_options(|o| o.filters.order = FilterRow::ALL);
                        w.focus(&t.focus, cx);
                    })))
                }),
        );

        // rows that can change places start with a grip, and the others leave its room free
        let grips = free && f.rows().len() >= 2;
        let led = |lead: Div, built: Div| line().child(lead.flex_none().w(px(GRIP))).child(built.flex_1().min_w(px(0.)));
        let aligned = |built: Div| if grips { led(div(), built) } else { built };
        let mut movable: Vec<(FilterRow, Div)> = Vec::new();

        if used.contains(&"Crop") {
            let items = allowed(&Crop::ALL[1..], f.crop, engine, |_| true, |v| v.label().into());
            let n = items.len();
            let mut crop = row("Crop").child(pick(choice("crop", "Crop", items, f.crop, this, |f, v| f.crop = v), n));
            if f.crop == Crop::Custom {
                for (i, (id, name)) in [("crop-left", "Left"), ("crop-top", "Top"), ("crop-right", "Right"), ("crop-bottom", "Bottom")].into_iter().enumerate() {
                    let now = f.crop_px[i] as i32;
                    crop = crop.child(cap(name)).child(
                        Stepper::new(id, name, now, 0, CROP_MAX as i32)
                            .enabled(free && engine)
                            // to the next even number in the direction of the step
                            .on_change(act1(this, move |t, v: i32, _, _| {
                                t.edit_options(|o| o.filters.crop_px[i] = (if v > now { v + 1 } else { v } & !1) as u32);
                            })),
                    );
                }
            }
            panel = panel.child(aligned(remove(crop, "filter-remove-crop", "Remove Crop", |t: &mut MainWindow| t.edit_options(|o| o.filters.crop = Crop::Off))));
        }

        if used.contains(&"Rotate") {
            let items: Vec<(Rotate, SharedString)> = Rotate::ALL[1..].iter().map(|v| (*v, v.label().into())).collect();
            let n = items.len();
            let rotate = row("Rotate").child(pick(choice("rotate", "Rotate", items, f.rotate, this, |f, v| f.rotate = v), n));
            panel = panel.child(aligned(remove(rotate, "filter-remove-rotate", "Remove Rotate", |t: &mut MainWindow| t.edit_options(|o| o.filters.rotate = Rotate::Off))));
        }

        if used.contains(&"Deinterlace") {
            let items = allowed(&Deint::ALL[1..], f.deint, engine, Deint::needs_engine, |v| v.label().into());
            let n = items.len();
            let mut deint = row("Deinterlace").child(pick(choice("deint", "Deinterlace", items, f.deint, this, |f, v| f.deint = v), n));
            if f.deint.needs_engine() {
                let items = Field::ALL.iter().map(|v| (*v, v.label().into())).collect();
                deint = deint.child(choice("field", "Field order", items, f.field, this, |f, v| f.field = v).width(150.).enabled(free && engine));
            }
            panel = panel.child(aligned(remove(deint, "filter-remove-deint", "Remove Deinterlace", |t: &mut MainWindow| t.edit_options(|o| o.filters.deint = Deint::Off))));
        }

        if used.contains(&"Deblock") {
            let ids = ("deblock-profile", "deblock-strength");
            let deblock = strength(method("Deblock", "Deblock QED"), ids, Strength::DEBLOCK, f.deblock_strength, free && engine, this, |f, v| f.deblock_strength = v);
            panel = panel.child(aligned(remove(deblock, "filter-remove-deblock", "Remove Deblock", |t: &mut MainWindow| t.edit_options(|o| o.filters.deblock = false))));
        }

        if used.contains(&"Denoise") {
            let items = allowed(&Denoise::ALL[1..], f.denoise, engine, |_| true, |v| v.label().into());
            let n = items.len();
            let denoise = row("Denoise").child(pick(
                choice("denoise", "Denoise", items, f.denoise, this, |f, v| {
                    f.denoise = v;
                    f.denoise_strength = v.strength().profiles[1];
                }),
                n,
            ));
            let ids = ("denoise-profile", "denoise-strength");
            let denoise = strength(denoise, ids, f.denoise.strength(), f.denoise_strength, free && engine, this, |f, v| f.denoise_strength = v);
            movable.push((FilterRow::Denoise, remove(denoise, "filter-remove-denoise", "Remove Denoise", |t: &mut MainWindow| t.edit_options(|o| o.filters.denoise = Denoise::Off))));
        }

        if used.contains(&"Dehalo") {
            let ids = ("dehalo-profile", "dehalo-strength");
            let dehalo = strength(method("Dehalo", "FineDehalo"), ids, Strength::DEHALO, f.dehalo_strength, free && engine, this, |f, v| f.dehalo_strength = v);
            movable.push((FilterRow::Dehalo, remove(dehalo, "filter-remove-dehalo", "Remove Dehalo", |t: &mut MainWindow| t.edit_options(|o| o.filters.dehalo = false))));
        }

        if used.contains(&"Anti-aliasing") {
            let items = allowed(&Aa::ALL[1..], f.aa, engine, |_| true, |v| v.label().into());
            let n = items.len();
            let aa = row("Anti-aliasing").child(pick(
                choice("aa", "Anti-aliasing", items, f.aa, this, |f, v| {
                    f.aa = v;
                    f.aa_strength = Strength::AA.profiles[1];
                }),
                n,
            ));
            let aa = strength(aa, ("aa-profile", "aa-strength"), Strength::AA, f.aa_strength, free && engine, this, |f, v| f.aa_strength = v);
            movable.push((FilterRow::Aa, remove(aa, "filter-remove-aa", "Remove Anti-aliasing", |t: &mut MainWindow| t.edit_options(|o| o.filters.aa = Aa::Off))));
        }

        for (of, path) in [(FilterRow::Model, &f.model), (FilterRow::Model2, &f.model2)] {
            if !used.contains(&of.label()) {
                continue;
            }
            let second = of == FilterRow::Model2;
            let name = path.as_ref().map(|p| p.file_name().unwrap_or_default().to_string_lossy().into_owned()).unwrap_or_default();
            let (said, warn) = if self.filters.installed.as_ref().is_some_and(|e| !e.ort) {
                (run::NO_ORT.to_string(), true)
            } else if path.as_ref().is_some_and(|p| self.filters.model_gone.contains(p)) {
                (format!("The model is gone: {name}"), true)
            } else if path.as_ref().is_some_and(|p| self.filters.model_no_pytorch.contains(p)) {
                if pytorch::AVAILABLE {
                    (format!("Install PyTorch models in Settings to use {name}"), true)
                } else {
                    ("PyTorch models can only be used on Windows and Linux for now".to_string(), true)
                }
            } else {
                (name, false)
            };
            let model = row(of.label()).child(named(if second { "model2-name" } else { "model-name" }, said, warn)).child(
                Btn::new(if second { "model2-choose" } else { "model-choose" }, "Choose...")
                    .enabled(free && engine)
                    .on_click(act(this, move |t, w, cx| t.browse(Dialog::Model(of), w, cx))),
            );
            let off: fn(&mut MainWindow) = if second {
                |t| {
                    t.edit_options(|o| o.filters.remove_model(FilterRow::Model2));
                    t.forget_model_gone();
                }
            } else {
                |t| {
                    t.edit_options(|o| o.filters.remove_model(FilterRow::Model));
                    t.forget_model_gone();
                }
            };
            let (id, label) = if second { ("filter-remove-model2", "Remove AI model 2") } else { ("filter-remove-model", "Remove AI model") };
            movable.push((of, remove(model, id, label, off)));
        }

        if used.contains(&"Resize") {
            let at = |row| f.order.iter().position(|r| *r == row);
            let said = match f.models().first() {
                None => "at most",
                Some(&(first, _)) if at(FilterRow::Resize) < at(first) => "into the model",
                Some(_) => "after the model",
            };
            let items = allowed(&HEIGHTS[1..], f.height, engine, |_| true, |v| format!("{v}p {said}").into());
            let n = items.len();
            let resize = row("Resize").child(pick(choice("height", "Resize", items, f.height, this, |f, v| f.height = v), n));
            let items = Kernel::ALL.iter().map(|v| (*v, v.label().into())).collect();
            let resize = resize.child(choice("kernel", "Kernel", items, f.kernel, this, |f, v| f.kernel = v).width(100.).enabled(free && engine));
            movable.push((FilterRow::Resize, remove(resize, "filter-remove-resize", "Remove Resize", |t: &mut MainWindow| t.edit_options(|o| o.filters.height = 0))));
        }

        if used.contains(&"Sharpen") {
            let ids = ("sharpen-profile", "sharpen-strength");
            let sharpen = strength(method("Sharpen", "FineSharp"), ids, Strength::SHARPEN, f.sharpen_strength, free && engine, this, |f, v| f.sharpen_strength = v);
            movable.push((FilterRow::Sharpen, remove(sharpen, "filter-remove-sharpen", "Remove Sharpen", |t: &mut MainWindow| t.edit_options(|o| o.filters.sharpen = false))));
        }

        movable.sort_by_key(|(row, _)| f.order.iter().position(|r| r == row));
        for (row, built) in movable {
            if !grips {
                panel = panel.child(built);
                continue;
            }
            let keys = this.downgrade();
            let grip = IconButton::new(("grip", row as usize), format!("Move {}", row.label())).width(GRIP).glyph(dots(c.dim)).with(move |d| {
                d.on_drag(row, |row, _, _, cx| cx.new(|_| DragLabel(*row))).on_key_down(move |e: &KeyDownEvent, _, cx| {
                    let up = match e.keystroke.key.as_str() {
                        "up" => true,
                        "down" => false,
                        _ => return,
                    };
                    cx.stop_propagation();
                    keys.update(cx, |t, cx| {
                        t.edit_options(|o| {
                            let f = &mut o.filters;
                            if let Some(to) = text::neighbour(&f.rows(), row, up) {
                                f.move_row(row, to);
                            }
                        });
                        cx.notify();
                    })
                    .ok();
                })
            });
            let order = f.order;
            let accent = c.accent;
            panel = panel.child(
                led(div().child(grip), built)
                    // the line is on the side the dragged row will land
                    .drag_over::<FilterRow>(move |s, from, _, _| {
                        let at = |r: FilterRow| order.iter().position(|x| *x == r);
                        match at(*from).cmp(&at(row)) {
                            std::cmp::Ordering::Greater => s.border_t_2().border_color(accent),
                            std::cmp::Ordering::Less => s.border_b_2().border_color(accent),
                            std::cmp::Ordering::Equal => s,
                        }
                    })
                    .on_drop(act_on(this, move |t, from: &FilterRow| t.edit_options(|o| o.filters.move_row(*from, row)))),
            );
        }

        if used.contains(&"Color") {
            let grade = f.grade;
            let reset = Btn::new("color-reset", "Reset").enabled(free && engine && grade.values != Grade::default().values).on_click(act(this, |t, w, cx| {
                t.edit_options(|o| o.filters.grade.values = Grade::default().values);
                w.focus(&t.focus, cx);
            }));
            let first = remove(row("Color").child(reset), "filter-remove-color", "Remove Color", |t: &mut MainWindow| t.edit_options(|o| o.filters.grade = Grade::default()));
            // two columns at most; one when the panel is narrow
            let controls = div().flex().flex_row().flex_wrap().max_w(px(620.)).gap_x(px(16.)).gap_y(px(8.)).children(Grade::NAMES.iter().enumerate().map(|(i, &(key, name))| {
                let value = grade.values[i];
                let slider = Slider::new(SharedString::from(format!("color-{key}")), name, value, -100, 100)
                    .enabled(free && engine)
                    .on_change(act1(this, move |t, v: i32, _, _| t.edit_options(|o| o.filters.grade.values[i] = v)));
                line().flex_none().w(px(302.)).child(cap(name).w(px(128.))).child(slider).child(div().flex_none().w(px(28.)).child(value.to_string()))
            }));
            panel = panel.child(aligned(div().flex().flex_col().gap(px(8.)).child(first).child(controls)));
        }

        if used.contains(&"Deband") {
            let ids = ("deband-profile", "deband-strength");
            let deband = strength(method("Deband", "f3kdb"), ids, f.deband.strength(), f.deband_strength, free && engine, this, |f, v| f.deband_strength = v);
            panel = panel.child(aligned(remove(deband, "filter-remove-deband", "Remove Deband", |t: &mut MainWindow| t.edit_options(|o| o.filters.deband = Deband::Off))));
        }

        if used.contains(&"Grain") {
            let ids = ("grain-profile", "grain-strength");
            let grain = strength(method("Grain", "Gaussian"), ids, Strength::GRAIN, f.grain_strength, free && engine, this, |f, v| f.grain_strength = v);
            panel = panel.child(aligned(remove(grain, "filter-remove-grain", "Remove Grain", |t: &mut MainWindow| t.edit_options(|o| o.filters.grain = false))));
        }

        if used.contains(&"HDR to SDR") {
            panel = panel.child(aligned(remove(row("HDR to SDR"), "filter-remove-sdr", "Remove HDR to SDR", |t: &mut MainWindow| t.edit_options(|o| o.filters.sdr = false))));
        }

        // the user's own script, in place of the rows from denoise on
        let name = script.as_ref().map(|p| p.file_name().unwrap_or_default().to_string_lossy().into_owned());
        let said = match (&self.filters.script_error, name) {
            _ if saving => Some(("Saving...".to_string(), false)),
            (Some(e), _) => Some((e.clone(), true)),
            (None, Some(name)) if self.filters.script_gone => Some((format!("The script is gone: {name}"), true)),
            (None, name) => name.map(|name| (name, false)),
        };
        let said = said.map(|(said, warn)| named("script-name", said, warn));
        if let Some(path) = script {
            let own = row("Script")
                .children(said)
                .child(
                    Btn::new("script-choose", "Choose...")
                        .enabled(free && !saving)
                        .on_click(act(this, |t, w, cx| t.browse(Dialog::Script, w, cx))),
                )
                .child(Btn::new("script-edit", "Edit").on_click(move |_, _| edit_script(&path)));
            panel = panel
                .child(remove(own, "script-remove", "Remove Script", |t: &mut MainWindow| {
                    t.edit_options(|o| o.filters.script = None);
                    t.filters.script_error = None;
                    t.forget_script_gone();
                }))
                .child(row("").child(dim("Replaces Denoise to Grain.")).child(dim("A script is a program: only use ones you trust.")));
        } else if let Some(said) = said {
            panel = panel.child(line().child(said));
        }

        if used.is_empty() {
            panel = panel.child(dim("No filters"));
        }
        panel
    }
}

/// What follows the pointer while a filter's row is dragged.
struct DragLabel(FilterRow);

impl Render for DragLabel {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let c = theme::colors(cx);
        div().px(px(8.)).py(px(4.)).rounded(px(theme::RADIUS)).border_1().border_color(c.accent).bg(c.ctl).text_color(c.text).text_size(px(13.)).child(self.0.label())
    }
}

/// A source's row under the pointer while it is dragged.
#[derive(Clone)]
struct SourceDrag {
    id: u64,
    pos: usize,
    name: SharedString,
}

impl Render for SourceDrag {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let c = theme::colors(cx);
        div().px(px(8.)).py(px(4.)).rounded(px(theme::RADIUS)).border_1().border_color(c.accent).bg(c.ctl).text_color(c.text).text_size(px(13.)).child(self.name.clone())
    }
}

/// A track's row under the pointer while it is dragged.
#[derive(Clone)]
struct TrackDrag {
    id: u64,
    pos: usize,
    track: usize,
    name: SharedString,
}

impl Render for TrackDrag {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let c = theme::colors(cx);
        div().px(px(8.)).py(px(4.)).rounded(px(theme::RADIUS)).border_1().border_color(c.accent).bg(c.ctl).text_color(c.text).text_size(px(13.)).child(self.name.clone())
    }
}

/// The mark of the button that edits a track.
fn pencil(color: Rgba) -> impl IntoElement {
    canvas(
        |_, _, _| (),
        move |b, _, window, _| {
            let at = |x: f32, y: f32| b.origin + point(px(x), px(y));
            let mut path = PathBuilder::stroke(px(1.3)).with_style(PathStyle::Stroke(StrokeOptions {
                line_width: 1.3,
                line_cap: LineCap::Round,
                line_join: LineJoin::Round,
                ..StrokeOptions::default()
            }));
            path.move_to(at(1., 11.));
            path.line_to(at(2., 8.));
            path.line_to(at(9., 1.));
            path.line_to(at(11., 3.));
            path.line_to(at(4., 10.));
            path.line_to(at(1., 11.));
            if let Ok(path) = path.build() {
                window.paint_path(path, color);
            }
        },
    )
    .w(px(12.))
    .h(px(12.))
}

/// The six dots of a grip.
fn dots(color: Rgba) -> impl IntoElement {
    canvas(
        |_, _, _| (),
        move |b, _, window, _| {
            for (x, y) in [(1., 1.), (5., 1.), (1., 5.), (5., 5.), (1., 9.), (5., 9.)] {
                window.paint_quad(fill(Bounds::new(b.origin + point(px(x), px(y)), size(px(2.), px(2.))), color).corner_radii(px(1.)));
            }
        },
    )
    .w(px(8.))
    .h(px(12.))
}

/// The mark of the buttons that remove a row.
pub(super) fn cross(color: Rgba) -> impl IntoElement {
    canvas(
        |_, _, _| (),
        move |b, _, window, _| {
            let at = |x: f32, y: f32| b.origin + point(px(x), px(y));
            let mut path = PathBuilder::stroke(px(1.5)).with_style(PathStyle::Stroke(StrokeOptions {
                line_width: 1.5,
                line_cap: LineCap::Round,
                line_join: LineJoin::Round,
                ..StrokeOptions::default()
            }));
            path.move_to(at(1.5, 1.5));
            path.line_to(at(8.5, 8.5));
            path.move_to(at(8.5, 1.5));
            path.line_to(at(1.5, 8.5));
            if let Ok(path) = path.build() {
                window.paint_path(path, color);
            }
        },
    )
    .w(px(10.))
    .h(px(10.))
}

/// The mark of the Duplicate button: a page over another.
fn two_pages(color: Rgba) -> impl IntoElement {
    canvas(
        |_, _, _| (),
        move |b, _, window, _| {
            let at = |x: f32, y: f32| b.origin + point(px(x), px(y));
            let mut path = PathBuilder::stroke(px(1.3)).with_style(PathStyle::Stroke(StrokeOptions {
                line_width: 1.3,
                line_cap: LineCap::Round,
                line_join: LineJoin::Round,
                ..StrokeOptions::default()
            }));
            path.move_to(at(4., 4.));
            for (x, y) in [(11., 4.), (11., 11.), (4., 11.), (4., 4.)] {
                path.line_to(at(x, y));
            }
            path.move_to(at(4., 8.));
            for (x, y) in [(1., 8.), (1., 1.), (8., 1.), (8., 4.)] {
                path.line_to(at(x, y));
            }
            if let Ok(path) = path.build() {
                window.paint_path(path, color);
            }
        },
    )
    .w(px(12.))
    .h(px(12.))
}

/// The gear of the Settings button: eight teeth around a hole.
fn gear(color: Rgba) -> impl IntoElement {
    canvas(
        |_, _, _| (),
        move |b, _, window, _| {
            let at = |r: f32, degrees: f32| {
                let a = degrees.to_radians();
                b.origin + point(px(8. + r * a.cos()), px(8. + r * a.sin()))
            };
            let mut path = PathBuilder::stroke(px(1.3)).with_style(PathStyle::Stroke(StrokeOptions {
                line_width: 1.3,
                line_cap: LineCap::Round,
                line_join: LineJoin::Round,
                ..StrokeOptions::default()
            }));
            path.move_to(at(5., -15.));
            for k in 0..8 {
                let a = k as f32 * 45.;
                for (r, d) in [(5., -15.), (7., -8.), (7., 8.), (5., 15.)] {
                    path.line_to(at(r, a + d));
                }
            }
            path.line_to(at(5., -15.));
            path.move_to(at(2.2, 0.));
            for k in 1..=12 {
                path.line_to(at(2.2, k as f32 * 30.));
            }
            if let Ok(path) = path.build() {
                window.paint_path(path, color);
            }
        },
    )
    .w(px(16.))
    .h(px(16.))
}

impl Render for MainWindow {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let c = theme::colors(cx);
        let this = cx.entity();
        let running = self.running;
        self.sync_options(window, cx);
        self.sync_trim(window, cx);
        self.sync_title(window, cx);
        self.sync_real(cx);
        let snap = self.snapshot();
        let to_check = snap.rows.iter().filter(|r| r.check).count();
        let unused = self.unused.len();
        let locked = self.locked();
        // above the panel of the options, when a change does not go only to what it shows
        let selected = self.sel.ids().len();
        let said = if self.watching.is_some() {
            Some("The watch keeps the options it started with".to_string())
        } else if selected > 1 && !locked {
            let l = self.list.lock().unwrap();
            let other = l.iter().filter(|e| self.sel.contains(e.id) && e.options.video != self.shown.video).count();
            Some(text::selected_note(selected, other))
        } else {
            None
        };
        let o = &self.shown;
        let row = || div().flex().flex_row().items_center().gap(px(8.));
        let sources = snap.rows.len();
        // every source but those that could not be read
        let good = self.list.lock().unwrap().iter().filter(|e| e.error.is_none()).count();

        let joining = self.joining.as_ref();
        let matching = self.matching.as_ref();
        let mut not_used = None; // under the match page's list
        let (top, middle) = if let Some(j) = joining {
            self.join_page(j, c, &this)
        } else if let Some(m) = matching {
            let (top, page, below) = self.matching_page(m, &snap.problems, c, &this, window, cx);
            not_used = Some(below);
            (top, page)
        } else if self.settings {
            let top = row()
                .child(Btn::new("settings-back", "Back").on_click(act(&this, |t, w, cx| t.show_settings(false, w, cx))))
                .child("Settings");
            let middle = ScrollView::new("settings-page")
                .fill(16., 12.)
                .child(Section::new("Tools").child(self.tools_row(row(), c, &this)).children(self.tool_rows(c, &this)))
                .child(Section::new("Filter engine").child(self.filters_row(row(), c, &this)).children(self.tensorrt_row(c, &this)).children(self.pytorch_row(c, &this)));
            (top, middle)
        } else {
            // ---- top row
            let top = row()
                .child(
                    Radios::new("mode", "Mode", "Convert", "Extract", i32::from(o.mode == Mode::Extract))
                        .enabled(!locked)
                        .on_change(act1(&this, |t, i: i32, _, _| {
                            t.edit_options(|o| o.mode = if i == 0 { Mode::Convert } else { Mode::Extract });
                            if i != 0 {
                                t.profile_row = None;
                            }
                        })),
                )
                .child(div().flex_1())
                .when(o.mode == Mode::Convert, |d| d.child(self.profile_menu(window, &this)))
                .child(
                    div()
                        .flex_none()
                        .flex()
                        .flex_row()
                        .gap(px(2.))
                        .child(Btn::new("add-files", "Add files").on_click(act(&this, |t, w, cx| t.browse(Dialog::Files, w, cx))))
                        .child(Dropdown::menu("add", "More ways to add", vec!["Folder...".into(), "Watch folder...".into(), "Join files...".into()]).bare().on_select(act1(
                            &this,
                            |t, i: usize, w, cx| match i {
                                0 => t.browse(Dialog::Folder, w, cx),
                                1 => t.ask_watch(w, cx),
                                _ => t.ask_join(w, cx),
                            },
                        ))),
                )
                .when(snap.retry, |d| d.child(Btn::new("retry", "Retry failed").enabled(self.can_retry()).on_click(act(&this, |t, _, cx| t.retry_failed(cx)))))
                .map(|d| {
                    let new = self.versions().is_some_and(|(_, new)| new);
                    d.child(
                        IconButton::new("open-settings", "Settings")
                            // a dot on it: an update is available
                            .glyph(div().relative().child(gear(if new { c.text } else { c.dim })).when(new, |d| {
                                d.child(div().absolute().top(px(-3.)).right(px(-3.)).size(px(7.)).rounded_full().bg(if self.misfit() { c.warn } else { c.accent }))
                            }))
                            .on_click(act(&this, |t, w, cx| t.show_settings(true, w, cx))),
                    )
                });

            // ---- the list
            let ring = self.list_focus.is_focused(window) && widgets::keyboard(cx);
            let body = if sources == 0 {
                div()
                    .id("empty-list")
                    .flex_1()
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded(px(theme::RADIUS))
                    .cursor_pointer()
                    .hover(|s| s.bg(c.ctl_hover))
                    .text_color(c.dim)
                    .child("Drop videos or folders here, or click to add files")
                    .on_click(cx.listener(|t, _, window, cx| t.browse(Dialog::Files, window, cx)))
                    .into_any_element()
            } else {
                let headed = snap.grouped;
                let mut rows: Vec<AnyElement> = vec![];
                let mut seen: Vec<Option<String>> = vec![];
                let mut left = snap.rows.into_iter().enumerate().peekable();
                let compact = sources > 4;
                while let Some(first) = left.next() {
                    let profile = first.1.profile.clone();
                    let mut run = vec![first];
                    while let Some(next) = left.next_if(|(_, r)| !headed || r.profile == profile) {
                        run.push(next);
                    }
                    let closed = headed && self.collapsed.contains(&profile);
                    let each = if compact {
                        let said: Vec<(bool, bool, &str)> = run.iter().map(|(_, r)| (r.unread, r.info_warn, r.info.as_str())).collect();
                        text::common_info(&said).map(String::from)
                    } else {
                        None
                    };
                    // a list without groups has a header only for what all its rows say
                    let flat = !headed && each.is_some();
                    if each.is_some() {
                        run.iter_mut().filter(|(_, r)| !r.info_warn).for_each(|(_, r)| r.info.clear());
                    }
                    if headed || flat {
                        // the running row, which stays put, can split a group in two
                        let nth = seen.iter().filter(|p| **p == profile).count();
                        seen.push(profile.clone());
                        let ids = run.iter().map(|(_, r)| r.id).collect();
                        let named = profile.filter(|_| headed);
                        rows.push(group_header(named, nth, ids, each, flat, closed, closed && run.iter().any(|(_, r)| r.selected), run[0].0 == 0, c, &this, window, cx));
                    }
                    if !closed {
                        rows.extend(run.into_iter().map(|(i, r)| file_row(r, i, sources, headed || flat, c, &this).into_any_element()));
                    }
                }
                ScrollView::new("sources").child(div().flex().flex_col().children(rows)).into_any_element()
            };
            let pick = c.pick;
            let list = div()
                .id("sources-list")
                .track_focus(&self.list_focus)
                .relative()
                .flex_1()
                .min_h(px(120.))
                .flex()
                .flex_col()
                .rounded(px(theme::RADIUS))
                .bg(c.edit)
                .role(Role::List)
                .aria_label("Sources")
                .drag_over::<ExternalPaths>(move |s, _, _, _| s.bg(pick))
                .on_key_down(cx.listener(|t, e: &KeyDownEvent, _, cx| {
                    widgets::set_keyboard(true, cx);
                    match e.keystroke.key.as_str() {
                        "up" if e.keystroke.modifiers.alt => t.move_selected(true, cx),
                        "down" if e.keystroke.modifiers.alt => t.move_selected(false, cx),
                        "up" => t.step(-1, e.keystroke.modifiers.shift, cx),
                        "down" => t.step(1, e.keystroke.modifiers.shift, cx),
                        "a" if e.keystroke.modifiers.secondary(cx) => t.select_all(cx),
                        "d" if e.keystroke.modifiers.secondary(cx) => {
                            // held down it would copy over and over
                            if !e.is_held {
                                let ids = t.sel.ids().to_vec();
                                t.duplicate(&ids, cx);
                            }
                        }
                        "delete" => t.remove_selected(cx),
                        // the Mac's Delete key
                        "backspace" if cfg!(target_os = "macos") => t.remove_selected(cx),
                        _ => return,
                    }
                    cx.stop_propagation();
                }))
                .child(div().absolute().inset_0().flex().flex_col().child(body))
                .child(
                    div()
                        .absolute()
                        .inset_0()
                        .rounded(px(theme::RADIUS))
                        .border(px(if ring { 2. } else { 1. }))
                        .border_color(if ring { c.accent } else { c.edit_line }),
                );

            // ---- the tabs and their panel
            let convert = o.mode == Mode::Convert;
            let tab = if !convert && self.tab == Pane::Filters { Pane::Output } else { self.tab };
            let mut names: Vec<SharedString> = vec!["Output".into(), "Tracks".into()];
            if convert {
                let k = if o.video == VideoCodec::Copy { 0 } else { text::in_use(&o.filters).len() };
                names.push(if k > 0 { format!("Filters ({k})").into() } else { "Filters".into() });
            }
            let tabs = Tabs::new("tabs", "Options", names, tab as usize)
                .on_change(act1(&this, |t, i: usize, _, _| t.tab = [Pane::Output, Pane::Tracks, Pane::Filters][i]));
            let panel = Section::panel().min_height(160.);
            let panel = match tab {
                Pane::Output => self.output_tab(panel, &snap.own_codecs, c, &this, cx),
                Pane::Tracks => self.tracks_tab(panel, &snap.picked, sources, c, &this),
                Pane::Filters => self.filters_tab(panel, c, &this),
            };
            // the Tracks tab has its own words for several selected
            let said = match tab {
                Pane::Tracks => (selected > 1 && !locked).then(|| text::selected_files_note(selected)),
                _ => said,
            };
            // fonts and chapters files dropped here are for the source shown
            let takes = snap.picked.as_ref().filter(|p| tab == Pane::Tracks && convert && p.job.is_some() && !p.running).map(|p| p.id);
            let panel = div().id("panel").flex().flex_col().child(panel).when_some(takes, |d, id| {
                d.on_drop(cx.listener(move |t, paths: &ExternalPaths, _, cx| {
                    t.drop_on_tracks(id, paths.paths(), cx);
                    cx.notify();
                }))
            });
            let middle = ScrollView::new("middle")
                .fill(16., 12.)
                .child(list)
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(6.))
                        .child(tabs)
                        .when_some(said, |d, said| d.child(div().text_color(c.dim).child(said)))
                        .child(panel),
                );
            (top, middle)
        };

        let profile_row = if self.settings || joining.is_some() { None } else { self.profile_ask(c, &this, cx) };
        // a watch with nothing to convert has no progress to show
        let idle = self.idle_watch();
        let progress = running && !idle;
        let watch_row = if self.settings || joining.is_some() { None } else { self.watch_row(!idle, c) };
        let note = self.join_note.clone().filter(|_| !self.settings && joining.is_none());
        let note_row = note.map(|n| div().flex_none().text_color(c.warn).child(n));

        // ---- the footer
        // a join has no jobs to pause or skip
        let jobs = running && joining.is_none();
        let paused = self.paused();
        let stops = jobs && self.run_control().is_some_and(|c| c.stop_after());
        // what "Queue" acts on: the source this frame shows as running
        let at = self.list.lock().unwrap().iter().find(|e| matches!(e.state, State::Running { .. })).map(|e| e.id);
        let last_output = self.last_output();
        let offer = joining.is_none() && self.watching.is_none() && !self.ending.choices.is_empty();
        // tools are missing and the footer offers to install them
        let lacking = !running && joining.is_none() && !self.settings && (self.blocked || (sources == 0 && !self.missing.is_empty()));
        let missing = || {
            let see = if lacking { "" } else { " (see Settings)" };
            let list = format!("Missing tools: {}{see}", self.missing.join(", "));
            match &self.filters.tools_note {
                // beside the button, also why a click brought nothing
                Some((note, warn)) if *warn || lacking && note != "Up to date" && !note.ends_with(" updated") && !note.starts_with("Installed ") => {
                    (format!("{list}{}{note}", text::GAP), true)
                }
                _ => (list, true),
            }
        };
        let two = {
            let l = self.list.lock().unwrap();
            l.iter().any(|e| e.path != l[0].path)
        };
        let openable = joining.is_none() && matching.is_none() && !self.settings;
        // with files to check it is the way to them, whatever there is to match
        let pairable = (two || unused > 0 || to_check > 0) && openable;
        // beside a run's controls it is in "Queue"
        let matchable = pairable && !jobs;
        let match_text: SharedString = if to_check > 0 { format!("Check {}", text::count_files(to_check)).into() } else { "Match files".into() };
        // a live join's stage is not covered by a message
        let (status, warn) = if let Some(j) = joining.filter(|j| j.live().is_some()) {
            j.status()
        } else if profiles::is_error(&self.message) {
            (self.message.clone(), true)
        } else if let Some(progress) = self.filters.progress().filter(|_| lacking || self.blocked && self.filters.clicked()) {
            (progress, false)
        } else if self.blocked {
            missing()
        } else if !self.message.is_empty() {
            (self.message.clone(), true)
        } else if self.start_when_read {
            ("Starts when the files are read".into(), false)
        } else if let Some(j) = joining {
            j.status()
        } else if let Some(progress) = self.filters.progress().filter(|_| self.filters.clicked()) {
            (progress, false)
        } else if snap.runs > 0 {
            let mut s = format!("{} of {}", snap.done, snap.runs);
            if snap.failed > 0 {
                s.push_str(&format!(", {} failed", snap.failed));
            }
            if unused > 0 && !jobs {
                s.push_str(&format!(", {unused} not used"));
            }
            if paused {
                s = format!("Paused{}{s}", text::GAP);
            }
            if stops {
                s.push_str(&format!("{}stops after this one", text::GAP));
            }
            if let Some(total) = snap.total.filter(|_| !idle) {
                s.push_str(&format!("{}about {} left for all", text::GAP, text::clock(total)));
            }
            (s, false)
        } else if paused {
            ("Paused".into(), false)
        } else if self.settings_off.is_some() || self.profiles_off.is_some() {
            let off: Vec<&str> = self.settings_off.iter().chain(&self.profiles_off).map(String::as_str).collect();
            (off.join("; "), true)
        } else if to_check > 0 || unused > 0 {
            (text::list_note(good, unused), false)
        } else if good > 0 {
            let l = self.list.lock().unwrap();
            let rows: Vec<&Options> = l.iter().filter(|e| e.error.is_none()).map(|e| &e.options).collect();
            (text::ready_all(&rows, !snap.own_codecs.is_empty(), snap.burned), false)
        } else if sources == 0 && !self.missing.is_empty() {
            missing() // only the encoders: a job that needs one says so
        } else {
            (String::new(), false)
        };
        let can_start = self.can_start();
        let overall = joining.and_then(|j| j.live()).map_or(snap.overall, |(_, done)| done).clamp(0., 1.);
        let said = div()
            .id("footer-status")
            .flex_1()
            .min_w(px(0.))
            .overflow_hidden()
            .whitespace_nowrap()
            .text_ellipsis()
            .text_color(if warn { c.warn } else { c.dim })
            .child(status);
        let footer = row()
            .child(said)
            .when(matchable, |d| {
                let button = Btn::new("match-files", match_text.clone()).warn(to_check > 0);
                d.child(button.on_click(act(&this, move |t, w, cx| t.open_matching(to_check > 0, w, cx))))
            })
            // the percentage and the rail only while a run is live; their room stays, so nothing moves,
            // unless "Match files" and the text need it
            .child(
                div().flex_none().w(px(if matchable { 0. } else { 36. })).flex().justify_end().text_size(px(12.)).text_color(c.dim).when(progress, |d| {
                    d.child(text::percent(overall))
                }),
            )
            .child(
                // shorter beside a run's controls, so that the text keeps its room in a narrow window
                div().relative().flex_none().w(px(if matchable { 0. } else if jobs { 80. } else { 200. })).h(px(4.)).rounded(px(2.)).when(progress, |d| {
                    d.bg(c.track).child(div().absolute().top_0().left_0().h_full().w(relative(overall)).rounded(px(2.)).bg(c.accent))
                }),
            )
            .when_some(last_output, |d, dir| {
                d.child(Btn::new("open-folder", "Open folder").on_click(move |_, _| open_dir(&dir)))
            })
            .when(jobs, |d| {
                d.child(
                    Btn::new("pause", if paused { "Resume" } else { "Pause" })
                        .min_width(80.)
                        .enabled(!self.resuming)
                        .on_click(act(&this, |t, _, cx| t.toggle_pause(cx))),
                )
            })
            // the run's own items first; the choice for after the queue is there before a run too
            .map(|d| {
                // on the settings page only while a run is live
                if self.settings && !running {
                    return d;
                }
                let mut menu: Vec<(QueueAct, SharedString)> = vec![];
                if jobs && !idle {
                    menu.push((QueueAct::Skip, "Skip this one".into()));
                    menu.push((QueueAct::StopAfter, if stops { "Go on after this one" } else { "Stop after this one" }.into()));
                }
                if offer {
                    menu.extend(self.ending.choices.iter().map(|&then| {
                        let text = match then {
                            Then::Nothing => "When done: nothing",
                            Then::Sleep => "When done: sleep",
                            Then::ShutDown => "When done: shut down",
                        };
                        (QueueAct::Then(then), text.into())
                    }));
                }
                if jobs && pairable {
                    menu.push((QueueAct::Match, match_text.clone()));
                }
                if openable && (sources > 0 || unused > 0) {
                    menu.push((QueueAct::Clear, "Clear list".into()));
                }
                let (acts, items): (Vec<QueueAct>, Vec<SharedString>) = menu.into_iter().unzip();
                d.when(!items.is_empty(), |d| {
                    d.child(Dropdown::menu("run-more", "Queue", items).width(90.).of(at).on_select(act1(&this, move |t, i: usize, w, cx| {
                        match acts[i] {
                            QueueAct::Skip => {
                                if let Some(id) = at {
                                    t.skip(id);
                                }
                            }
                            QueueAct::StopAfter => {
                                if let Some(id) = at {
                                    t.toggle_stop_after(id);
                                }
                            }
                            QueueAct::Then(then) => t.choose_then(then, cx),
                            QueueAct::Match => t.open_matching(to_check > 0, w, cx),
                            QueueAct::Clear => {
                                t.clear(cx);
                                w.focus(&t.focus, cx);
                            }
                        }
                    })))
                })
            })
            .when(!self.settings || running, |d| d.child(match joining {
                // an id of its own: the focus does not stay on it for Start when the page closes
                Some(j) => Btn::new("join", if running { "Cancel" } else { "Join" })
                    .solid(!running)
                    .min_width(120.)
                    .enabled(running || (j.can_join() && !self.blocked))
                    .on_click(act(&this, |t, _, cx| {
                        if t.running {
                            t.cancel();
                        } else {
                            t.start_join(cx);
                        }
                    })),
                None if lacking && !self.start_when_read => {
                    let installing = self.filters.clicked() && self.filters.op().is_some_and(|op| op.tools());
                    Btn::new("install-tools", if installing { "Cancel" } else { "Install tools" })
                        .solid(!installing)
                        .min_width(120.)
                        .enabled(installing || self.filters.op().is_none())
                        .on_click(act(&this, |t, _, cx| {
                            if t.filters.clicked() && t.filters.op().is_some_and(|op| op.tools()) {
                                t.filters.cancel();
                            } else {
                                t.start_filters(Op::Tools(Updates::Install), cx);
                            }
                        }))
                }
                // pressed while the files are read, it says Cancel too and takes that back
                None => Btn::new("start", if running || self.start_when_read { "Cancel" } else { "Start" })
                    .solid(!(running || self.start_when_read))
                    .min_width(if running { 90. } else { 120. })
                    .enabled(running || self.start_when_read || can_start || self.waits_for_read())
                    .on_click(act(&this, |t, _, cx| {
                        if t.running {
                            t.cancel();
                        } else if t.start_when_read {
                            t.start_when_read = false;
                        } else {
                            t.start(cx);
                        }
                    })),
            }));

        let page = div()
            .id("root")
            .track_focus(&self.focus)
            .on_action(cx.listener(|_, _: &Tab, window, cx| {
                widgets::set_keyboard(true, cx);
                window.focus_next(cx);
            }))
            .on_action(cx.listener(|_, _: &TabPrev, window, cx| {
                widgets::set_keyboard(true, cx);
                window.focus_prev(cx);
            }))
            // Esc cancels a countdown; else it leaves the settings or join page or closes the profiles' row (an open
            // dropdown keeps it to itself)
            .on_key_down(cx.listener(|t, e: &KeyDownEvent, window, cx| {
                if t.counting() && e.keystroke.key == "escape" {
                    t.cancel_ending();
                    cx.notify();
                } else if t.settings && e.keystroke.key == "escape" {
                    t.show_settings(false, window, cx);
                } else if t.joining.is_some() && e.keystroke.key == "escape" {
                    t.close_join(window, cx);
                } else if t.matching.is_some() && e.keystroke.key == "escape" {
                    t.matching_escape(window, cx);
                } else if t.profile_row.is_some() && e.keystroke.key == "escape" {
                    t.close_profile_row(window, cx);
                    cx.notify();
                }
            }))
            // Ctrl+O and Ctrl+Enter, before a focused button or box can take them
            .capture_key_down(cx.listener(|t, e: &KeyDownEvent, window, cx| {
                let m = &e.keystroke.modifiers;
                if !m.secondary(cx) || m.shift || m.alt {
                    return;
                }
                match e.keystroke.key.as_str() {
                    "o" if t.joining.is_none() && !t.settings => {
                        if !e.is_held {
                            t.browse(Dialog::Files, window, cx);
                        }
                    }
                    // never Cancel, not even through a button that has the focus
                    "enter" => {
                        if !e.is_held && !t.running && t.joining.is_none() && !t.settings && t.profile_row.is_none() {
                            t.start(cx);
                        }
                    }
                    _ => return,
                }
                cx.stop_propagation();
                cx.notify();
            }))
            // the whole window takes files and folders
            .on_drop(cx.listener(|t, paths: &ExternalPaths, _, cx| {
                if t.joining.is_none() {
                    t.add_paths(paths.paths().to_vec(), cx);
                } else if !t.running {
                    t.message = "Join files: go back to add sources".into();
                    cx.notify();
                }
            }))
            .size_full()
            .flex()
            .flex_col()
            .p(px(16.))
            .gap(px(12.))
            .bg(c.window)
            .map(|d| frame::round_bottom(d, window))
            .text_color(c.text)
            .text_size(px(13.))
            .child(top)
            .children(profile_row)
            .children(watch_row)
            .children(note_row)
            .children(self.ending_row(c, &this))
            // what is between the top row and the footer scrolls when the window is too low for it
            .child(middle)
            .children(not_used)
            .child(footer);
        frame::framed(window, cx, "Synmux", act(&this, |t, _, cx| t.leave(cx)), page)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_filter_menu_is_grouped_and_leaves_empty_groups_out() {
        let (all, groups) = filter_menu(|_| true);
        assert_eq!(all.len(), 15);
        assert_eq!(groups.iter().map(|g| (g.0, &*g.1)).collect::<Vec<_>>(), [(0, "Picture"), (3, "Repair"), (9, "Enhance"), (13, "Color")]);
        let (some, groups) = filter_menu(|name| matches!(name, "Rotate" | "Deinterlace" | "HDR to SDR"));
        assert_eq!(some, ["Rotate", "Deinterlace", "HDR to SDR"]);
        assert_eq!(groups.iter().map(|g| (g.0, &*g.1)).collect::<Vec<_>>(), [(0, "Picture"), (1, "Repair"), (2, "Color")]);
    }

    #[test]
    fn a_choice_that_is_not_installed_says_so() {
        assert_eq!(audio_label(AudioCodec::Copy, &[]), "Copy");
        assert_eq!(audio_label(AudioCodec::Opus, &[AudioCodec::Opus]), "Opus");
        assert_eq!(audio_label(AudioCodec::Aac, &[AudioCodec::Opus]), "AAC (qaac), missing");
    }
}
