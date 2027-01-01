// The single-line text box: an outline (the accent while it has the focus). The editing is
// crate::app::editor; this draws it, takes the keys and the mouse and speaks to the IME.
//
// The element is derived from the text input of gpui's examples/input.rs.
// Copyright 2022 - 2025 Zed Industries, Inc. Licensed under the Apache License, Version 2.0
// (see LICENSE-APACHE next to Cargo.toml). Modified: it draws crate::app::editor::Editor, scrolls
// horizontally, blinks its cursor, selects with the mouse beyond its edges and emits events.
use std::ops::Range;
use std::time::Duration;

use gpui::{
    actions, div, fill, point, prelude::*, px, size, App, Bounds, ClipboardItem, Context, CursorStyle, DispatchPhase, ElementId,
    ElementInputHandler, Entity, EntityInputHandler, EventEmitter, FocusHandle, Focusable, GlobalElementId, KeyBinding, LayoutId,
    MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, PaintQuad, Pixels, Point, Role, ShapedLine, SharedString, Style,
    Subscription, Task, TextAlign, TextRun, UTF16Selection, UnderlineStyle, Window, relative,
};
use crate::app::editor::{clean_path, Editor};

use super::set_keyboard;
use crate::app::theme;

actions!(
    synmux_text_box,
    [
        Left,
        Right,
        SelectLeft,
        SelectRight,
        WordLeft,
        WordRight,
        SelectWordLeft,
        SelectWordRight,
        Home,
        End,
        SelectHome,
        SelectEnd,
        Backspace,
        Delete,
        DeleteWordBack,
        DeleteWordForward,
        SelectAll,
        Copy,
        Cut,
        Paste,
        Undo,
        Redo,
    ]
);

const CONTEXT: &str = "TextBox";
/// Where the keys below work: the code box takes the same ones.
const KEYS: &str = "TextBox || CodeBox";
pub(super) const BLINK: Duration = Duration::from_millis(500);

/// The keys of every text box and code box.
pub fn bind_keys(cx: &mut App) {
    macro_rules! k {
        ($keys:expr, $a:expr) => {
            KeyBinding::new($keys, $a, Some(KEYS))
        };
    }
    cx.bind_keys([
        k!("left", Left),
        k!("right", Right),
        k!("shift-left", SelectLeft),
        k!("shift-right", SelectRight),
        k!("home", Home),
        k!("end", End),
        k!("shift-home", SelectHome),
        k!("shift-end", SelectEnd),
        k!("backspace", Backspace),
        k!("delete", Delete),
    ]);
    #[cfg(not(target_os = "macos"))]
    cx.bind_keys([
        k!("ctrl-left", WordLeft),
        k!("ctrl-right", WordRight),
        k!("ctrl-shift-left", SelectWordLeft),
        k!("ctrl-shift-right", SelectWordRight),
        k!("ctrl-backspace", DeleteWordBack),
        k!("ctrl-delete", DeleteWordForward),
        k!("ctrl-a", SelectAll),
        k!("ctrl-c", Copy),
        k!("ctrl-x", Cut),
        k!("ctrl-v", Paste),
        k!("ctrl-z", Undo),
        k!("ctrl-y", Redo),
        k!("ctrl-shift-z", Redo),
    ]);
    #[cfg(target_os = "macos")]
    cx.bind_keys([
        k!("alt-left", WordLeft),
        k!("alt-right", WordRight),
        k!("alt-shift-left", SelectWordLeft),
        k!("alt-shift-right", SelectWordRight),
        k!("cmd-left", Home),
        k!("cmd-right", End),
        k!("cmd-shift-left", SelectHome),
        k!("cmd-shift-right", SelectEnd),
        k!("alt-backspace", DeleteWordBack),
        k!("alt-delete", DeleteWordForward),
        k!("cmd-a", SelectAll),
        k!("cmd-c", Copy),
        k!("cmd-x", Cut),
        k!("cmd-v", Paste),
        k!("cmd-z", Undo),
        k!("cmd-shift-z", Redo),
    ]);
    super::codebox::bind_keys(cx);
}

