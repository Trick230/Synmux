// The code box: many lines of Python with their numbers and colours, no wrapping. The editing is
// crate::app::editor and the colouring crate::app::python; this draws the lines in view, takes the keys and
// the mouse and speaks to the IME. Where the lines start, and in what, is found again only after an edit.

use std::borrow::Cow;
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::time::Duration;

use gpui::{
    actions, div, fill, point, prelude::*, px, size, App, Bounds, ClipboardItem, ContentMask, Context, CursorStyle, DispatchPhase,
    ElementId, ElementInputHandler, Entity, EntityInputHandler, EventEmitter, FocusHandle, Focusable, GlobalElementId, Hsla,
    KeyBinding, LayoutId, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, PaintQuad, Pixels, Point, Role,
    ScrollEvent, ShapedLine, SharedString, Style, Subscription, Task, TextAlign, TextRun, UTF16Selection, UnderlineStyle,
    Window, relative,
};

use super::set_keyboard;
use super::textbox::{
    Backspace, Copy, Cut, Delete, DeleteWordBack, DeleteWordForward, End, Home, Left, Paste, Redo, Right, SelectAll, SelectEnd,
    SelectHome, SelectLeft, SelectRight, SelectWordLeft, SelectWordRight, Undo, WordLeft, WordRight, BLINK,
};
use crate::app::editor::Editor;
use crate::app::python::{self, Kind, State};
use crate::app::theme::{self, Colors};

actions!(synmux_code_box, [Up, Down, SelectUp, SelectDown, PageUp, PageDown, SelectPageUp, SelectPageDown, Newline, Indent, Outdent]);

pub(super) const CONTEXT: &str = "CodeBox";
const FONT_SIZE: f32 = 13.;
const LINE: f32 = 19.;
const PAD: f32 = 8.; // on both sides of the numbers and of the text
const BAR: f32 = 8.;
const TICK: Duration = Duration::from_millis(40); // of the scrolling while a drag is outside

/// The keys the code box has beyond the text box's.
pub fn bind_keys(cx: &mut App) {
    macro_rules! k {
        ($keys:expr, $a:expr) => {
            KeyBinding::new($keys, $a, Some(CONTEXT))
        };
    }
    cx.bind_keys([
        k!("up", Up),
        k!("down", Down),
        k!("shift-up", SelectUp),
        k!("shift-down", SelectDown),
        k!("pageup", PageUp),
        k!("pagedown", PageDown),
        k!("shift-pageup", SelectPageUp),
        k!("shift-pagedown", SelectPageDown),
        k!("enter", Newline),
        k!("shift-enter", Newline),
        k!("tab", Indent),
        k!("shift-tab", Outdent),
    ]);
}

/// The system's usual monospace font.
fn family(window: &Window) -> SharedString {
    if cfg!(windows) {
        return "Consolas".into();
    }
    if cfg!(target_os = "macos") {
        return "Menlo".into();
    }
    let there = window.text_system().all_font_names();
    let usual = ["DejaVu Sans Mono", "Liberation Mono", "Noto Sans Mono", "Ubuntu Mono"];
    usual.into_iter().find(|f| there.iter().any(|t| t == f)).unwrap_or("monospace").into()
}

/// A line as drawn: a tab is spaces up to the next multiple of 4.
fn shown(line: &str) -> Cow<'_, str> {
    if !line.contains('\t') {
        return line.into();
    }
    let (mut out, mut column) = (String::new(), 0);
    for c in line.chars() {
        let n = if c == '\t' { 4 - column % 4 } else { 1 };
        if c == '\t' {
            out.push_str(&"    "[..n]);
        } else {
            out.push(c);
        }
        column += n;
    }
    out.into()
}

/// The place in the drawn line of the line's byte `i`.
fn to_shown(line: &str, i: usize) -> usize {
    shown(&line[..i]).len()
}

/// The line's byte at (or after) the drawn line's byte `j`.
fn from_shown(line: &str, j: usize) -> usize {
    if !line.contains('\t') {
        return j.min(line.len());
    }
    let (mut drawn, mut column) = (0, 0);
    for (i, c) in line.char_indices() {
        if drawn >= j {
            return i;
        }
        let n = if c == '\t' { 4 - column % 4 } else { 1 };
        drawn += if c == '\t' { n } else { c.len_utf8() };
        column += n;
    }
    line.len()
}

/// What a code box tells its owner.
pub enum CodeBoxEvent {
    /// The text is not the one it was (typing, paste, undo, `replace_all`...), never by `set_text`.
    Changed,
    /// The cursor or the selection moved.
    Moved,
}

#[derive(Clone, std::marker::Copy)]
enum Drag {
    Select(Point<Pixels>), // where the mouse is
    /// A scrollbar's thumb: where the mouse and the scroll were when it was taken.
    Bar { vertical: bool, from: Pixels, at: Pixels },
}

