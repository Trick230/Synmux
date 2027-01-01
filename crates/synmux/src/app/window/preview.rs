// The preview's window: one picture of the selected source before and after the filters. It follows the main
// window's options; the picture is made on its own thread, one at a time.
use std::cell::Cell;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use gpui::{
    canvas, div, fill, point, prelude::*, px, relative, rgb, rgba, size, App, Bounds, ContentMask, Context, Corners, CursorStyle, Entity, FocusHandle, IntoElement,
    KeyDownEvent, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, DispatchPhase, Pixels, Point, Render, RenderImage, SharedString,
    Subscription, Task, TitlebarOptions, Window, WindowBounds, WindowOptions,
};
use synmux_core::media::files;
use synmux_core::filters::{filter, grade};
use synmux_core::media::model::{Crop, Deint, Filters, Grade, Kind, Mode, Rotate, VideoCodec, VideoInfo, CROP_MAX};
use synmux_core::filters::preview::{self, Before, Error, Picture, Request, Shown};
use synmux_core::convert::encode;
use synmux_core::convert::run::{self, Control, Kept};
use synmux_core::convert::trim;
use synmux_core::tools::Tools;

use super::text::{self, parse_time, time, GAP};
use super::{running, Done, MainWindow, RunHandle, Slot, Tab, TabPrev};
use crate::app::frame;
use crate::app::theme::{self, Theme};
use crate::app::widgets::{self, Btn, Slider};

/// A change of the options waits this long before a new picture is asked for.
const PAUSE: Duration = Duration::from_millis(250);
/// A match whose colours are further off than this (0..1) is told.
const ROUGH: f64 = 0.04;
/// Work that takes longer is told.
const SLOW: Duration = Duration::from_millis(300);