/// The Mac's Edit menu: the native file panels have their copy and paste through it.
#[cfg(target_os = "macos")]
pub fn edit_menu() -> gpui::Menu {
    use gpui::{Menu, MenuItem, OsAction};
    Menu::new("Edit").items([
        MenuItem::os_action("Undo", Undo, OsAction::Undo),
        MenuItem::os_action("Redo", Redo, OsAction::Redo),
        MenuItem::separator(),
        MenuItem::os_action("Cut", Cut, OsAction::Cut),
        MenuItem::os_action("Copy", Copy, OsAction::Copy),
        MenuItem::os_action("Paste", Paste, OsAction::Paste),
        MenuItem::os_action("Select All", SelectAll, OsAction::SelectAll),
    ])
}

/// What a text box tells its owner.
pub enum TextBoxEvent {
    /// The user changed the text (typing, paste, cut, undo...), never `set_text`.
    Changed,
    /// The box lost the focus.
    Left,
}

pub struct TextBox {
    editor: Editor,
    focus: FocusHandle,
    label: SharedString,
    placeholder: SharedString,
    enabled: bool,
    scroll: Pixels, // how far the text is moved left
    line: Option<ShapedLine>,
    bounds: Option<Bounds<Pixels>>,
    selecting: bool,
    blink_on: bool,
    blink: Option<Task<()>>,
    _subs: Vec<Subscription>,
}

impl EventEmitter<TextBoxEvent> for TextBox {}

impl Focusable for TextBox {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl TextBox {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let focus = cx.focus_handle().tab_stop(true);
        let _subs = vec![
            cx.on_focus_in(&focus, window, |t, window, cx| t.restart_blink(window, cx)),
            cx.on_focus_out(&focus, window, |t, _, window, cx| {
                t.finish_composition(window, cx);
                t.blink = None;
                t.blink_on = true;
                t.selecting = false;
                cx.emit(TextBoxEvent::Left);
                cx.notify();
            }),
            cx.observe_window_activation(window, |t, window, cx| t.restart_blink(window, cx)),
        ];
        TextBox {
            editor: Editor::new(clean_path),
            focus,
            label: SharedString::default(),
            placeholder: SharedString::default(),
            enabled: true,
            scroll: px(0.),
            line: None,
            bounds: None,
            selecting: false,
            blink_on: true,
            blink: None,
            _subs,
        }
    }

    /// What the owner sets each frame: the accessible name, the hint and whether it can be used.
    pub fn configure(&mut self, label: SharedString, placeholder: SharedString, enabled: bool) {
        self.label = label;
        self.placeholder = placeholder;
        self.enabled = enabled;
    }

    pub fn text(&self) -> &str {
        self.editor.text()
    }

    /// The text set from outside: not a user edit, so nothing is emitted.
    pub fn set_text(&mut self, text: &str, window: &Window, cx: &mut Context<Self>) {
        if self.editor.text() != text {
            self.reset_text(text, window, cx);
        }
    }

    /// `set_text` that forgets what could be undone also when the text is the same: for a box that now stands
    /// for something else.
    pub fn reset_text(&mut self, text: &str, window: &Window, cx: &mut Context<Self>) {
        self.editor.set_text(text);
        self.scroll = px(0.);
        window.notify_text_input_changed(&self.focus);
        cx.notify();
    }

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

    /// The selection or cursor moved.
    fn moved(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        window.notify_text_selection_changed(&self.focus);
        window.invalidate_character_coordinates();
        self.restart_blink(window, cx);
    }