/// Where the last frame drew.
#[derive(Clone, std::marker::Copy, Default)]
struct Geometry {
    bounds: Bounds<Pixels>,
    text: Bounds<Pixels>, // right of the numbers
    advance: Pixels,      // of one character
    width: Pixels,        // of the text
    height: Pixels,
}

impl Geometry {
    /// Whether the vertical and the horizontal scrollbar show.
    fn bars(&self) -> (bool, bool) {
        (self.height > self.bounds.size.height, self.width > self.text.size.width)
    }

    /// The most the text scrolls.
    fn limit(&self) -> Point<Pixels> {
        let (v, h) = self.bars();
        let x = self.width - self.text.size.width + px(if v { BAR } else { 0. });
        let y = self.height - self.bounds.size.height + px(if h { BAR } else { 0. });
        point(if h { x } else { px(0.) }, if v { y } else { px(0.) })
    }

    fn track(&self, vertical: bool) -> Bounds<Pixels> {
        let (v, h) = self.bars();
        let b = self.bounds;
        if vertical {
            let length = b.size.height - px(if h { BAR } else { 0. });
            Bounds::new(point(b.right() - px(BAR), b.top()), size(px(BAR), length))
        } else {
            let length = self.text.size.width - px(if v { BAR } else { 0. });
            Bounds::new(point(self.text.left(), b.bottom() - px(BAR)), size(length, px(BAR)))
        }
    }

    fn thumb(&self, vertical: bool, scroll: Point<Pixels>) -> Option<Bounds<Pixels>> {
        let (v, h) = self.bars();
        if !(if vertical { v } else { h }) {
            return None;
        }
        let track = self.track(vertical);
        let max = if vertical { self.limit().y } else { self.limit().x };
        let view = if vertical { track.size.height } else { track.size.width };
        let length = (view * (view / (view + max))).max(px(24.)).min(view);
        let at = ((if vertical { scroll.y } else { scroll.x }) / max).clamp(0., 1.) * (view - length);
        Some(if vertical {
            Bounds::new(track.origin + point(px(0.), at), size(px(BAR), length))
        } else {
            Bounds::new(track.origin + point(at, px(0.)), size(length, px(BAR)))
        })
    }
}

pub struct CodeBox {
    editor: Editor,
    focus: FocusHandle,
    enabled: bool,
    family: SharedString,
    lines: Vec<(usize, State)>, // each line's start and what it starts in
    columns: usize,             // of the longest line
    error: Option<usize>,       // the marked line, from 1
    show_error: bool,           // bring it into view at the next frame
    scroll: Point<Pixels>,
    reveal: Option<bool>, // bring the cursor into view at the next frame; true: to the middle
    geometry: Geometry,
    drag: Option<Drag>,
    scrolling: Option<Task<()>>,
    blink_on: bool,
    blink: Option<Task<()>>,
    _subs: Vec<Subscription>,
}

impl EventEmitter<CodeBoxEvent> for CodeBox {}

impl Focusable for CodeBox {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl CodeBox {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let focus = cx.focus_handle().tab_stop(true);
        let _subs = vec![
            cx.on_focus_in(&focus, window, |t, window, cx| t.restart_blink(window, cx)),
            cx.on_focus_out(&focus, window, |t, _, window, cx| {
                t.finish_composition(window, cx);
                t.blink = None;
                t.blink_on = true;
                t.drop_drag(cx);
                cx.notify();
            }),
            cx.observe_window_activation(window, |t, window, cx| t.restart_blink(window, cx)),
        ];
        CodeBox {
            editor: Editor::code(),
            focus,
            enabled: true,
            family: family(window),
            lines: vec![(0, State::default())],
            columns: 0,
            error: None,
            show_error: false,
            scroll: Point::default(),
            reveal: None,
            geometry: Geometry::default(),
            drag: None,
            scrolling: None,
            blink_on: true,
            blink: None,
            _subs,
        }
    }

    pub fn text(&self) -> &str {
        self.editor.text()
    }

    /// Another text: the cursor at its start, nothing to undo, no marked line.
    pub fn set_text(&mut self, text: &str, window: &Window, cx: &mut Context<Self>) {
        self.editor.set_text(text);
        self.editor.move_to(0);
        self.index();
        self.error = None;
        self.scroll = Point::default();
        self.reveal = None;
        window.notify_text_input_changed(&self.focus);
        cx.notify();
    }

    /// The file the text is from; undo and redo bring it back with the text.
    pub fn source(&self) -> Option<&Path> {
        self.editor.origin.as_deref()
    }

    pub fn set_source(&mut self, source: Option<PathBuf>) {
        self.editor.origin = source;
    }

    /// Another text as one undo step.
    pub fn replace_all(&mut self, text: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.finish_composition(window, cx);
        if self.editor.replace_all(text) {
            self.edited(true, window, cx);
        }
    }