#[derive(Clone, Copy, Debug, PartialEq)]
enum View {
    Split,
    Before,
    After,
    Crop, // the source with the crop's edges on it, to move them
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Zoom {
    Fit,
    One,
    Two,
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct Rect {
    x: f32,
    y: f32,
    w: f32,
    h: f32,
}

/// Where the pictures go, from the area's corner, and the pan that is in force.
struct Place {
    canvas: Rect,
    after: Rect,
    pan: (f32, f32),
}

/// One direction: centred when it fits, else panned without leaving the area.
fn axis(area: f32, len: f32, pan: f32) -> (f32, f32) {
    let centre = (area - len) / 2.;
    if len <= area {
        return (centre, 0.);
    }
    let at = (centre + pan).clamp(area - len, 0.);
    (at, at - centre)
}

/// The canvas is the whole source picture at its display aspect; the after picture lies inside it, `kept`
/// taken off each side. `scale`: device pixels per logical one.
fn place(
    area: (f32, f32),
    scale: f32,
    source: (u32, u32),
    dar: Option<(u32, u32)>,
    kept: [u32; 4],
    after: (u32, u32),
    zoom: Zoom,
    pan: (f32, f32),
) -> Place {
    let (sw, sh) = (source.0.max(1) as f32, source.1.max(1) as f32);
    let [left, top, right, bottom] = kept.map(|n| n as f32);
    let aspect = dar.map_or(sw / sh, |(n, d)| n as f32 / d.max(1) as f32);
    let (fx, fy) = (((sw - left - right) / sw).max(0.001), ((sh - top - bottom) / sh).max(0.001));
    // a row of the after picture on a row of the screen
    let full = after.1 as f32 / scale / fy;
    let h = match zoom {
        Zoom::Fit => full.min(area.1).min(area.0 / aspect),
        Zoom::One => full,
        Zoom::Two => full * 2.,
    };
    let w = h * aspect;
    let ((x, pan_x), (y, pan_y)) = (axis(area.0, w, pan.0), axis(area.1, h, pan.1));
    let canvas = Rect { x, y, w, h };
    let after = Rect { x: x + w * left / sw, y: y + h * top / sh, w: w * fx, h: h * fy };
    Place { canvas, after, pan: (pan_x, pan_y) }
}

const SIDES: [&str; 4] = ["Left", "Top", "Right", "Bottom"];
/// How near to an edge a click takes it.
const NEAR: f32 = 8.;

/// The rotation that undoes this one.
fn undo(turn: Rotate) -> Rotate {
    match turn {
        Rotate::Right => Rotate::Left,
        Rotate::Left => Rotate::Right,
        same => same,
    }
}

/// `sides` with one of them set to an even number that leaves a picture.
fn set_side(mut sides: [u32; 4], side: usize, value: i64, source: (u32, u32)) -> [u32; 4] {
    let len = if side % 2 == 0 { source.0 } else { source.1 };
    let most = len.saturating_sub(sides[(side + 2) % 4]).saturating_sub(64).min(CROP_MAX);
    sides[side] = value.clamp(0, most as i64) as u32 & !1;
    sides
}

/// Where the four edges lie on the canvas: x, y, x, y.
fn edges(canvas: Rect, sides: [u32; 4], source: (u32, u32)) -> [f32; 4] {
    let (x, y) = (canvas.w / source.0.max(1) as f32, canvas.h / source.1.max(1) as f32);
    let [l, t, r, b] = sides.map(|n| n as f32);
    let (l, t) = ((l * x).min(canvas.w), (t * y).min(canvas.h));
    [canvas.x + l, canvas.y + t, canvas.x + (canvas.w - r * x).max(l), canvas.y + (canvas.h - b * y).max(t)]
}

/// The entry whose kept part the window shows and sets.
struct Part {
    id: u64,
    typed: [String; 2],
    duration: f64,
    trim: Option<(f64, f64)>,
}

/// What the pictures should show. A new engine version is a new picture too.
#[derive(Clone, PartialEq)]
struct Wanted {
    request: Request,
    engine: Option<String>,
    run: u64, // the code window's Run: the same script again is a new picture
}

impl Wanted {
    /// The two are the same but for the picture's number.
    fn moved(&self, to: &Wanted) -> bool {
        self.engine == to.engine && self.run == to.run && Request { frame: to.request.frame, ..self.request.clone() } == to.request
    }

    /// Whether a change to `to` waits: a new option may be followed by more, another place or source is meant.
    fn waits(&self, to: &Wanted) -> bool {
        (&self.request.path, self.request.index) == (&to.request.path, to.request.index) && !self.moved(to)
    }
}

/// Whether the live picture goes on until the source's is there, for something to show while the rail is dragged.
/// `pending`: that one was asked for and is not there yet.
fn goes_on(live: Option<&Wanted>, wanted: &Wanted, pending: bool) -> bool {
    pending && live.is_some_and(|l| l.moved(wanted))
}

/// Whether the filter process that stays makes this picture (run::preview).
fn keeps(r: &Request) -> bool {
    r.filters.needs_engine() && r.filters.script.is_none() && files::script_format(&r.path).is_none()
}

/// Stops the worker in `slot` and ends the filter process, off the UI thread. They stay in `slot` until both are
/// gone, so a quit and the next picture wait for that.
pub(super) fn end_kept(kept: &Kept, slot: &Slot) {
    let finished = Arc::new(AtomicBool::new(false));
    let mut slot = slot.lock().unwrap();
    let worker = slot.take();
    let control = worker.as_ref().map_or_else(Control::new, |r| r.control.clone());
    control.cancel();
    *slot = Some(RunHandle { control, finished: finished.clone() });
    let kept = kept.clone();
    std::thread::spawn(move || {
        let _done = Done(finished);
        kept.end();
        while worker.as_ref().is_some_and(|r| !r.finished.load(Ordering::SeqCst)) {
            std::thread::sleep(Duration::from_millis(20));
        }
    });
}

type End = Arc<Mutex<Option<Result<Shown, Error>>>>;

struct Live {
    run: u64,
    request: Request,
    handle: RunHandle,
    /// The source's picture, until it is on screen.
    early: Arc<Mutex<Option<Before>>>,
    /// It was asked for and is not there yet.
    pending: bool,
    end: End,
}

/// What belongs to the pictures on screen.
struct Info {
    source: (u32, u32),
    after: (u32, u32),
    kept: [u32; 4],
    dar_before: Option<(u32, u32)>,
    notes: Vec<String>,
    unfiltered: bool,
}

#[derive(Clone, Copy)]
enum Drag {
    Pan { from: Point<Pixels>, pan: (f32, f32) },
    Divider,
    Rail,
    Edge { side: usize, from: Point<Pixels>, value: u32 },
}

/// What the picture before the filters depends on.
fn before_key(r: &Request) -> Request {
    Request { filters: Filters { rotate: r.filters.rotate, ..Default::default() }, duration: 0., crop: None, before: false, burn: None, fonts: Vec::new(), ..r.clone() }
}

/// The place and the way up of a picture: halves of two different ones are never shown side by side.
fn spot(r: &Request) -> (PathBuf, u32, u64, Rotate) {
    (r.path.clone(), r.index, r.frame, r.filters.rotate)
}

fn image(p: Picture) -> Option<Arc<RenderImage>> {
    // gpui takes the bytes as BGRA
    let pixels = image::RgbaImage::from_raw(p.width, p.height, p.bgra)?;
    Some(Arc::new(RenderImage::new(vec![image::Frame::new(pixels)])))
}

/// The colour adjustment is for SDR only.
fn hdr(v: &VideoInfo) -> bool {
    matches!(encode::effective_color(v).transfer, Some(16 | 18))
}

/// The mean colour (RGB, 0..1) of the 7x7 pixels around x, y of a BGRA picture, those outside it left out.
fn mean(bgra: &[u8], (w, h): (u32, u32), (x, y): (u32, u32)) -> [f64; 3] {
    let (mut sum, mut n) = ([0u32; 3], 0u32);
    for row in y.saturating_sub(3)..(y + 4).min(h) {
        for col in x.saturating_sub(3)..(x + 4).min(w) {
            let Some(p) = bgra.get((row as usize * w as usize + col as usize) * 4..).and_then(|p| p.get(..3)) else { continue };
            (0..3).for_each(|c| sum[c] += p[2 - c] as u32);
            n += 1;
        }
    }
    sum.map(|s| s as f64 / (255 * n.max(1)) as f64)
}

fn replace(slot: &mut Option<Arc<RenderImage>>, new: Option<Arc<RenderImage>>, window: &mut Window) {
    if let Some(old) = std::mem::replace(slot, new) {
        let _ = window.drop_image(old);
    }
}

/// The adjustment that gives a source the colours of a reference picture.
struct Matched {
    source: (PathBuf, u32),
    grade: Grade,
    strength: i32, // how much of it is in the options, in percent
    rough: bool,
}

pub struct PreviewWindow {
    main: Entity<MainWindow>,
    tools: Tools,
    slot: Slot,
    kept: Kept,
    keeping: bool, // the filter process may be there
    source: Option<(PathBuf, u32)>,
    id: Option<u64>,      // the list's entry the picture is of
    copy: bool,           // the video is copied: only the source's picture is shown
    restore: Option<View>, // what was chosen before that
    frame: u64,
    frames: u64,
    fps: f64,
    crop: Option<Option<[u32; 4]>>,
    deint: Option<Deint>, // what the crop was looked for with
    script: Option<(PathBuf, u64, Option<Arc<[u8]>>)>, // the user's script as it was read; None: it could not be
    wanted: Option<Wanted>, // None: nothing to ask for
    asked: Option<Wanted>,
    due: bool, // the pause after the last change is over
    paused: Option<&'static str>, // why
    closed: bool,
    live: Option<Live>,
    since: Option<Instant>, // when the work on screen began
    slow: bool, // it is told by now
    before: Option<Arc<RenderImage>>,
    before_of: Option<Request>,
    after: Option<Arc<RenderImage>>,
    after_of: Option<(PathBuf, u32, u64, Rotate)>,
    info: Option<Info>,
    after_info: Option<Info>, // of an "after" that is still the one of another source
    error: Option<String>,
    view: View,
    zoom: Zoom,
    pan: (f32, f32),
    split: f32, // of the area's width
    side: usize, // the crop edge that the arrows move
    picking: bool, // a click takes the neutral colour
    unread: Option<String>, // why the last one, or a match, gave none
    matching: bool, // a reference picture is asked for or compared
    matched: Option<Matched>,
    drag: Option<Drag>,
    area: Rc<Cell<Bounds<Pixels>>>,
    rail: Rc<Cell<Bounds<Pixels>>>,
    focus: FocusHandle,
    rail_focus: FocusHandle,
    pause: Option<Task<()>>,
    poll: Option<Task<()>>,
    _subscriptions: [Subscription; 2],
}

impl PreviewWindow {
    fn new(main: Entity<MainWindow>, tools: Tools, slot: Slot, kept: Kept, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let focus = cx.focus_handle();
        window.focus(&focus, cx);
        let subscriptions = [
            cx.observe_in(&main, window, |this, _, window, cx| {
                // the kept part's row follows the list too
                cx.notify();
                this.refresh(window, cx);
            }),
            cx.observe_window_appearance(window, |_, window, cx| {
                Theme::system_changed(window, cx);
                window.defer(cx, |window, cx| theme::apply_caption(window, cx));
                cx.notify();
            }),
        ];
        let mut this = PreviewWindow {
            main,
            tools,
            slot,
            kept,
            keeping: false,
            source: None,
            id: None,
            copy: false,
            restore: None,
            frame: 0,
            frames: 1,
            fps: 25.,
            crop: None,
            deint: None,
            script: None,
            wanted: None,
            asked: None,
            due: false,
            paused: None,
            closed: false,
            live: None,
            since: None,
            slow: false,
            before: None,
            before_of: None,
            after: None,
            after_of: None,
            info: None,
            after_info: None,
            error: None,
            view: View::Split,
            zoom: Zoom::Fit,
            pan: (0., 0.),
            split: 0.5,
            side: 0,
            picking: false,
            unread: None,
            matching: false,
            matched: None,
            drag: None,
            area: Rc::default(),
            rail: Rc::default(),
            focus,
            rail_focus: cx.focus_handle().tab_stop(true),
            pause: None,
            poll: None,
            _subscriptions: subscriptions,
        };
        this.refresh(window, cx);
        this
    }

    fn cancel(&self) {
        if let Some(l) = &self.live {
            l.handle.control.cancel();
        }
    }

    /// The window goes: the worker is stopped (not waited for) and the pictures are released.
    fn shut(&mut self, window: &mut Window) {
        if self.closed {
            return;
        }
        self.closed = true;
        self.cancel();
        end_kept(&self.kept, &self.slot);
        (self.live, self.pause, self.poll) = (None, None, None);
        replace(&mut self.before, None, window);
        replace(&mut self.after, None, window);
    }

    /// Something may have changed: a different picture is asked for, after a pause when it was an option.
    fn refresh(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.closed {
            return;
        }
        let main = self.main.read(cx);
        let paused = self.paused;
        self.paused = main.preview_paused();
        let run = main.code_run;
        let found = if self.paused.is_some() { None } else { main.preview_source() };
        let engine = main.filters.installed.as_ref().map(|e| e.version.clone());
        let (id, copy) = (main.sel.main(), main.main_options().video == VideoCodec::Copy);
        let Some(mut request) = found else {
            self.cancel();
            let changed = self.wanted.is_some() || self.paused != paused;
            (self.wanted, self.asked, self.pause) = (None, None, None);
            if changed {
                cx.notify();
            }
            return;
        };
        (self.id, self.copy) = (id, copy);
        if !copy {
            self.view = self.restore.take().unwrap_or(self.view);
        } else if self.restore.is_none() {
            self.restore = Some(std::mem::replace(&mut self.view, View::Before));
        }
        let source = Some((request.path.clone(), request.index));
        let (n, d) = request.video.fps.unwrap_or((25, 1));
        self.fps = n as f64 / d.max(1) as f64;
        self.frames = preview::frames(request.duration, self.fps);
        if self.source != source {
            self.source = source;
            self.frame = self.frames / 10;
            (self.crop, self.error) = (None, None);
        }
        // the crop is looked for on the deinterlaced source
        if self.deint != Some(request.filters.deint) {
            (self.deint, self.crop) = (Some(request.filters.deint), None);
        }
        self.frame = self.frame.min(self.frames - 1);
        request.frame = self.frame;
        // read once, until another script is chosen or the code window runs one
        if self.script.as_ref().map(|s| (&s.0, s.1)) != request.filters.script.as_ref().map(|p| (p, run)) {
            self.script = request.filters.script.as_ref().map(|p| (p.clone(), run, run::read_script(p).ok()));
        }
        request.filters.script_text = self.script.as_ref().and_then(|s| s.2.clone());
        let wanted = Wanted { request, engine, run };
        if self.wanted.as_ref() == Some(&wanted) {
            return;
        }
        self.unread = None;
        // with other filters the process is of no use, and may still be loading them
        if self.keeping && self.wanted.as_ref().is_none_or(|w| w.request.filters != wanted.request.filters || !keeps(&wanted.request)) {
            self.keeping = false;
            end_kept(&self.kept, &self.slot);
        }
        let waits = self.wanted.as_ref().is_some_and(|w| w.waits(&wanted));
        self.wanted = Some(wanted);
        if !waits {
            self.pause = None;
            self.ask(window, cx);
            return;
        }
        self.due = false;
        self.pause = Some(cx.spawn_in(window, async move |this, cx| {
            cx.background_executor().timer(PAUSE).await;
            this.update_in(cx, |t, window, cx| t.ask(window, cx)).ok();
        }));
        cx.notify();
    }

    /// The pause is over (or is not wanted): the picture is made, once the live one has ended.
    fn ask(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.due = true;
        self.dispatch(cx);
        if self.poll.is_none() && self.busy() {
            self.poll = Some(cx.spawn_in(window, async move |this, cx| loop {
                cx.background_executor().timer(Duration::from_millis(15)).await;
                match this.update_in(cx, |t, window, cx| t.tick(window, cx)) {
                    Ok(true) => {}
                    _ => break,
                }
            }));
        }
        cx.notify();
    }

    /// A worker is live, or one is waiting for its turn.
    fn busy(&self) -> bool {
        self.live.is_some() || (self.due && self.wanted.is_some() && self.wanted != self.asked)
    }

    /// Starts the wanted picture; a live worker is stopped first, so there are never two.
    fn dispatch(&mut self, cx: &mut Context<Self>) {
        if !self.due || self.wanted == self.asked {
            return;
        }
        let Some(wanted) = self.wanted.clone() else { return };
        self.since.get_or_insert_with(Instant::now);
        // the slot may hold the worker of a preview window closed before this one
        if let Some(r) = self.slot.lock().unwrap().as_ref().filter(|r| !r.finished.load(Ordering::SeqCst)) {
            if !goes_on(self.asked.as_ref(), &wanted, self.live.as_ref().is_some_and(|l| l.pending)) {
                r.control.cancel();
            }
            return;
        }
        if self.live.is_some() {
            return;
        }
        let (mut request, run) = (wanted.request.clone(), wanted.run);
        request.crop = self.crop;
        request.before = self.before_of.as_ref() != Some(&before_key(&request));
        self.asked = Some(wanted);
        self.keeping |= keeps(&request);

        let control = Control::new();
        // a paused conversion still holds the card's memory: what fits now says nothing about later
        if self.main.read(cx).holding() {
            control.set_aside();
        }
        let finished = Arc::new(AtomicBool::new(false));
        let handle = RunHandle { control: control.clone(), finished: finished.clone() };
        *self.slot.lock().unwrap() = Some(handle.clone());
        let (early, end) = (Arc::new(Mutex::new(None)), End::default());
        let (tools, kept, asked, first, result) = (self.tools.clone(), self.kept.clone(), request.clone(), early.clone(), end.clone());
        std::thread::spawn(move || {
            let _done = Done(finished);
            let r = run::preview(&tools, &asked, &kept, &|b| *first.lock().unwrap() = Some(b), &control);
            *result.lock().unwrap() = Some(r);
        });
        self.live = Some(Live { pending: request.before, request, run, handle, early, end });
        cx.notify();
    }

    /// The 15 ms timer of the work. False: there is nothing left to wait for.
    fn tick(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let finished = self.live.as_ref().is_some_and(|l| l.handle.finished.load(Ordering::SeqCst));
        let early = self.live.as_mut().and_then(|l| {
            let b = l.early.lock().ok()?.take()?;
            l.pending = false;
            Some((l.request.clone(), b))
        });
        if let Some((request, b)) = early {
            self.show_before(&request, b, window);
            cx.notify();
        }
        if finished {
            if let Some(live) = self.live.take() {
                let end = live.end.lock().ok().and_then(|mut e| e.take());
                let end = end.unwrap_or_else(|| Err(Error::Failed("Internal error".into())));
                self.tell_code(live.run, &live.request, &end, cx);
                self.finish(live.request, end, window);
                cx.notify();
            }
        }
        self.dispatch(cx);
        let busy = self.busy();
        if !busy {
            (self.since, self.poll) = (None, None);
        }
        // "Working..." appears a moment after the work began
        let slow = self.since.is_some_and(|s| s.elapsed() > SLOW);
        if self.slow != slow {
            self.slow = slow;
            cx.notify();
        }
        busy
    }

    /// The code window is told how the request for a file it ran ended.
    fn tell_code(&self, run: u64, request: &Request, end: &Result<Shown, Error>, cx: &mut Context<Self>) {
        let Some(path) = request.filters.script.clone() else { return };
        if run == 0 || matches!(end, Err(Error::Cancelled)) || self.stale(request) {
            return;
        }
        let error = match end {
            Err(Error::Failed(m)) => Some(m.lines().collect::<Vec<_>>().join(" ")),
            // the card failed on a line of the script and the processor made up for it
            Ok(s) => s.notes.iter().find(|n| n.starts_with("Filters: script: line ")).map(|n| format!("{}. The processor was used.", n.trim_end_matches('.'))),
            _ => None,
        };
        let said = (run, self.id, path, error);
        self.main.update(cx, |m, cx| {
            m.code_said = Some(said);
            cx.notify();
        });
    }

    /// Another source was selected meanwhile.
    fn stale(&self, request: &Request) -> bool {
        self.source.as_ref() != Some(&(request.path.clone(), request.index))
    }

    /// The source's picture is there before the filtered one.
    fn show_before(&mut self, request: &Request, b: Before, window: &mut Window) {
        if self.stale(request) {
            return;
        }
        let of = |r: &Request| (r.path.clone(), r.index, r.filters.rotate);
        // a jump keeps the size and the crop of the last picture; for another source they are not known yet
        if self.info.is_none() || self.before_of.as_ref().map(of) != Some(of(request)) {
            let source = (b.picture.width, b.picture.height);
            let new = Info { source, after: source, kept: [0; 4], dar_before: b.dar, notes: Vec::new(), unfiltered: false };
            let old = self.info.replace(new);
            self.after_info = self.after_info.take().or(old);
        }
        replace(&mut self.before, image(b.picture), window);
        self.before_of = Some(before_key(request));
    }

    /// The source's picture is there and the filtered one on screen is of another place.
    fn ahead(&self) -> bool {
        self.before_of.as_ref().is_some_and(|r| self.after_of != Some(spot(r)))
    }

    fn finish(&mut self, request: Request, end: Result<Shown, Error>, window: &mut Window) {
        match end {
            Err(Error::Cancelled) => self.asked = None,
            _ if self.stale(&request) => {}
            Err(Error::Failed(m)) => self.error = Some(m.lines().collect::<Vec<_>>().join(" ")),
            Ok(shown) => {
                let v = &request.video;
                let turned = filter::turned(v, request.filters.rotate);
                self.info = Some(Info {
                    source: (turned.width & !1, turned.height & !1),
                    after: (shown.after.width, shown.after.height),
                    kept: shown.kept,
                    dar_before: turned.dar,
                    notes: shown.notes,
                    unfiltered: request.filters.rotate == Rotate::Off && !request.filters.needs_engine() && !filter::decoded(v, &request.filters).bwdif && request.burn.is_none() && !request.filters.sdr,
                });
                if self.deint == Some(request.filters.deint) {
                    self.crop = shown.crop;
                }
                self.error = None;
                self.after_info = None;
                self.after_of = Some(spot(&request));
                replace(&mut self.after, image(shown.after), window);
                let f = &request.filters;
                if f.grade.on && f.script.is_none() && !hdr(v) && self.before_of.as_ref().map(spot) == Some(spot(&request)) {
                    let before = self.before.as_ref().and_then(|p| p.as_bytes(0));
                    if let (Some(before), Some(i)) = (before, self.info.as_mut()) {
                        let note = match grade::lost(&f.grade, before, preview::matrix(v)) {
                            (true, true) => Some("Color clips blacks and whites"),
                            (true, false) => Some("Color clips the blacks"),
                            (false, true) => Some("Color clips the whites"),
                            (false, false) => None,
                        };
                        i.notes.extend(note.map(String::from));
                    }
                }
            }
        }
    }

    fn seek(&mut self, frame: u64, window: &mut Window, cx: &mut Context<Self>) {
        self.frame = frame.min(self.frames - 1);
        self.refresh(window, cx);
        cx.notify();
    }

    fn step(&mut self, pictures: i64, window: &mut Window, cx: &mut Context<Self>) {
        self.seek(self.frame.saturating_add_signed(pictures), window, cx);
    }

    fn second(&self) -> i64 {
        (self.fps.round() as i64).max(1)
    }

    /// The shown source's kept part as the list has it; None: it cannot be trimmed here now.
    fn part(&self, cx: &App) -> Option<Part> {
        self.wanted.as_ref()?;
        let l = self.main.read(cx).list.lock().unwrap();
        let e = l.iter().find(|e| Some(e.id) == self.id && !running(e))?;
        let job = e.job.as_ref().filter(|j| j.media.duration > 0.)?;
        Some(Part { id: e.id, typed: e.trim.clone(), duration: job.media.duration, trim: job.trim })
    }

    /// Writes the shown source's typed start (side 0) or end (1).
    fn set_trim(&mut self, side: usize, typed: String, cx: &mut Context<Self>) {
        let Some(part) = self.part(cx) else { return };
        self.main.update(cx, |m, cx| {
            m.set_trim(part.id, side, typed);
            cx.notify();
        });
        cx.notify();
    }

    /// The picture on screen becomes the first (side 0) or the last (1) kept one.
    fn set_here(&mut self, side: usize, cx: &mut Context<Self>) {
        self.set_trim(side, text::set_at(self.frame, self.frames, self.fps, side == 1), cx);
    }

    fn swap(&mut self, cx: &mut Context<Self>) {
        if self.copy {
            return;
        }
        self.view = if matches!(self.view, View::Before | View::Crop) { View::After } else { View::Before };
        cx.notify();
    }

    fn place(&self, scale: f32) -> Option<Place> {
        let i = self.after_info.as_ref().filter(|_| self.view == View::After).or(self.info.as_ref())?;
        let a = self.area.get().size;
        // the canvas has the source's aspect; a resize only changes how sharp the after picture is
        let (kept, after) = if self.view == View::Crop { ([0; 4], i.source) } else { (i.kept, i.after) };
        Some(place((a.width.as_f32(), a.height.as_f32()), scale, i.source, i.dar_before, kept, after, self.zoom, self.pan))
    }

    /// The crop in force, as the sides of the picture on screen; None: it cannot be changed here now.
    fn crop_sides(&self, cx: &App) -> Option<[u32; 4]> {
        if self.copy {
            return None;
        }
        let wanted = self.wanted.as_ref().filter(|w| w.engine.is_some() && w.request.filters.script.is_none())?;
        // the picture on screen has to be the wanted source, turned as it is wanted
        let (shown, asked) = (self.before_of.as_ref()?, &wanted.request);
        if (&shown.path, shown.index, shown.filters.rotate) != (&asked.path, asked.index, asked.filters.rotate) {
            return None;
        }
        let source = self.info.as_ref()?.source;
        let f = &self.main.read(cx).main_options().filters;
        let sides = match f.crop {
            Crop::Off => [0; 4],
            // still being looked for; without a duration it never is
            Crop::Auto if self.crop.is_none() && asked.duration > 0. => return None,
            Crop::Auto => self.crop.flatten().unwrap_or_default(),
            Crop::Custom => f.crop_px,
        };
        let sides = filter::turned_sides(sides, wanted.request.filters.rotate);
        // as in a conversion, a detection that leaves next to nothing is not followed
        let nothing = source.0 < sides[0] + sides[2] + 64 || source.1 < sides[1] + sides[3] + 64;
        Some(if f.crop == Crop::Auto && nothing { [0; 4] } else { sides })
    }

    /// The eyedropper can read the picture: a filtered one, of what is wanted, that the colour adjustment applies to.
    fn can_pick(&self) -> bool {
        let Some(w) = self.wanted.as_ref().filter(|w| w.engine.is_some() && w.request.filters.script.is_none()) else { return false };
        matches!(self.view, View::Split | View::After)
            && !self.copy
            && !hdr(&w.request.video)
            && self.live.is_none()
            && self.asked.as_ref() == Some(w)
            && self.after.is_some()
            && !self.ahead()
            && self.error.is_none()
    }

    /// The spot under the mouse is made neutral.
    fn pick(&mut self, at: Point<Pixels>, scale: f32, cx: &mut Context<Self>) {
        if !self.can_pick() {
            return;
        }
        let bytes = self.after.as_ref().and_then(|a| a.as_bytes(0));
        let (Some(place), Some(i), Some(bytes), Some(wanted)) = (self.place(scale), self.info.as_ref(), bytes, self.wanted.as_ref()) else { return };
        let p = at - self.area.get().origin;
        let (u, v) = ((p.x.as_f32() - place.after.x) / place.after.w, (p.y.as_f32() - place.after.y) / place.after.h);
        if !(0. ..1.).contains(&u) || !(0. ..1.).contains(&v) {
            return;
        }
        let (w, h) = i.after;
        let shown = mean(bytes, (w, h), ((u * w as f32) as u32, (v * h as f32) as u32));
        let f = &wanted.request.filters;
        // what made the picture: values left from before it was off did not
        let was = if f.grade.on { f.grade } else { Grade::default() };
        let new = grade::neutral(&was, shown, preview::matrix(&wanted.request.video));
        (self.picking, self.unread) = (false, new.is_none().then(|| "No colour can be read there".into()));
        if let Some(new) = new {
            self.main.update(cx, |m, cx| {
                m.edit_options(|o| o.filters.grade = new);
                cx.notify();
            });
        }
        cx.notify();
    }

    /// What is shown now takes a colour adjustment.
    fn takes_color(&self) -> bool {
        let w = self.wanted.as_ref().filter(|w| w.engine.is_some() && w.request.filters.script.is_none());
        !self.copy && w.is_some_and(|w| !hdr(&w.request.video))
    }

    /// The source's picture is there too.
    fn can_match(&self) -> bool {
        self.takes_color()
            && !self.matching
            && self.info.is_some()
            && self.before.is_some()
            && self.before_of.as_ref().map(spot) == self.wanted.as_ref().map(|w| spot(&w.request))
    }

    /// Asks for a picture and sets the colour adjustment so that the source gets its colours.
    fn match_picture(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.can_match() || self.main.read(cx).browsing {
            return;
        }
        let (Some(source), Some(wanted), Some(i), Some(before)) = (self.source.clone(), &self.wanted, &self.info, self.before.clone()) else { return };
        let (size, kept, matrix, tools) = (i.source, i.kept, preview::matrix(&wanted.request.video), self.tools.clone());
        (self.picking, self.unread) = (false, None);
        #[cfg(feature = "drive")]
        let given = crate::app::drive::PICK.lock().unwrap().take();
        #[cfg(not(feature = "drive"))]
        let given: Option<PathBuf> = None;
        let dialog = given.is_none().then(|| {
            let dialog = rfd::AsyncFileDialog::new().set_parent(&*window).set_title("Choose a picture with the colors you want");
            dialog.add_filter("Pictures", &["png", "jpg", "jpeg", "bmp", "webp", "tif", "tiff"]).add_filter("All files", &["*"])
        });
        self.matching = true;
        self.main.update(cx, |m, _| m.browsing = true);
        let main = self.main.downgrade();
        cx.spawn_in(window, async move |this, cx| {
            let path = match dialog {
                Some(d) => d.pick_file().await.map(|f| f.path().to_path_buf()),
                None => given,
            };
            main.update(cx, |m, cx| {
                m.browsing = false;
                cx.notify();
            })
            .ok();
            let found = match path {
                Some(path) => {
                    let work = cx.background_executor().spawn(async move {
                        let r = run::reference(&tools, &path)?;
                        let from = grade::colors(before.as_bytes(0).unwrap_or_default(), size, kept);
                        grade::fit(&from, &grade::colors(&r.bgra, (r.width, r.height), [0; 4]), matrix)
                            .ok_or_else(|| "Too dark or too small to match".to_string())
                    });
                    Some(work.await)
                }
                None => None,
            };
            this.update(cx, |t, cx| {
                t.matching = false;
                match found {
                    // another source is shown, or this one no longer takes colours
                    _ if t.source.as_ref() != Some(&source) || !t.takes_color() => {}
                    None => {}
                    Some(Err(why)) => t.unread = Some(why),
                    Some(Ok((grade, off))) => {
                        t.matched = Some(Matched { source, grade, strength: 100, rough: off > ROUGH });
                        if !t.set_strength(100, cx) {
                            t.unread = Some("The colors cannot be changed now".into());
                        }
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
        cx.notify();
    }

    /// The match, while the options still hold it as it was set here.
    fn held(&self, cx: &App) -> Option<&Matched> {
        let m = self.matched.as_ref().filter(|m| self.takes_color() && self.source.as_ref() == Some(&m.source))?;
        (self.main.read(cx).main_options().filters.grade == grade::part(&m.grade, m.strength)).then_some(m)
    }

    /// False when the options cannot be changed now.
    fn set_strength(&mut self, strength: i32, cx: &mut Context<Self>) -> bool {
        let Some(m) = &mut self.matched else { return false };
        let new = grade::part(&m.grade, strength);
        let done = self.main.update(cx, |m, cx| {
            // the other selected rows get only what changes: from off to on, all the values go together
            m.edit_options(|o| o.filters.grade = Grade::default());
            m.edit_options(|o| o.filters.grade = new);
            cx.notify();
            m.main_options().filters.grade == new
        });
        if done {
            m.strength = strength;
        }
        cx.notify();
        done
    }

    /// Moves one edge; the crop becomes a custom one.
    fn move_edge(&mut self, side: usize, value: i64, cx: &mut Context<Self>) {
        let (Some(sides), Some(source)) = (self.crop_sides(cx), self.info.as_ref().map(|i| i.source)) else { return };
        let new = set_side(sides, side, value, source);
        if new == sides {
            return;
        }
        self.main.update(cx, |m, cx| {
            m.edit_options(|o| {
                let f = &mut o.filters;
                (f.crop, f.crop_px) = (Crop::Custom, filter::turned_sides(new, undo(f.rotate)));
            });
            cx.notify();
        });
        cx.notify();
    }

    /// An arrow key in the crop view: along the edge's direction it moves it, across it takes the edge on that side.
    fn arrow(&mut self, key: &str, far: bool, cx: &mut Context<Self>) {
        let side = SIDES.iter().position(|s| s.eq_ignore_ascii_case(match key {
            "up" => "top",
            "down" => "bottom",
            k => k,
        }));
        let (Some(to), Some(sides)) = (side, self.crop_sides(cx)) else { return };
        if to % 2 != self.side % 2 {
            self.side = to;
            cx.notify();
            return;
        }
        // away from its own border the edge cuts more
        let by = if far { 20 } else { 2 };
        self.move_edge(self.side, sides[self.side] as i64 + if to == self.side { -by } else { by }, cx);
    }

    /// The crop edge under the mouse.
    fn edge_at(&self, p: Point<Pixels>, scale: f32, cx: &App) -> Option<(usize, u32)> {
        let sides = self.crop_sides(cx).filter(|_| self.view == View::Crop)?;
        let at = edges(self.place(scale)?.canvas, sides, self.info.as_ref()?.source);
        let p = p - self.area.get().origin;
        let (x, y) = (p.x.as_f32(), p.y.as_f32());
        let away = |i: usize| {
            let (along, across) = if i % 2 == 0 { (x, y) } else { (y, x) };
            let (from, to) = if i % 2 == 0 { (at[1], at[3]) } else { (at[0], at[2]) };
            if across < from - NEAR || across > to + NEAR { f32::MAX } else { (along - at[i]).abs() }
        };
        let side = (0..4).min_by(|a, b| away(*a).total_cmp(&away(*b)))?;
        (away(side) <= NEAR).then_some((side, sides[side]))
    }

    fn seek_rail(&mut self, x: Pixels, window: &mut Window, cx: &mut Context<Self>) {
        let b = self.rail.get();
        let at = ((x - b.origin.x) / b.size.width.max(px(1.))).clamp(0., 1.);
        self.seek((at as f64 * (self.frames - 1) as f64).round() as u64, window, cx);
    }

    fn drag_to(&mut self, p: Point<Pixels>, window: &mut Window, cx: &mut Context<Self>) {
        match self.drag {
            Some(Drag::Pan { from, pan }) => self.pan = (pan.0 + (p.x - from.x).as_f32(), pan.1 + (p.y - from.y).as_f32()),
            Some(Drag::Divider) => {
                let b = self.area.get();
                self.split = ((p.x - b.origin.x) / b.size.width.max(px(1.))).clamp(0., 1.);
            }
            Some(Drag::Rail) => self.seek_rail(p.x, window, cx),
            Some(Drag::Edge { side, from, value }) => {
                let (Some(place), Some(i)) = (self.place(window.scale_factor()), self.info.as_ref()) else { return };
                let moved = if side % 2 == 0 {
                    (p.x - from.x).as_f32() * i.source.0 as f32 / place.canvas.w.max(1.)
                } else {
                    (p.y - from.y).as_f32() * i.source.1 as f32 / place.canvas.h.max(1.)
                };
                let moved = if side < 2 { moved } else { -moved };
                self.move_edge(side, value as i64 + moved.round() as i64, cx);
            }
            None => return,
        }
        cx.notify();
    }

    fn drop_drag(&mut self, cx: &mut Context<Self>) {
        self.drag = None;
        cx.notify();
    }

    /// The status line, and whether it is a warning.
    fn status(&self, cx: &App) -> (String, bool) {
        if let Some(why) = self.paused {
            return (why.into(), false);
        }
        if self.wanted.is_none() {
            return ("Select a video that is re-encoded".into(), false);
        }
        if let Some(why) = &self.unread {
            return (why.clone(), true);
        }
        // the edges move at once: the picture behind them is not waited for
        if let (View::Crop, None, Some(sides), Some(i)) = (self.view, &self.error, self.crop_sides(cx), &self.info) {
            if sides == [0; 4] {
                return ("The arrow keys or the mouse move the edges".into(), false);
            }
            let mut s = String::new();
            for (name, n) in SIDES.iter().zip(sides) {
                s.push_str(&format!("{name} {n}{GAP}"));
            }
            let (w, h) = (i.source.0.saturating_sub(sides[0] + sides[2]), i.source.1.saturating_sub(sides[1] + sides[3]));
            return (format!("{s}{w}x{h}"), false);
        }
        if self.slow {
            return ("Working...".into(), false);
        }
        if let Some(e) = &self.error {
            return (e.clone(), true);
        }
        if self.copy {
            return ("The video is copied".into(), false);
        }
        let Some(i) = &self.info else { return (String::new(), false) };
        let mut s = format!("{}x{}", i.source.0, i.source.1);
        if i.after != i.source {
            s.push_str(&format!(" -> {}x{}", i.after.0, i.after.1));
        }
        for n in &i.notes {
            s.push_str(&format!("{GAP}{n}"));
        }
        if i.unfiltered {
            s.push_str(GAP);
            s.push_str("No filters on: both are the same");
        }
        (s, false)
    }

    fn picture_area(&self, this: &Entity<Self>, window: &Window, cx: &mut Context<Self>) -> impl IntoElement {
        let scale = window.scale_factor();
        let area = self.area.clone();
        let painter = this.clone();
        let paint = canvas(
            move |b, _, _| area.set(b),
            move |b, _, window, cx| {
                let t = painter.read(cx);
                let (view, split, dragging) = (t.view, t.split, t.drag.is_some());
                let ahead = t.ahead();
                if let Some(p) = t.place(scale) {
                    let at = |r: Rect| Bounds::new(b.origin + point(px(r.x), px(r.y)), size(px(r.w), px(r.h)));
                    let cut = b.size.width * split;
                    let left = Bounds::new(b.origin, size(cut, b.size.height));
                    let right = Bounds::new(b.origin + point(cut, px(0.)), size(b.size.width - cut, b.size.height));
                    let before = (view != View::After).then(|| (t.before.clone(), at(p.canvas), if view == View::Split && !ahead { left } else { b }));
                    let after = (view == View::After || view == View::Split && !ahead).then(|| (t.after.clone(), at(p.after), if view == View::Split { right } else { b }));
                    for (picture, rect, clip) in [before, after].into_iter().flatten() {
                        let Some(picture) = picture else { continue };
                        window.with_content_mask(Some(ContentMask { bounds: clip }), |window| {
                            let _ = window.paint_image(rect, rect, Corners::default(), picture, 0, false);
                        });
                    }
                    let source = t.info.as_ref().map(|i| i.source);
                    if let (View::Crop, Some(sides), Some(source)) = (view, t.crop_sides(cx), source) {
                        let picked = t.side;
                        let k = p.canvas;
                        let [l, t, r, bottom] = edges(k, sides, source);
                        window.with_content_mask(Some(ContentMask { bounds: b }), |window| {
                            // what goes is dark
                            for (x, y, w, h) in [
                                (k.x, k.y, l - k.x, k.h),
                                (r, k.y, k.x + k.w - r, k.h),
                                (l, k.y, r - l, t - k.y),
                                (l, bottom, r - l, k.y + k.h - bottom),
                            ] {
                                window.paint_quad(fill(at(Rect { x, y, w, h }), rgba(0x000000a0)));
                            }
                            // the lines lie on the side that goes, but always inside the area; the picked one is last
                            let (aw, ah) = (b.size.width.as_f32(), b.size.height.as_f32());
                            for side in (0..4).filter(|s| *s != picked).chain([picked]) {
                                let inside = |v: f32, len: f32| if (0. ..=len).contains(&v) { v.clamp(4., (len - 4.).max(4.)) } else { v };
                                let line = match side {
                                    0 => Rect { x: inside(l, aw) - 4., y: t, w: 4., h: bottom - t },
                                    1 => Rect { x: l, y: inside(t, ah) - 4., w: r - l, h: 4. },
                                    2 => Rect { x: inside(r, aw), y: t, w: 4., h: bottom - t },
                                    _ => Rect { x: l, y: inside(bottom, ah), w: r - l, h: 4. },
                                };
                                let core = if side % 2 == 0 {
                                    Rect { x: line.x + 1., w: 2., ..line }
                                } else {
                                    Rect { y: line.y + 1., h: 2., ..line }
                                };
                                window.paint_quad(fill(at(line), gpui::black()));
                                window.paint_quad(fill(at(core), if side == picked { rgb(0xffffff) } else { rgb(0x808080) }));
                            }
                        });
                    }
                }
                if !dragging {
                    return;
                }
                // a drag goes on outside what it began on
                let (moved, up) = (painter.clone(), painter.clone());
                window.on_mouse_event(move |e: &MouseMoveEvent, phase, window, cx| {
                    if phase == DispatchPhase::Bubble {
                        moved.update(cx, |t, cx| {
                            if e.pressed_button == Some(MouseButton::Left) {
                                t.drag_to(e.position, window, cx);
                            } else {
                                t.drop_drag(cx); // the release came unseen
                            }
                        });
                    }
                });
                window.on_mouse_event(move |_: &MouseUpEvent, phase, _, cx| {
                    if phase == DispatchPhase::Bubble {
                        up.update(cx, |t, cx| t.drop_drag(cx));
                    }
                });
            },
        )
        .size_full();

        div()
            .id("preview-area")
            .relative()
            .flex_1()
            .min_h(px(0.))
            .overflow_hidden()
            .bg(rgb(0x161616))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|t, e: &MouseDownEvent, window, cx| {
                    widgets::set_keyboard(false, cx);
                    if t.picking && matches!(t.view, View::Split | View::After) {
                        return t.pick(e.position, window.scale_factor(), cx);
                    }
                    if let Some((side, value)) = t.edge_at(e.position, window.scale_factor(), cx) {
                        t.side = side;
                        t.drag = Some(Drag::Edge { side, from: e.position, value });
                        cx.notify();
                        return;
                    }
                    let pan = t.place(window.scale_factor()).map_or((0., 0.), |p| p.pan);
                    t.drag = Some(Drag::Pan { from: e.position, pan });
                    cx.notify();
                }),
            )
            .when(self.picking && matches!(self.view, View::Split | View::After), |d| d.cursor(CursorStyle::Crosshair))
            .child(paint)
            .when(self.view == View::Split && !self.ahead(), |d| {
                d.child(
                    div()
                        .id("preview-divider")
                        .absolute()
                        .top_0()
                        .bottom_0()
                        .left(relative(self.split))
                        .ml(px(-6.))
                        .w(px(12.))
                        .cursor_col_resize()
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|t, _: &MouseDownEvent, _, cx| {
                                widgets::set_keyboard(false, cx);
                                t.drag = Some(Drag::Divider);
                                cx.stop_propagation();
                                cx.notify();
                            }),
                        )
                        // white between black edges: it shows on any picture
                        .child(
                            div().absolute().top_0().bottom_0().left(px(4.)).w(px(4.)).px(px(1.)).bg(gpui::black()).child(div().size_full().bg(gpui::white())),
                        ),
                )
            })
    }

    fn seek_bar(&self, window: &Window, cx: &mut Context<Self>) -> impl IntoElement {
        let c = theme::colors(cx);
        let ring = self.rail_focus.is_focused(window) && widgets::keyboard(cx);
        let at = if self.frames > 1 { self.frame as f32 / (self.frames - 1) as f32 } else { 0. };
        let rail = self.rail.clone();
        // where the kept part lies: from its first picture to its last
        let kept = self.part(cx).and_then(|p| {
            let (start, end, _) = trim::check(p.trim?, p.duration).ok()?;
            let last = (self.frames - 1).max(1) as f64;
            let on = |frame: f64| (frame / last).clamp(0., 1.) as f32;
            Some((on(start * self.fps), on(end * self.fps - 1.)))
        });
        let paint = canvas(
            move |b, _, _| rail.set(b),
            move |b, _, window, _| {
                let line = Bounds::new(b.origin + point(px(0.), b.size.height / 2. - px(2.)), size(b.size.width, px(4.)));
                window.paint_quad(fill(line, c.track).corner_radii(px(2.)));
                // higher than the rail, so it shows around the fill too
                if let Some((from, to)) = kept {
                    let at = b.origin + point(b.size.width * from, b.size.height / 2. - px(5.));
                    window.paint_quad(fill(Bounds::new(at, size(b.size.width * (to - from).max(0.), px(10.))), c.mark).corner_radii(px(2.)));
                }
                window.paint_quad(fill(Bounds::new(line.origin, size(line.size.width * at, px(4.))), c.accent).corner_radii(px(2.)));
                let thumb = Bounds::new(b.origin + point(b.size.width * at - px(5.), b.size.height / 2. - px(8.)), size(px(10.), px(16.)));
                window.paint_quad(fill(thumb, c.accent).corner_radii(px(2.)));
            },
        )
        .size_full();
        div()
            .id("preview-rail")
            .track_focus(&self.rail_focus)
            .relative()
            .flex_1()
            .min_w(px(60.))
            .h(px(theme::HEIGHT))
            .px(px(5.))
            .rounded(px(theme::RADIUS))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|t, e: &MouseDownEvent, window, cx| {
                    widgets::set_keyboard(false, cx);
                    t.drag = Some(Drag::Rail);
                    t.seek_rail(e.position.x, window, cx);
                }),
            )
            .child(div().size_full().child(paint))
            .when(ring, |d| d.child(div().absolute().inset_0().rounded(px(theme::RADIUS)).border_2().border_color(c.accent)))
    }
}

impl Render for PreviewWindow {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let c = theme::colors(cx);
        let this = cx.entity();
        let row = || div().flex().flex_row().flex_none().items_center().gap(px(8.)).px(px(12.));

        let button = |id: &'static str, text: &'static str, f: fn(&mut Self, &mut Window, &mut Context<Self>)| {
            let t = this.downgrade();
            Btn::new(id, text).min_width(48.).on_click(move |window, cx| {
                t.update(cx, |t, cx| f(t, window, cx)).ok();
            })
        };
        let view = |id, text, v: View, f| button(id, text, f).solid(self.view == v).enabled(!self.copy || v == View::Before);
        let zoom = |id, text, z: Zoom, f| button(id, text, f).solid(self.zoom == z);
        let (status, warn) = self.status(cx);
        let choices = row().flex_wrap()
            .child(view("view-split", "Split", View::Split, |t, _, cx| {
                t.view = View::Split;
                cx.notify();
            }))
            .child(view("view-before", "Before", View::Before, |t, _, cx| {
                t.view = View::Before;
                cx.notify();
            }))
            .child(view("view-after", "After", View::After, |t, _, cx| {
                t.view = View::After;
                cx.notify();
            }))
            .child(
                view("view-crop", "Crop", View::Crop, |t, _, cx| {
                    t.view = View::Crop;
                    cx.notify();
                })
                .enabled(self.crop_sides(cx).is_some()),
            )
            .child(
                button("pick-neutral", "Pick neutral", |t, _, cx| {
                    (t.picking, t.unread) = (!t.picking, None);
                    cx.notify();
                })
                .solid(self.picking)
                // it can always be switched off
                .enabled(self.picking || self.can_pick()),
            )
            .child(button("match-picture", "Match picture...", |t, window, cx| t.match_picture(window, cx)).enabled(self.can_match()))
            .child(div().w(px(8.)))
            .child(zoom("zoom-fit", "Fit", Zoom::Fit, |t, _, cx| {
                (t.zoom, t.pan) = (Zoom::Fit, (0., 0.));
                cx.notify();
            }))
            .child(zoom("zoom-one", "100%", Zoom::One, |t, _, cx| {
                t.zoom = Zoom::One;
                cx.notify();
            }))
            .child(zoom("zoom-two", "200%", Zoom::Two, |t, _, cx| {
                t.zoom = Zoom::Two;
                cx.notify();
            }))
            // after an edit of the user's script
            .when(self.wanted.as_ref().is_some_and(|w| w.request.filters.script.is_some()), |d| {
                d.child(div().w(px(8.))).child(button("reload", "Reload", |t, window, cx| {
                    (t.script, t.wanted, t.asked) = (None, None, None);
                    t.refresh(window, cx);
                    t.main.update(cx, |m, cx| m.check_script(cx));
                }))
            })
            .child(
                div()
                    .id("preview-status")
                    .flex_1()
                    // below this it takes a line of its own
                    .min_w(px(200.))
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_ellipsis()
                    .text_right()
                    .text_color(if warn { c.warn } else { c.dim })
                    .aria_label(SharedString::from(status.clone()))
                    .child(status),
            );
        let strength = self.held(cx).map(|m| {
            let t = this.downgrade();
            let slider = Slider::new("match-strength", "Match strength", m.strength, 0, 100).on_change(move |v, _, cx| {
                t.update(cx, |t, cx| {
                    t.set_strength(v, cx);
                })
                .ok();
            });
            row()
                .child(div().flex_none().text_color(c.dim).child("Match strength"))
                .child(slider)
                .child(div().flex_none().child(format!("{}%", m.strength)))
                .when(m.rough, |d| d.child(div().text_color(c.warn).child("Only partly matched: the pictures are too different")))
        });
        let seek = row()
            .child(self.seek_bar(window, cx))
            .child(button("back-second", "-1 s", |t, window, cx| t.step(-t.second(), window, cx)))
            .child(button("back", "<", |t, window, cx| t.step(-1, window, cx)))
            .child(button("on", ">", |t, window, cx| t.step(1, window, cx)))
            .child(button("on-second", "+1 s", |t, window, cx| t.step(t.second(), window, cx)))
            .child(div().flex_none().child(time(self.frame as f64 / self.fps)))
            .child(div().flex_none().text_color(c.dim).child(format!("#{}", self.frame)));

        let part = self.part(cx);
        let can = part.is_some();
        let (typed, duration, asked) = part.map_or_else(|| (Default::default(), 0., None), |p| (p.typed, p.duration, p.trim));
        let bad = asked.and_then(|t| trim::check(t, duration).err());
        let shown = |typed: &String, empty: f64| {
            let said = match typed.trim() {
                "" => time(empty),
                t => parse_time(t).map_or_else(|| t.to_string(), time),
            };
            div().flex_none().max_w(px(90.)).overflow_hidden().whitespace_nowrap().text_ellipsis().child(said)
        };
        let cap = |t: &'static str| div().flex_none().text_color(c.dim).child(t);
        let length = asked.and_then(|t| trim::check(t, duration).ok()).map_or(duration, |(start, end, _)| end - start);
        let kept = row()
            .gap(px(6.))
            .child(cap("Start"))
            .child(shown(&typed[0], 0.))
            .child(button("set-start", "Set", |t, _, cx| t.set_here(0, cx)).enabled(can))
            .child(cap("End"))
            .child(shown(&typed[1], duration))
            .child(button("set-end", "Set", |t, _, cx| t.set_here(1, cx)).enabled(can))
            .child(
                button("trim-clear", "Clear", |t, _, cx| {
                    t.set_trim(0, String::new(), cx);
                    t.set_trim(1, String::new(), cx);
                })
                .enabled(can && asked.is_some()),
            )
            .when(bad.is_none(), |d| {
                d.child(div().flex_1().min_w(px(0.)).overflow_hidden().whitespace_nowrap().text_ellipsis().text_color(c.dim).child(format!("Length {}", time(length))))
            });

        let page = div()
            .id("preview-root")
            .track_focus(&self.focus)
            .on_action(cx.listener(|_, _: &Tab, window, cx| {
                widgets::set_keyboard(true, cx);
                window.focus_next(cx);
            }))
            .on_action(cx.listener(|_, _: &TabPrev, window, cx| {
                widgets::set_keyboard(true, cx);
                window.focus_prev(cx);
            }))
            // after a click the button keeps the focus, and Space still swaps; after Tab it presses the button
            // the arrows never reach a button: its key handler would turn keyboard focus mode on
            .capture_key_down(cx.listener(|t, e: &KeyDownEvent, window, cx| {
                let one = if e.keystroke.modifiers.shift { t.second() } else { 1 };
                match e.keystroke.key.as_str() {
                    k @ ("left" | "right" | "up" | "down") if t.view == View::Crop => {
                        t.arrow(k, e.keystroke.modifiers.shift, cx)
                    }
                    "left" => t.step(-one, window, cx),
                    "right" => t.step(one, window, cx),
                    k @ ("i" | "o") if !e.keystroke.modifiers.modified() => t.set_here(usize::from(k == "o"), cx),
                    "space" if !widgets::keyboard(cx) => t.swap(cx),
                    "escape" if t.picking => {
                        t.picking = false;
                        cx.notify();
                    }
                    _ => return,
                }
                cx.stop_propagation();
            }))
            .on_key_down(cx.listener(|t, e: &KeyDownEvent, _, cx| {
                if e.keystroke.key == "space" {
                    t.swap(cx);
                    cx.stop_propagation();
                }
            }))
            .size_full()
            .flex()
            .flex_col()
            .gap(px(8.))
            .pb(px(12.))
            .bg(c.window)
            .map(|d| frame::round_bottom(d, window))
            .text_color(c.text)
            .text_size(px(13.))
            .child(self.picture_area(&this, window, cx))
            .child(choices)
            .children(strength)
            .child(kept)
            .children(bad.map(|why| row().child(div().text_color(c.warn).child(why))))
            .child(seek);
        let shut = this.downgrade();
        let leave = move |window: &mut Window, cx: &mut App| {
            shut.update(cx, |t, _| t.shut(window)).ok();
            true
        };
        frame::framed(window, cx, "Synmux preview", leave, page)
    }
}

impl MainWindow {
    /// Why no picture is made for now.
    pub(super) fn preview_paused(&self) -> Option<&'static str> {
        if self.running && !self.holding() {
            Some(if self.idle_watch() {
                "Paused while watching a folder"
            } else if self.joining.is_some() {
                "Paused while joining"
            } else {
                "Paused while converting"
            })
        } else {
            self.filters.clicked().then_some("Paused while updating")
        }
    }