    /// An edit was made (`changed`: the text is not the one it was).
    fn edited(&mut self, changed: bool, window: &mut Window, cx: &mut Context<Self>) {
        window.notify_text_input_changed(&self.focus);
        window.invalidate_character_coordinates();
        self.restart_blink(window, cx);
        if changed {
            cx.emit(TextBoxEvent::Changed);
        }
    }

    /// An IME composition still in progress is kept as it is when the box is left or clicked.
    fn finish_composition(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.editor.marked().is_some() {
            let before = self.editor.text().to_string();
            self.editor.unmark();
            let changed = self.editor.text() != before;
            self.edited(changed, window, cx);
        }
    }

    fn index_at(&self, position: Point<Pixels>) -> usize {
        let (Some(bounds), Some(line)) = (self.bounds.as_ref(), self.line.as_ref()) else { return self.editor.cursor() };
        if self.editor.text().is_empty() {
            return 0;
        }
        if line.text != self.editor.text() {
            return self.editor.cursor();
        }
        line.closest_index_for_x(position.x - bounds.left() + self.scroll).min(self.editor.text().len())
    }

    fn mouse_down(&mut self, e: &MouseDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        if !self.enabled {
            return;
        }
        set_keyboard(false, cx);
        self.finish_composition(window, cx);
        window.focus(&self.focus, cx);
        let i = self.index_at(e.position);
        match e.click_count {
            0 | 1 => {
                if e.modifiers.shift {
                    self.editor.select_to(i);
                } else {
                    self.editor.move_to(i);
                }
                self.selecting = true;
            }
            2 => {
                let r = self.editor.word_at(i);
                self.editor.select_range(r);
            }
            _ => self.editor.select_all(),
        }
        self.moved(window, cx);
    }

    fn drag_to(&mut self, position: Point<Pixels>, window: &mut Window, cx: &mut Context<Self>) {
        let i = self.index_at(position);
        self.editor.select_to(i);
        self.moved(window, cx);
    }