    /// The cursor's line and column, from 1.
    pub fn cursor(&self) -> (usize, usize) {
        let at = self.editor.cursor();
        let line = self.line_of(at);
        (line + 1, self.editor.text()[self.lines[line].0..at].chars().count() + 1)
    }

    /// Marks a line (from 1) as the one with the error; a newly marked one is brought into view, the cursor stays.
    pub fn mark_line(&mut self, line: Option<usize>, cx: &mut Context<Self>) {
        // at the next frame: the error's own bar may have made the box smaller by then
        self.show_error = line.is_some() && (self.show_error || line != self.error);
        self.error = line;
        cx.notify();
    }

    /// Selects the next match, ignoring case; false when there is none.
    pub fn find_next(&mut self, query: &str, window: &mut Window, cx: &mut Context<Self>) -> bool {
        self.find(query, true, window, cx)
    }

    pub fn find_prev(&mut self, query: &str, window: &mut Window, cx: &mut Context<Self>) -> bool {
        self.find(query, false, window, cx)
    }

    fn find(&mut self, query: &str, forward: bool, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let found = self.editor.find(query, forward);
        if found {
            self.reveal = Some(true);
            self.tell_moved(window, cx);
        }
        found
    }

    pub fn set_enabled(&mut self, enabled: bool, cx: &mut Context<Self>) {
        if self.enabled != enabled {
            self.enabled = enabled;
            cx.notify();
        }
    }

    // --- lines

    /// After an edit: where each line starts and what it starts in.
    fn index(&mut self) {
        let (mut start, mut state) = (0, State::default());
        self.lines.clear();
        self.columns = 0;
        for line in self.editor.text().split('\n') {
            self.lines.push((start, state));
            state = python::line(line, state).1;
            self.columns = self.columns.max(shown(line).chars().count());
            start += line.len() + 1;
        }
    }

    fn line_of(&self, offset: usize) -> usize {
        self.lines.partition_point(|l| l.0 <= offset).saturating_sub(1)
    }

    fn line_range(&self, line: usize) -> Range<usize> {
        let end = self.lines.get(line + 1).map_or(self.editor.text().len(), |next| next.0 - 1);
        self.lines[line].0..end
    }

    fn line_text(&self, line: usize) -> &str {
        &self.editor.text()[self.line_range(line)]
    }

    fn shape(&self, line: usize, c: &Colors, window: &Window) -> ShapedLine {
        let range = self.line_range(line);
        let text = &self.editor.text()[range.clone()];
        // the IME's text, within this line
        let marked = self.editor.marked().map_or(0..0, |m| {
            m.start.clamp(range.start, range.end) - range.start..m.end.clamp(range.start, range.end) - range.start
        });
        let font = gpui::font(self.family.clone());
        let mut runs = vec![];
        let mut at = 0;
        for (len, kind) in python::line(text, self.lines[line].1).0 {
            let color: Hsla = match kind {
                Kind::Plain => c.text,
                Kind::Comment => c.code_comment,
                Kind::String => c.code_string,
                Kind::Number => c.code_number,
                Kind::Keyword => c.code_keyword,
                Kind::Call => c.code_call,
            }
            .into();
            // cut where the marked text begins and ends
            let end = at + len;
            for cut in [marked.start, marked.end, end] {
                let cut = cut.clamp(at, end);
                if cut > at {
                    let underline = (marked.contains(&at)).then_some(UnderlineStyle { color: Some(color), thickness: px(1.), wavy: false });
                    let len = to_shown(text, cut) - to_shown(text, at);
                    runs.push(TextRun { len, font: font.clone(), color, background_color: None, underline, strikethrough: None });
                    at = cut;
                }
            }
        }
        window.text_system().shape_line(SharedString::from(shown(text).into_owned()), px(FONT_SIZE), &runs, None)
    }

    /// Where byte `offset` of `line` is drawn, from the text's start.
    fn x_of(&self, shaped: &ShapedLine, line: usize, offset: usize) -> Pixels {
        shaped.x_for_index(to_shown(self.line_text(line), offset - self.lines[line].0))
    }

    /// Where the text's first character is drawn.
    fn origin(&self) -> Point<Pixels> {
        point(self.geometry.text.left() + px(PAD), self.geometry.bounds.top()) - self.scroll
    }

    fn index_at(&self, position: Point<Pixels>, window: &Window, cx: &App) -> usize {
        let from = position - self.origin();
        let line = ((from.y / px(LINE)).floor().max(0.) as usize).min(self.lines.len() - 1);
        let shaped = self.shape(line, &theme::colors(cx), window);
        self.lines[line].0 + from_shown(self.line_text(line), shaped.closest_index_for_x(from.x))
    }

    // --- the view

    fn scroll_to(&mut self, to: Point<Pixels>) -> bool {
        let max = self.geometry.limit();
        let to = point(to.x.clamp(px(0.), max.x.max(px(0.))), to.y.clamp(px(0.), max.y.max(px(0.))));
        let moved = to != self.scroll;
        self.scroll = to;
        moved
    }