    /// What the preview shows of the selected source; None: nothing is converted or it has no video. A copied
    /// video is shown as it is, without filters.
    /// Whether `preview_source` has one, without copying anything.
    pub(super) fn has_preview_source(&self) -> bool {
        let l = self.list.lock().unwrap();
        let main = l.iter().find(|e| Some(e.id) == self.sel.main());
        main.is_some_and(|e| e.options.mode == Mode::Convert && e.job.as_ref().is_some_and(|j| j.media.tracks.iter().any(|t| t.kind == Kind::Video && t.keep)))
    }

    pub(super) fn preview_source(&self) -> Option<Request> {
        let l = self.list.lock().unwrap();
        let main = l.iter().find(|e| Some(e.id) == self.sel.main())?;
        let (options, job) = (&main.options, main.job.as_ref()?);
        if options.mode != Mode::Convert {
            return None;
        }
        let copy = options.video == VideoCodec::Copy;
        let t = job.media.tracks.iter().find(|t| t.kind == Kind::Video && t.keep)?;
        let burned = job.media.tracks.iter().position(|t| t.kind == Kind::Subtitle && t.keep && t.burn);
        let burn = burned.filter(|_| !copy).map(|b| {
            let mut media = job.media.clone();
            // a change to another track is no reason for a new picture: the files added after the burned one are
            // left out, and of the others before it only the places stay
            let mut n = 0;
            media.tracks.retain(|t| {
                n += 1;
                n <= b + 1 || t.file.is_none()
            });
            for (_, t) in media.tracks.iter_mut().enumerate().filter(|(n, _)| *n != b) {
                (t.keep, t.burn, t.default, t.forced, t.audio) = (false, false, false, false, None);
                (t.lang, t.title) = Default::default();
                t.file = t.file.as_ref().map(|_| PathBuf::new());
            }
            media
        });
        Some(Request {
            path: t.file.clone().unwrap_or_else(|| job.media.path.clone()),
            index: t.index,
            video: t.video.clone().unwrap_or_default(),
            duration: if t.duration > 0.0 { t.duration } else { job.media.duration },
            filters: if copy { Filters::default() } else { options.filters.clone() },
            ten_bit: options.vo().ten_bit,
            frame: 0,
            crop: None,
            before: false,
            fonts: burn.as_ref().map(|_| job.edits.attach.clone()).unwrap_or_default(),
            burn,
        })
    }