    fn mouse_up(&mut self, cx: &mut Context<Self>) {
        if self.selecting {
            self.selecting = false;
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

impl EntityInputHandler for TextBox {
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
        let before = self.editor.text().to_string();
        self.editor.unmark();
        let changed = self.editor.text() != before;
        self.edited(changed, window, cx);
    }

    fn replace_text_in_range(&mut self, range_utf16: Option<Range<usize>>, new_text: &str, window: &mut Window, cx: &mut Context<Self>) {
        if self.enabled {
            // compared with the text as it was, not with what Editor::replace compares with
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

    fn bounds_for_range(&mut self, range_utf16: Range<usize>, bounds: Bounds<Pixels>, window: &mut Window, _: &mut Context<Self>) -> Option<Bounds<Pixels>> {
        if self.editor.text().is_empty() {
            // nothing to measure: the IME's window opens at the start of the box
            return Some(Bounds::new(point(bounds.left(), bounds.top()), size(px(0.), window.line_height())));
        }
        let line = self.line.as_ref()?;
        if line.text != self.editor.text() {
            return None;
        }
        let range = self.editor.range_from_utf16(&range_utf16);
        Some(Bounds::from_corners(
            point(bounds.left() + line.x_for_index(range.start) - self.scroll, bounds.top()),
            point(bounds.left() + line.x_for_index(range.end) - self.scroll, bounds.bottom()),
        ))
    }

    fn character_index_for_point(&mut self, point: Point<Pixels>, _: &mut Window, _: &mut Context<Self>) -> Option<usize> {
        let line_point = self.bounds?.localize(&point)?;
        let line = self.line.as_ref()?;
        if line.text != self.editor.text() {
            return None;
        }
        Some(self.editor.offset_to_utf16(line.closest_index_for_x(line_point.x + self.scroll)))
    }
}

/// The text, the selection and the cursor, drawn into the box's clip area.
struct TextElement {
    input: Entity<TextBox>,
}

struct Prepaint {
    line: Option<ShapedLine>,
    scroll: Pixels,
    selection: Option<PaintQuad>,
    cursor: Option<PaintQuad>,
}

impl Element for TextElement {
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
        style.size.height = window.line_height().into();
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
        let t = self.input.read(cx);
        let text = t.editor.text();
        let style = window.text_style();
        let focused = t.enabled && t.focus.is_focused(window);
        let line = (!text.is_empty()).then(|| {
            let run = TextRun {
                len: text.len(),
                font: style.font(),
                color: style.color,
                background_color: None,
                underline: None,
                strikethrough: None,
            };
            let runs: Vec<TextRun> = match t.editor.marked() {
                Some(m) => vec![
                    TextRun { len: m.start, ..run.clone() },
                    TextRun { len: m.end - m.start, underline: Some(UnderlineStyle { color: Some(run.color), thickness: px(1.), wavy: false }), ..run.clone() },
                    TextRun { len: text.len() - m.end, ..run },
                ]
                .into_iter()
                .filter(|r| r.len > 0)
                .collect(),
                None => vec![run],
            };
            let font_size = style.font_size.to_pixels(window.rem_size());
            window.text_system().shape_line(SharedString::from(text.to_string()), font_size, &runs, None)
        });
        let x = |i: usize| line.as_ref().map_or(px(0.), |l| l.x_for_index(i));
        let width = bounds.size.width;
        let line_w = line.as_ref().map_or(px(0.), |l| l.width);
        // an unfocused box shows the start; a focused one keeps its cursor in view, and a delete
        // or a wider window leaves no blank tail
        let mut scroll = if focused { t.scroll } else { px(0.) };
        if focused {
            let cursor_x = x(t.editor.cursor());
            if cursor_x - scroll > width - px(1.) {
                scroll = cursor_x - width + px(1.);
            }
            if cursor_x - scroll < px(0.) {
                scroll = cursor_x;
            }
        }
        scroll = scroll.clamp(px(0.), (line_w - width + px(2.)).max(px(0.)));

        let sel = t.editor.selection();
        let mut selection = None;
        let mut cursor = None;
        if focused {
            if sel.is_empty() {
                if t.blink_on {
                    cursor = Some(fill(
                        Bounds::new(point(bounds.left() + x(sel.start) - scroll, bounds.top()), size(px(1.), bounds.size.height)),
                        c.text,
                    ));
                }
            } else {
                let mut color = c.accent;
                color.a = 0.35;
                selection = Some(fill(
                    Bounds::from_corners(
                        point(bounds.left() + x(sel.start) - scroll, bounds.top()),
                        point(bounds.left() + x(sel.end) - scroll, bounds.bottom()),
                    ),
                    color,
                ));
            }
        }
        Prepaint { line, scroll, selection, cursor }
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&gpui::InspectorElementId>,
        bounds: Bounds<Pixels>,
        _: &mut (),
        prepaint: &mut Prepaint,
        window: &mut Window,
        cx: &mut App,
    ) {
        let (focus, enabled, selecting) = {
            let t = self.input.read(cx);
            (t.focus.clone(), t.enabled, t.selecting)
        };
        if enabled {
            window.handle_input(&focus, ElementInputHandler::new(bounds, self.input.clone()), cx);
        }
        if let Some(s) = prepaint.selection.take() {
            window.paint_quad(s);
        }
        if let Some(line) = prepaint.line.as_ref() {
            let origin = bounds.origin - point(prepaint.scroll, px(0.));
            line.paint(origin, window.line_height(), TextAlign::Left, None, window, cx).ok();
        }
        if let Some(q) = prepaint.cursor.take() {
            window.paint_quad(q);
        }
        if selecting {
            // a drag goes on outside the box: it follows the mouse until the button is up
            let input = self.input.clone();
            window.on_mouse_event(move |e: &MouseMoveEvent, phase, window, cx| {
                if phase == DispatchPhase::Bubble {
                    input.update(cx, |t, cx| {
                        // a move without the button down (its release came unseen) ends the drag
                        if e.pressed_button == Some(MouseButton::Left) {
                            t.drag_to(e.position, window, cx);
                        } else {
                            t.mouse_up(cx);
                        }
                    });
                }
            });
            let input = self.input.clone();
            window.on_mouse_event(move |e: &MouseUpEvent, phase, _, cx| {
                if phase == DispatchPhase::Bubble && e.button == MouseButton::Left {
                    input.update(cx, |t, cx| t.mouse_up(cx));
                }
            });
        }
        let (line, scroll) = (prepaint.line.take(), prepaint.scroll);
        if self.input.read(cx).scroll != scroll {
            window.invalidate_character_coordinates();
        }
        self.input.update(cx, |t, _| {
            t.line = line;
            t.bounds = Some(bounds);
            t.scroll = scroll;
        });
    }
}

impl Render for TextBox {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let c = theme::colors(cx);
        let enabled = self.enabled;
        let focused = enabled && self.focus.is_focused(window);
        if !enabled && self.focus.is_focused(window) {
            // a disabled control leaves the tab order: hand the focus on
            window.defer(cx, |window, cx| window.focus_next(cx));
        }
        let empty = self.editor.text().is_empty();
        let color = if enabled { c.text } else { c.disabled };
        let id = SharedString::from(format!("textbox-{}", cx.entity_id().as_u64()));

        div()
            .id(id)
            .relative()
            .flex_1()
            .min_w(px(80.))
            .h(px(theme::HEIGHT))
            .rounded(px(theme::RADIUS))
            .bg(c.edit)
            .role(Role::TextInput)
            .aria_label(self.label.clone())
            .aria_value(SharedString::from(self.editor.text().to_string()))
            .aria_placeholder(self.placeholder.clone())
            .when(enabled, |d| {
                d.key_context(CONTEXT)
                    .track_focus(&self.focus)
                    .cursor(CursorStyle::IBeam)
                    .on_action(cx.listener(|t, _: &Left, w, cx| t.go(w, cx, |e| e.left(false))))
                    .on_action(cx.listener(|t, _: &Right, w, cx| t.go(w, cx, |e| e.right(false))))
                    .on_action(cx.listener(|t, _: &SelectLeft, w, cx| t.go(w, cx, |e| e.left(true))))
                    .on_action(cx.listener(|t, _: &SelectRight, w, cx| t.go(w, cx, |e| e.right(true))))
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
                    .on_action(cx.listener(|t, _: &Undo, w, cx| t.change(w, cx, |e| e.undo())))
                    .on_action(cx.listener(|t, _: &Redo, w, cx| t.change(w, cx, |e| e.redo())))
                    .on_action(cx.listener(Self::copy))
                    .on_action(cx.listener(Self::cut))
                    .on_action(cx.listener(Self::paste))
                    .on_mouse_down(MouseButton::Left, cx.listener(Self::mouse_down))
                    .on_mouse_up(MouseButton::Left, cx.listener(|t, _, _, cx| t.mouse_up(cx)))
                    .on_mouse_up_out(MouseButton::Left, cx.listener(|t, _, _, cx| t.mouse_up(cx)))
            })
            .child(
                div()
                    .absolute()
                    .left(px(7.))
                    .right(px(7.))
                    .top_0()
                    .bottom_0()
                    .overflow_hidden()
                    .flex()
                    .items_center()
                    .text_color(color)
                    .child(TextElement { input: cx.entity() })
                    .when(empty, |d| {
                        d.child(
                            div()
                                .absolute()
                                .left_0()
                                .right_0()
                                .h_full()
                                .flex()
                                .items_center()
                                .text_color(if enabled { c.dim } else { c.disabled })
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .overflow_hidden()
                                        .whitespace_nowrap()
                                        .text_ellipsis()
                                        .child(self.placeholder.clone()),
                                ),
                        )
                    }),
            )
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