    /// Sets the frame's geometry and brings the cursor into view when asked to.
    fn place(&mut self, bounds: Bounds<Pixels>, c: &Colors, window: &Window) {
        let font = window.text_system().resolve_font(&gpui::font(self.family.clone()));
        let advance = window.text_system().ch_advance(font, px(FONT_SIZE)).unwrap_or(px(FONT_SIZE * 0.55));
        let digits = self.lines.len().to_string().len().max(3);
        let gutter = advance * digits as f32 + px(2. * PAD);
        let text = Bounds::new(bounds.origin + point(gutter, px(0.)), size((bounds.size.width - gutter).max(px(0.)), bounds.size.height));
        let first = (self.scroll.y / px(LINE)) as usize;
        let count = (bounds.size.height / px(LINE)) as usize + 2;
        // wide characters make a line wider than its count says: the lines in view are measured
        let mut width = advance * self.columns as f32;
        for line in first..(first + count).min(self.lines.len()) {
            width = width.max(self.shape(line, c, window).width());
        }
        let cursor = self.editor.cursor();
        let line = self.line_of(cursor);
        let x = self.x_of(&self.shape(line, c, window), line, cursor) + px(PAD);
        let height = px(LINE) * self.lines.len() as f32;
        self.geometry = Geometry { bounds, text, advance, width: width.max(x) + px(2. * PAD), height };

        let mut to = self.scroll;
        if let Some(middle) = self.reveal.take() {
            let (v, h) = self.geometry.bars();
            let view = size(text.size.width - px(if v { BAR } else { 0. }), bounds.size.height - px(if h { BAR } else { 0. }));
            let top = px(LINE) * line as f32;
            if middle && (top < to.y || top + px(LINE) > to.y + view.height) {
                to.y = top - (view.height - px(LINE)) / 2.;
            }
            to.y = to.y.min(top).max(top + px(LINE) - view.height);
            let margin = advance * 2.;
            to.x = to.x.min(x - margin).max(x + margin - view.width);
        }
        if let Some(n) = self.error.filter(|_| std::mem::take(&mut self.show_error)) {
            let view = bounds.size.height - px(if self.geometry.bars().1 { BAR } else { 0. });
            let top = px(LINE) * n.saturating_sub(1) as f32;
            // with some lines around it, where the box has them
            let room = (px(LINE) * 3.).min((view - px(LINE)) / 2.).max(px(0.));
            to.y = to.y.min(top - room).max(top + px(LINE) + room - view);
        }
        self.scroll_to(to);
    }

    // --- events

    /// The cursor shows solid, then blinks (only while this box has the focus in the active window).
    fn restart_blink(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.blink_on = true;
        self.blink = None;
        cx.notify();
        if !self.enabled || !self.focus.is_focused(window) || !window.is_window_active() {
            return;
        }
        self.blink = Some(cx.spawn_in(window, async move |this, cx| loop {
            cx.background_executor().timer(BLINK).await;
            let go = this.update_in(cx, |t, window, cx| {
                let live = t.focus.is_focused(window) && window.is_window_active();
                t.blink_on = if live { !t.blink_on } else { true };
                cx.notify();
                live
            });
            if !matches!(go, Ok(true)) {
                break;
            }
        }));
    }

    fn tell_moved(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        window.notify_text_selection_changed(&self.focus);
        window.invalidate_character_coordinates();
        self.restart_blink(window, cx);
        cx.emit(CodeBoxEvent::Moved);
    }

    fn moved(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.reveal = Some(false);
        self.tell_moved(window, cx);
    }

    /// An edit was made (`changed`: the text is not the one it was).
    fn edited(&mut self, changed: bool, window: &mut Window, cx: &mut Context<Self>) {
        window.notify_text_input_changed(&self.focus);
        if changed {
            self.index();
            cx.emit(CodeBoxEvent::Changed);
        }
        self.moved(window, cx);
    }

    fn finish_composition(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.editor.marked().is_some() {
            let before = self.editor.text().to_string();
            self.editor.unmark();
            let changed = self.editor.text() != before;
            self.edited(changed, window, cx);
        }
    }

    fn mouse_down(&mut self, e: &MouseDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        for vertical in [true, false] {
            let Some(thumb) = self.geometry.thumb(vertical, self.scroll) else { continue };
            if self.geometry.track(vertical).contains(&e.position) {
                if thumb.contains(&e.position) {
                    let (from, at) = if vertical { (e.position.y, self.scroll.y) } else { (e.position.x, self.scroll.x) };
                    self.drag = Some(Drag::Bar { vertical, from, at });
                    cx.notify();
                }
                return;
            }
        }
        if !self.enabled {
            return;
        }
        set_keyboard(false, cx);
        self.finish_composition(window, cx);
        window.focus(&self.focus, cx);
        let i = self.index_at(e.position, window, cx);
        match e.click_count {
            0 | 1 => {
                if e.modifiers.shift {
                    self.editor.select_to(i);
                } else {
                    self.editor.move_to(i);
                }
                self.drag = Some(Drag::Select(e.position));
                self.scrolling = Some(cx.spawn_in(window, async move |this, cx| loop {
                    cx.background_executor().timer(TICK).await;
                    if this.update_in(cx, |t, window, cx| t.scroll_outside(window, cx)).is_err() {
                        break;
                    }
                }));
            }
            2 => {
                let r = self.editor.word_at(i);
                self.editor.select_range(r);
            }
            _ => self.editor.select_line(i),
        }
        self.tell_moved(window, cx);
    }