    /// Opens the preview window, or brings the open one forward.
    pub(super) fn open_preview(&mut self, cx: &mut Context<Self>) {
        #[cfg(feature = "drive")]
        let hidden = std::env::var_os("SYNMUX_HIDDEN").is_some();
        #[cfg(not(feature = "drive"))]
        let hidden = false;
        if let Some(open) = self.preview {
            let front = |window: &mut Window| {
                if !hidden {
                    window.activate_window();
                }
            };
            if open.update(cx, |_, window, _| front(window)).is_ok() {
                return;
            }
            self.preview = None;
        }
        if self.preview_opening {
            return;
        }
        self.preview_opening = true;
        let (main, tools, slot, kept) = (cx.entity(), self.tools.clone(), self.preview_slot.clone(), self.kept.clone());
        let bounds = Bounds::centered(None, size(px(960.), px(640.)), cx);
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            window_min_size: Some(size(px(560.), px(400.))),
            focus: !hidden,
            show: !hidden,
            titlebar: Some(TitlebarOptions { title: Some("Synmux preview".into()), ..Default::default() }),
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
            let view = cx.new(|cx| PreviewWindow::new(main, tools, slot, kept, window, cx));
            let closing = view.clone();
            window.on_window_should_close(cx, move |window, cx: &mut App| {
                closing.update(cx, |t, _| t.shut(window));
                true
            });
            window.defer(cx, |window, cx| theme::apply_caption(window, cx));
            view
        });
        cx.spawn(async move |this, cx| {
            let opened = open.await;
            this.update(cx, |t, cx| {
                t.preview_opening = false;
                match opened {
                    Ok(window) => t.preview = Some(window),
                    Err(e) => t.message = format!("Cannot open the preview: {e:#}"),
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// The main window goes: the preview goes with it.
    pub(super) fn close_preview(&mut self, cx: &mut Context<Self>) {
        if let Some(open) = self.preview.take() {
            open.update(cx, |t, window, _| {
                t.shut(window);
                window.remove_window();
            })
            .ok();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rect(x: f32, y: f32, w: f32, h: f32) -> Rect {
        Rect { x, y, w, h }
    }

    #[test]
    fn fit_shrinks_to_the_area_and_never_enlarges() {
        let p = place((960., 600.), 1., (1920, 1080), None, [0; 4], (1920, 1080), Zoom::Fit, (50., 50.));
        assert_eq!((p.canvas, p.after, p.pan), (rect(0., 30., 960., 540.), rect(0., 30., 960., 540.), (0., 0.)));
        let p = place((960., 600.), 1., (320, 180), None, [0; 4], (320, 180), Zoom::Fit, (0., 0.));
        assert_eq!(p.canvas, rect(320., 210., 320., 180.));
    }

    #[test]
    fn a_crop_and_a_resize_line_up_with_the_source() {
        let p = place((2000., 2000.), 1., (400, 200), None, [40, 20, 40, 20], (320, 160), Zoom::One, (0., 0.));
        assert_eq!((p.canvas, p.after), (rect(800., 900., 400., 200.), rect(840., 920., 320., 160.)));
        // half the size: one pixel of the after picture is still one of the screen
        let p = place((2000., 2000.), 1., (400, 200), None, [0; 4], (200, 100), Zoom::One, (0., 0.));
        assert_eq!(p.canvas, rect(900., 950., 200., 100.));
        let p = place((2000., 2000.), 1., (720, 576), Some((16, 9)), [0; 4], (720, 576), Zoom::One, (0., 0.));
        assert_eq!((p.canvas.w, p.canvas.h), (1024., 576.));
    }

    #[test]
    fn zooms_count_device_pixels_and_the_pan_stays_inside() {
        let p = place((400., 300.), 1.5, (1920, 1080), None, [0; 4], (1920, 1080), Zoom::One, (0., 0.));
        assert_eq!((p.canvas.w, p.canvas.h), (1280., 720.));
        let p = place((400., 300.), 1.5, (1920, 1080), None, [0; 4], (1920, 1080), Zoom::Two, (0., 0.));
        assert_eq!((p.canvas.w, p.canvas.h), (2560., 1440.));
        for (pan, at, kept) in [((9999., 9999.), (0., 0.), (440., 210.)), ((-9999., -9999.), (-880., -420.), (-440., -210.))] {
            let p = place((400., 300.), 1.5, (1920, 1080), None, [0; 4], (1920, 1080), Zoom::One, pan);
            assert_eq!(((p.canvas.x, p.canvas.y), p.pan), (at, kept));
        }
    }

    #[test]
    fn a_crop_edge_stays_even_and_leaves_a_picture() {
        let source = (1440, 1080);
        assert_eq!(set_side([22, 0, 0, 0], 0, 24, source), [24, 0, 0, 0]);
        assert_eq!(set_side([22, 0, 0, 0], 0, 25, source), [24, 0, 0, 0]);
        assert_eq!(set_side([22, 0, 0, 0], 0, -2, source), [0; 4]);
        assert_eq!(set_side([22, 0, 0, 0], 2, 9999, source), [22, 0, 1354, 0]);
        assert_eq!(set_side([0; 4], 1, 9999, (4096, 4096)), [0, 2000, 0, 0]);
        assert_eq!(set_side([2000, 0, 2000, 0], 0, 1998, source)[0], 0);
        assert_eq!(edges(rect(10., 20., 720., 540.), [20, 40, 60, 80], source), [20., 40., 700., 520.]);
    }

    #[test]
    fn a_moved_edge_survives_the_rotation() {
        for turn in Rotate::ALL {
            assert_eq!(filter::turned_sides(filter::turned_sides([2, 4, 6, 8], turn), undo(turn)), [2, 4, 6, 8]);
        }
    }

    fn wanted(path: &str, frame: u64, height: u32) -> Wanted {
        let filters = Filters { height, ..Default::default() };
        let request = Request { path: path.into(), index: 0, video: Default::default(), duration: 10., filters, ten_bit: false, frame, crop: None, before: false, burn: None, fonts: Vec::new() };
        Wanted { request, engine: Some("82".into()), run: 0 }
    }

    #[test]
    fn only_a_changed_option_waits() {
        let now = wanted("a", 5, 720);
        assert!(!now.waits(&wanted("a", 90, 720)) && !now.waits(&wanted("b", 5, 720)) && !now.waits(&wanted("b", 9, 480)));
        assert!(now.waits(&wanted("a", 5, 480)) && now.waits(&wanted("a", 6, 480)));
        assert!(now.waits(&Wanted { engine: None, ..now.clone() }));
    }

    #[test]
    fn a_jump_lets_the_sources_picture_through() {
        let live = wanted("a", 5, 720);
        assert!(goes_on(Some(&live), &wanted("a", 6, 720), true));
        assert!(!goes_on(Some(&live), &wanted("a", 6, 720), false));
        assert!(!goes_on(Some(&live), &wanted("a", 6, 480), true) && !goes_on(Some(&live), &wanted("b", 6, 720), true));
        assert!(!goes_on(None, &live, true));
    }

    #[test]
    fn the_picked_colour_is_the_mean_within_the_picture() {
        // 10x8, BGRA: blue 51, red by the column
        let p: Vec<u8> = (0..80).flat_map(|n| [51, 0, (n % 10) as u8 * 10, 255]).collect();
        assert_eq!(mean(&p, (10, 8), (5, 4)), [50. / 255., 0., 0.2]);
        // at a corner 4x4 are left
        assert_eq!(mean(&p, (10, 8), (0, 0)), [15. / 255., 0., 0.2]);
    }
}