    /// The selection goes to the mouse, or to the nearest point of the text in view.
    fn select_at(&mut self, position: Point<Pixels>, window: &mut Window, cx: &mut Context<Self>) {
        let t = self.geometry.text;
        let inside = point(position.x.clamp(t.left(), t.right()), position.y.clamp(t.top(), t.bottom() - px(1.)));
        let i = self.index_at(inside, window, cx);
        if i != self.editor.cursor() {
            self.editor.select_to(i);
            self.tell_moved(window, cx);
        }
    }

    /// A drag held outside the text scrolls it, faster the further out.
    fn scroll_outside(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(Drag::Select(at)) = self.drag else { return };
        let t = self.geometry.text;
        let by = point(at.x - at.x.clamp(t.left(), t.right()), at.y - at.y.clamp(t.top(), t.bottom()));
        if self.scroll_to(self.scroll + point(by.x * 0.5, by.y * 0.5)) {
            self.select_at(at, window, cx);
            cx.notify();
        }
    }

    fn drag_to(&mut self, position: Point<Pixels>, window: &mut Window, cx: &mut Context<Self>) {
        match self.drag {
            Some(Drag::Select(_)) => {
                self.drag = Some(Drag::Select(position));
                self.select_at(position, window, cx);
            }
            Some(Drag::Bar { vertical, from, at }) => {
                let Some(thumb) = self.geometry.thumb(vertical, self.scroll) else { return };
                let track = self.geometry.track(vertical);
                let max = self.geometry.limit();
                let mut to = self.scroll;
                if vertical {
                    let room = (track.size.height - thumb.size.height).max(px(1.));
                    to.y = at + (position.y - from) * (max.y / room);
                } else {
                    let room = (track.size.width - thumb.size.width).max(px(1.));
                    to.x = at + (position.x - from) * (max.x / room);
                }
                if self.scroll_to(to) {
                    window.invalidate_character_coordinates();
                    cx.notify();
                }
            }
            None => {}
        }
    }

    fn drop_drag(&mut self, cx: &mut Context<Self>) {
        self.scrolling = None;
        if self.drag.take().is_some() {
            cx.notify();
        }
    }

    fn wheel(&mut self, e: &ScrollEvent, window: &mut Window, cx: &mut Context<Self>) {
        let by = e.delta.pixel_delta(px(LINE));
        if self.scroll_to(self.scroll - by) {
            window.invalidate_character_coordinates();
            cx.stop_propagation();
            cx.notify();
        }
    }

    // --- actions

    fn go(&mut self, window: &mut Window, cx: &mut Context<Self>, f: impl FnOnce(&mut Editor)) {
        if self.enabled {
            f(&mut self.editor);
            self.moved(window, cx);
        }
    }

    fn page(&mut self, down: bool, select: bool, window: &mut Window, cx: &mut Context<Self>) {
        let lines = ((self.geometry.bounds.size.height / px(LINE)) as isize - 1).max(1);
        let lines = if down { lines } else { -lines };
        if self.enabled {
            self.scroll_to(self.scroll + point(px(0.), px(LINE) * lines as f32));
            self.go(window, cx, |e| e.vertical(lines, select));
        }
    }

    fn change(&mut self, window: &mut Window, cx: &mut Context<Self>, f: impl FnOnce(&mut Editor) -> bool) {
        if self.enabled {
            let changed = f(&mut self.editor);
            self.edited(changed, window, cx);
        }
    }

    fn copy(&mut self, _: &Copy, _: &mut Window, cx: &mut Context<Self>) {
        if self.enabled && !self.editor.selection().is_empty() {
            cx.write_to_clipboard(ClipboardItem::new_string(self.editor.selected_text().to_string()));
        }
    }

    fn cut(&mut self, _: &Cut, window: &mut Window, cx: &mut Context<Self>) {
        if self.enabled && !self.editor.selection().is_empty() {
            cx.write_to_clipboard(ClipboardItem::new_string(self.editor.selected_text().to_string()));
            self.change(window, cx, |e| e.delete_selection());
        }
    }

    fn paste(&mut self, _: &Paste, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) {
            self.change(window, cx, |e| e.paste(&text));
        }
    }
}

impl EntityInputHandler for CodeBox {
    fn text_for_range(
        &mut self,
        range_utf16: Range<usize>,
        actual_range: &mut Option<Range<usize>>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<String> {
        let range = self.editor.range_from_utf16(&range_utf16);
        actual_range.replace(self.editor.range_to_utf16(&range));
        Some(self.editor.text()[range].to_string())
    }

    fn selected_text_range(&mut self, _: bool, _: &mut Window, _: &mut Context<Self>) -> Option<UTF16Selection> {
        Some(UTF16Selection { range: self.editor.range_to_utf16(&self.editor.selection()), reversed: self.editor.reversed() })
    }

    fn set_selected_text_range(&mut self, range_utf16: Range<usize>, window: &mut Window, cx: &mut Context<Self>) {
        self.editor.set_selection_utf16(range_utf16);
        self.moved(window, cx);
    }

    fn text_length_utf16(&mut self, _: &mut Window, _: &mut Context<Self>) -> Option<usize> {
        Some(self.editor.len_utf16())
    }

    fn marked_text_range(&self, _: &mut Window, _: &mut Context<Self>) -> Option<Range<usize>> {
        self.editor.marked().map(|r| self.editor.range_to_utf16(&r))
    }

    fn unmark_text(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.finish_composition(window, cx);
    }

    fn replace_text_in_range(&mut self, range_utf16: Option<Range<usize>>, new_text: &str, window: &mut Window, cx: &mut Context<Self>) {
        if self.enabled {
            let before = self.editor.text().to_string();
            self.editor.replace(range_utf16, new_text);
            let changed = self.editor.text() != before;
            self.edited(changed, window, cx);
        }
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        range_utf16: Option<Range<usize>>,
        new_text: &str,
        new_selected_range_utf16: Option<Range<usize>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.enabled {
            let before = self.editor.text().to_string();
            self.editor.replace_and_mark(range_utf16, new_text, new_selected_range_utf16);
            let changed = self.editor.text() != before;
            self.edited(changed, window, cx);
        }
    }

    fn bounds_for_range(&mut self, range_utf16: Range<usize>, _: Bounds<Pixels>, window: &mut Window, cx: &mut Context<Self>) -> Option<Bounds<Pixels>> {
        let range = self.editor.range_from_utf16(&range_utf16);
        let line = self.line_of(range.start);
        let shaped = self.shape(line, &theme::colors(cx), window);
        let end = range.end.min(self.line_range(line).end);
        let origin = self.origin() + point(px(0.), px(LINE) * line as f32);
        Some(Bounds::from_corners(
            origin + point(self.x_of(&shaped, line, range.start), px(0.)),
            origin + point(self.x_of(&shaped, line, end), px(LINE)),
        ))
    }

    fn character_index_for_point(&mut self, point: Point<Pixels>, window: &mut Window, cx: &mut Context<Self>) -> Option<usize> {
        self.geometry.text.contains(&point).then(|| self.editor.offset_to_utf16(self.index_at(point, window, cx)))
    }
}

/// The numbers, the lines in view, the selection, the cursor and the scrollbars.
struct CodeElement {
    input: Entity<CodeBox>,
}

#[derive(Default)]
struct Prepaint {
    under: Vec<PaintQuad>,
    numbers: Vec<(Point<Pixels>, ShapedLine)>,
    selection: Vec<PaintQuad>,
    lines: Vec<(Point<Pixels>, ShapedLine)>,
    cursor: Option<PaintQuad>,
    bars: Vec<(Bounds<Pixels>, bool)>,
}

impl Element for CodeElement {
    type RequestLayoutState = ();
    type PrepaintState = Prepaint;

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&gpui::InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, ()) {
        let mut style = Style::default();
        style.size.width = relative(1.).into();
        style.size.height = relative(1.).into();
        (window.request_layout(style, [], cx), ())
    }

    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&gpui::InspectorElementId>,
        bounds: Bounds<Pixels>,
        _: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) -> Prepaint {
        let c = theme::colors(cx);
        self.input.update(cx, |t, _| t.place(bounds, &c, window));
        let t = self.input.read(cx);
        let g = t.geometry;
        let focused = t.enabled && t.focus.is_focused(window);
        let sel = t.editor.selection();
        let cursor = t.editor.cursor();
        let cursor_line = t.line_of(cursor);
        let first = (t.scroll.y / px(LINE)) as usize;
        let count = (bounds.size.height / px(LINE)) as usize + 2;
        let origin = t.origin();
        let font = gpui::font(t.family.clone());
        let mut p = Prepaint::default();
        for line in first..(first + count).min(t.lines.len()) {
            let y = origin.y + px(LINE) * line as f32;
            let row = Bounds::new(point(bounds.left(), y), size(bounds.size.width, px(LINE)));
            let error = t.error == Some(line + 1);
            if error {
                p.under.push(fill(row, c.code_mark));
            } else if focused && sel.is_empty() && line == cursor_line {
                p.under.push(fill(row, c.code_line));
            }
            let number = (line + 1).to_string();
            let color: Hsla = if error || line == cursor_line { c.text } else { c.dim }.into();
            let run = TextRun { len: number.len(), font: font.clone(), color, background_color: None, underline: None, strikethrough: None };
            let number = window.text_system().shape_line(number.into(), px(FONT_SIZE), &[run], None);
            p.numbers.push((point(g.text.left() - px(PAD) - number.width(), y), number));

            let shaped = t.shape(line, &c, window);
            let range = t.line_range(line);
            // also without the focus: the find bar has it while it selects the matches
            if sel.start <= range.end && sel.end > range.start && !sel.is_empty() {
                let from = t.x_of(&shaped, line, sel.start.max(range.start));
                let mut to = t.x_of(&shaped, line, sel.end.min(range.end));
                // the line break is selected too
                if sel.end > range.end {
                    to += g.advance * 0.5;
                }
                p.selection.push(fill(Bounds::from_corners(point(origin.x + from, y), point(origin.x + to, y + px(LINE))), c.pick));
            }
            if focused && sel.is_empty() && t.blink_on && line == cursor_line {
                let x = origin.x + t.x_of(&shaped, line, cursor);
                p.cursor = Some(fill(Bounds::new(point(x, y), size(px(1.), px(LINE))), c.text));
            }
            p.lines.push((point(origin.x, y), shaped));
        }
        for vertical in [true, false] {
            if let Some(thumb) = g.thumb(vertical, t.scroll) {
                let held = matches!(t.drag, Some(Drag::Bar { vertical: v, .. }) if v == vertical);
                p.bars.push((thumb, held));
            }
        }
        p
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&gpui::InspectorElementId>,
        bounds: Bounds<Pixels>,
        _: &mut (),
        p: &mut Prepaint,
        window: &mut Window,
        cx: &mut App,
    ) {
        let c = theme::colors(cx);
        let (focus, enabled, drag, text) = {
            let t = self.input.read(cx);
            (t.focus.clone(), t.enabled, t.drag, t.geometry.text)
        };
        if enabled {
            window.handle_input(&focus, ElementInputHandler::new(bounds, self.input.clone()), cx);
        }
        window.with_content_mask(Some(ContentMask { bounds }), |window| {
            for q in p.under.drain(..) {
                window.paint_quad(q);
            }
            for (at, number) in &p.numbers {
                number.paint(*at, px(LINE), TextAlign::Left, None, window, cx).ok();
            }
            window.with_content_mask(Some(ContentMask { bounds: text }), |window| {
                for q in p.selection.drain(..) {
                    window.paint_quad(q);
                }
                for (at, line) in &p.lines {
                    line.paint(*at, px(LINE), TextAlign::Left, None, window, cx).ok();
                }
                if let Some(q) = p.cursor.take() {
                    window.paint_quad(q);
                }
            });
            for (thumb, held) in &p.bars {
                let hot = *held || thumb.contains(&window.mouse_position());
                window.paint_quad(fill(*thumb, if hot { c.mark } else { c.disabled }).corner_radii(px(BAR / 2.)));
            }
        });
        if drag.is_some() {
            // a drag goes on outside the box: it follows the mouse until the button is up
            let input = self.input.clone();
            window.on_mouse_event(move |e: &MouseMoveEvent, phase, window, cx| {
                if phase == DispatchPhase::Bubble {
                    input.update(cx, |t, cx| {
                        // a move without the button down (its release came unseen) ends the drag
                        if e.pressed_button == Some(MouseButton::Left) {
                            t.drag_to(e.position, window, cx);
                        } else {
                            t.drop_drag(cx);
                        }
                    });
                }
            });
            let input = self.input.clone();
            window.on_mouse_event(move |e: &MouseUpEvent, phase, _, cx| {
                if phase == DispatchPhase::Bubble && e.button == MouseButton::Left {
                    input.update(cx, |t, cx| t.drop_drag(cx));
                }
            });
        }
    }
}

impl Render for CodeBox {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let c = theme::colors(cx);
        let enabled = self.enabled;
        let focused = enabled && self.focus.is_focused(window);
        if !enabled && self.focus.is_focused(window) {
            // a disabled control leaves the tab order: hand the focus on
            window.defer(cx, |window, cx| window.focus_next(cx));
        }
        let id = SharedString::from(format!("codebox-{}", cx.entity_id().as_u64()));
        // the line with the cursor only: not all the text on every frame
        let line = self.line_text(self.line_of(self.editor.cursor())).to_string();

        div()
            .id(id)
            .relative()
            .flex_1()
            .w_full()
            .min_h(px(0.))
            .rounded(px(theme::RADIUS))
            .bg(c.edit)
            .role(Role::MultilineTextInput)
            .aria_label("Code")
            .aria_value(SharedString::from(line))
            .on_scroll(cx.listener(Self::wheel))
            .on_mouse_down(MouseButton::Left, cx.listener(Self::mouse_down))
            .when(enabled, |d| {
                d.key_context(CONTEXT)
                    .track_focus(&self.focus)
                    .cursor(CursorStyle::IBeam)
                    .on_action(cx.listener(|t, _: &Left, w, cx| t.go(w, cx, |e| e.left(false))))
                    .on_action(cx.listener(|t, _: &Right, w, cx| t.go(w, cx, |e| e.right(false))))
                    .on_action(cx.listener(|t, _: &SelectLeft, w, cx| t.go(w, cx, |e| e.left(true))))
                    .on_action(cx.listener(|t, _: &SelectRight, w, cx| t.go(w, cx, |e| e.right(true))))
                    .on_action(cx.listener(|t, _: &Up, w, cx| t.go(w, cx, |e| e.vertical(-1, false))))
                    .on_action(cx.listener(|t, _: &Down, w, cx| t.go(w, cx, |e| e.vertical(1, false))))
                    .on_action(cx.listener(|t, _: &SelectUp, w, cx| t.go(w, cx, |e| e.vertical(-1, true))))
                    .on_action(cx.listener(|t, _: &SelectDown, w, cx| t.go(w, cx, |e| e.vertical(1, true))))
                    .on_action(cx.listener(|t, _: &PageUp, w, cx| t.page(false, false, w, cx)))
                    .on_action(cx.listener(|t, _: &PageDown, w, cx| t.page(true, false, w, cx)))
                    .on_action(cx.listener(|t, _: &SelectPageUp, w, cx| t.page(false, true, w, cx)))
                    .on_action(cx.listener(|t, _: &SelectPageDown, w, cx| t.page(true, true, w, cx)))
                    .on_action(cx.listener(|t, _: &WordLeft, w, cx| t.go(w, cx, |e| e.word_left(false))))
                    .on_action(cx.listener(|t, _: &WordRight, w, cx| t.go(w, cx, |e| e.word_right(false))))
                    .on_action(cx.listener(|t, _: &SelectWordLeft, w, cx| t.go(w, cx, |e| e.word_left(true))))
                    .on_action(cx.listener(|t, _: &SelectWordRight, w, cx| t.go(w, cx, |e| e.word_right(true))))
                    .on_action(cx.listener(|t, _: &Home, w, cx| t.go(w, cx, |e| e.home(false))))
                    .on_action(cx.listener(|t, _: &End, w, cx| t.go(w, cx, |e| e.end(false))))
                    .on_action(cx.listener(|t, _: &SelectHome, w, cx| t.go(w, cx, |e| e.home(true))))
                    .on_action(cx.listener(|t, _: &SelectEnd, w, cx| t.go(w, cx, |e| e.end(true))))
                    .on_action(cx.listener(|t, _: &SelectAll, w, cx| t.go(w, cx, |e| e.select_all())))
                    .on_action(cx.listener(|t, _: &Backspace, w, cx| t.change(w, cx, |e| e.backspace())))
                    .on_action(cx.listener(|t, _: &Delete, w, cx| t.change(w, cx, |e| e.delete())))
                    .on_action(cx.listener(|t, _: &DeleteWordBack, w, cx| t.change(w, cx, |e| e.delete_word_back())))
                    .on_action(cx.listener(|t, _: &DeleteWordForward, w, cx| t.change(w, cx, |e| e.delete_word_forward())))
                    .on_action(cx.listener(|t, _: &Newline, w, cx| t.change(w, cx, |e| e.newline())))
                    .on_action(cx.listener(|t, _: &Indent, w, cx| t.change(w, cx, |e| e.tab())))
                    .on_action(cx.listener(|t, _: &Outdent, w, cx| t.change(w, cx, |e| e.outdent())))
                    .on_action(cx.listener(|t, _: &Undo, w, cx| t.change(w, cx, |e| e.undo())))
                    .on_action(cx.listener(|t, _: &Redo, w, cx| t.change(w, cx, |e| e.redo())))
                    .on_action(cx.listener(Self::copy))
                    .on_action(cx.listener(Self::cut))
                    .on_action(cx.listener(Self::paste))
            })
            .child(div().absolute().inset(px(2.)).child(CodeElement { input: cx.entity() }))
            // the border: the accent while the box has the focus
            .child(
                div()
                    .absolute()
                    .inset_0()
                    .rounded(px(theme::RADIUS))
                    .border(px(if focused { 2. } else { 1. }))
                    .border_color(if focused { c.accent } else { c.edit_line }),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tabs_are_drawn_to_the_next_stop() {
        let line = "\tab\té\tx";
        assert_eq!(shown(line), "    ab  é   x");
        assert_eq!([0, 1, 3, 4, 6].map(|i| to_shown(line, i)), [0, 4, 6, 8, 10]);
        assert_eq!([0, 4, 6, 8, 10].map(|j| from_shown(line, j)), [0, 1, 3, 4, 6]);
        assert_eq!(from_shown(line, 99), line.len());
        assert_eq!(from_shown("abc", 9), 3);
    }
}
