use std::cell::Cell;
use std::rc::Rc;

use gpui::{
    anchored, canvas, deferred, div, ease_out_quint, point, prelude::*, px, Anchor, Animation, AnimationExt, App, Bounds,
    Context, ElementId, FocusHandle, FontWeight, IntoElement, KeyDownEvent, LineCap, LineJoin, MouseButton, PathBuilder, PathStyle,
    Pixels, Rgba, Role, ScrollHandle, SharedString, StrokeOptions, Subscription, Window,
};

use super::{keyboard, set_keyboard};
use crate::app::theme;

const ROW: f32 = theme::HEIGHT;
/// How long a list takes to open.
const OPENING: std::time::Duration = std::time::Duration::from_millis(110);

type OnSelect = Rc<dyn Fn(usize, &mut Window, &mut App)>;

/// What a dropdown keeps between frames.
struct State {
    open: bool,
    hi: usize, // the highlighted item
    at: usize, // the choice when it opened
    n: usize,  // the number of items then
    of: Option<u64>, // what a menu acted on then
    scroll: ScrollHandle,
    control: Rc<Cell<Bounds<Pixels>>>, // where the control was painted, to anchor the list to
    focus: FocusHandle,
    _blur: Subscription,
}

impl State {
    fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let focus = cx.focus_handle().tab_stop(true);
        // Tab (or anything else) taking the focus away closes the list
        let _blur = cx.on_focus_out(&focus, window, |s, _, _, cx| s.close(cx));
        State { open: false, hi: 0, at: 0, n: 0, of: None, scroll: ScrollHandle::new(), control: Rc::default(), focus, _blur }
    }

    fn open(&mut self, index: usize, n: usize, of: Option<u64>, cx: &mut Context<Self>) {
        self.open = true;
        self.of = of;
        self.hi = index;
        self.at = index;
        self.n = n;
        self.scroll.set_offset(point(px(0.), px(0.)));
        self.scroll.scroll_to_item(index);
        cx.notify();
    }

    fn close(&mut self, cx: &mut Context<Self>) {
        if self.open {
            self.open = false;
            cx.notify();
        }
    }

    fn hover(&mut self, i: usize, cx: &mut Context<Self>) {
        if self.hi != i {
            self.hi = i;
            cx.notify();
        }
    }

    /// The keys move the highlight and scroll it into view.
    fn highlight(&mut self, i: usize, cx: &mut Context<Self>) {
        if self.hi != i {
            self.hi = i;
            self.scroll.scroll_to_item(i);
            cx.notify();
        }
    }
}

/// A closed box showing the choice; it opens a list below it (above when there is no room).
/// Enter, Space or Down open it; in the list Up, Down, Home, End move, Enter or Space choose,
/// Esc closes, and the wheel scrolls a list that does not fit.
#[derive(IntoElement)]
pub struct Dropdown {
    id: SharedString,
    label: SharedString,
    items: Vec<SharedString>,
    index: usize,
    width: f32,
    min_width: f32,
    stretch: bool,
    enabled: bool,
    on_select: Option<OnSelect>,
    menu: bool,
    bare: bool,
    of: Option<u64>,
    headings: Vec<(usize, SharedString)>,
}

impl Dropdown {
    pub fn new(id: impl Into<SharedString>, label: impl Into<SharedString>, items: Vec<SharedString>, index: usize) -> Self {
        Dropdown { id: id.into(), label: label.into(), items, index, width: 160., min_width: 40., stretch: false, enabled: true, on_select: None, menu: false, bare: false, of: None, headings: Vec::new() }
    }

    /// The same list under a button that always shows `caption`: no item is the chosen one.
    pub fn menu(id: impl Into<SharedString>, caption: impl Into<SharedString>, items: Vec<SharedString>) -> Self {
        Dropdown { menu: true, ..Dropdown::new(id, caption, items, 0) }
    }

    /// A narrow menu that shows only its chevron: the caption is what it is announced as.
    pub fn bare(mut self) -> Self {
        (self.bare, self.width, self.min_width) = (true, 28., 28.);
        self
    }

    /// What a menu's items act on: an open list closes when that changes.
    pub fn of(mut self, of: Option<u64>) -> Self {
        self.of = of;
        self
    }

    /// Names shown in the list above the items at these places. They are not items: nothing chooses them.
    pub fn headings(mut self, headings: Vec<(usize, SharedString)>) -> Self {
        self.headings = headings;
        self
    }

    pub fn width(mut self, width: f32) -> Self {
        self.width = width;
        self
    }

    /// A greyed-out one shows its choice but cannot be focused or opened.
    pub fn enabled(mut self, enabled: bool) -> Self {
        self.enabled = enabled;
        self
    }

    pub fn on_select(mut self, f: impl Fn(usize, &mut Window, &mut App) + 'static) -> Self {
        self.on_select = Some(Rc::new(f));
        self
    }
}

impl RenderOnce for Dropdown {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let c = theme::colors(cx);
        let Dropdown { id, label, items, index, width, min_width, stretch, enabled, on_select, menu, bare, of, headings } = self;
        let state = window.use_keyed_state(ElementId::from(id.clone()), cx, State::new);
        let (open, hi, at, count, was_of, focus, scroll, control) = {
            let s = state.read(cx);
            (s.open, s.hi, s.at, s.n, s.of, s.focus.clone(), s.scroll.clone(), s.control.clone())
        };
        let ring = enabled && focus.is_focused(window) && keyboard(cx);
        if !enabled {
            if open {
                state.update(cx, |s, cx| s.close(cx));
            }
            if focus.is_focused(window) {
                // a disabled control leaves the tab order: hand the focus on, or Tab goes dead
                window.defer(cx, |window, cx| window.focus_next(cx));
            }
        }
        let n = items.len();
        // the list changed under the highlight: Enter would choose another item
        let moved = at != index.min(n.saturating_sub(1)) || count != n || was_of != of;
        if open && moved {
            state.update(cx, |s, cx| s.close(cx));
        }
        let open = open && enabled && !moved;
        let shown = match (menu, bare) {
            (true, true) => SharedString::default(),
            (true, false) => label.clone(),
            _ => items.get(index).cloned().unwrap_or_default(),
        };
        // the menu is a button, and quiet like one
        let (rest, hover, down, ink, mark) = if menu {
            (c.ctl, c.ctl_hover, c.ctl_press, if enabled { c.text } else { c.disabled }, if enabled { c.dim } else { c.disabled })
        } else if enabled {
            (c.edit, c.ctl_hover, c.ctl_press, c.text, c.dim)
        } else {
            (c.edit, c.edit, c.edit, c.disabled, c.disabled)
        };

        let fill = super::hover_fill(&ElementId::from(id.clone()), enabled, "dd", hover, down, window, cx);

        let choose = {
            let state = state.clone();
            move |i: usize, window: &mut Window, cx: &mut App| {
                if let Some(f) = &on_select {
                    f(i, window, cx);
                }
                state.update(cx, |s, cx| s.close(cx));
            }
        };

        let chevron = canvas(
            |_, _, _| (),
            move |b, _, window, _| {
                let at = |x: f32, y: f32| b.origin + point(px(x), px(y));
                let mut path = PathBuilder::stroke(px(1.5)).with_style(PathStyle::Stroke(StrokeOptions {
                    line_width: 1.5,
                    line_cap: LineCap::Round,
                    line_join: LineJoin::Round,
                    ..StrokeOptions::default()
                }));
                path.move_to(at(1., 3.));
                path.line_to(at(5., 7.));
                path.line_to(at(9., 3.));
                if let Ok(path) = path.build() {
                    window.paint_path(path, mark);
                }
            },
        )
        .w(px(10.))
        .h(px(10.));

        let measure = {
            let control = control.clone();
            // where the control is, for the list to follow it; a move (the view scrolled) draws the list again
            canvas(
                move |b, window, _| {
                    if control.get() != b {
                        control.set(b);
                        if open {
                            window.request_animation_frame();
                        }
                    }
                },
                |_, _, _, _| (),
            )
            .absolute()
            .inset_0()
        };

        let mut root = div()
            .id(ElementId::from(id.clone()))
            .group("dd")
            .relative()
            .when(stretch, |d| d.flex_1())
            .when(!stretch, |d| d.w(px(width)).flex_shrink(1.))
            .min_w(px(min_width))
            .h(px(theme::HEIGHT))
            .rounded(px(theme::RADIUS))
            .flex()
            .flex_row()
            .items_center()
            .gap(px(6.))
            .px(px(if bare { 0. } else if menu { 12. } else { 8. }))
            .when(menu, |d| d.justify_center())
            .bg(rest)
            .role(Role::ComboBox)
            .aria_label(label)
            .aria_value(shown.clone())
            .aria_expanded(open)
            .child(fill)
            .child(measure)
            .when(!bare, |d| {
                d.child(
                    div()
                        .id("dd-text")
                        .when(!menu, |d| d.flex_1().min_w(px(20.)))
                        .when(menu, |d| d.min_w(px(0.)).font_weight(FontWeight::SEMIBOLD))
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .text_ellipsis()
                        .text_color(ink)
                        .when(menu && enabled, |d| d.group_active("dd", |s| s.text_color(c.dim)))
                        .child(shown),
                )
            })
            .child(chevron)
            // the border, drawn over the content: 2px accent with the keyboard focus
            .child(
                div()
                    .absolute()
                    .inset_0()
                    .rounded(px(theme::RADIUS))
                    .border(px(if ring { 2. } else { 1. }))
                    .border_color(if ring { c.accent } else if menu { c.ctl_line } else { c.edit_line }),
            );
        if enabled {
            root = root.track_focus(&focus);
        }
        let (st, choose_key) = (state.clone(), choose.clone());
        if enabled {
            root = root
                .on_mouse_down(MouseButton::Left, |_, _, cx| set_keyboard(false, cx))
                .on_click({
                    let st = st.clone();
                    move |e, _, cx| {
                        // Enter and Space are handled on key down; gpui also clicks on their release
                        if e.is_keyboard() {
                            return;
                        }
                        st.update(cx, |s, cx| if s.open { s.close(cx) } else { s.open(index.min(n.saturating_sub(1)), n, of, cx) });
                    }
                })
                .on_key_down(move |e: &KeyDownEvent, window, cx| {
                    set_keyboard(true, cx);
                    let key = e.keystroke.key.as_str();
                    let (open, hi) = {
                        let s = st.read(cx);
                        (s.open, s.hi)
                    };
                    let last = n.saturating_sub(1);
                    if !open {
                        if matches!(key, "enter" | "space" | "down") && n > 0 {
                            st.update(cx, |s, cx| s.open(index.min(last), n, of, cx));
                            cx.stop_propagation();
                        }
                        return;
                    }
                    match key {
                        "down" => st.update(cx, |s, cx| s.highlight((hi + 1).min(last), cx)),
                        "up" => st.update(cx, |s, cx| s.highlight(hi.saturating_sub(1), cx)),
                        "home" => st.update(cx, |s, cx| s.highlight(0, cx)),
                        "end" => st.update(cx, |s, cx| s.highlight(last, cx)),
                        "enter" | "space" => choose_key(hi.min(last), window, cx),
                        "escape" => st.update(cx, |s, cx| s.close(cx)),
                        _ => return,
                    }
                    cx.stop_propagation();
                });
        }

        if open {
            let b = control.get();
            let margin = crate::app::frame::insets(window);
            let win_h = window.viewport_size().height - margin.bottom;
            let want = px((n + headings.len()) as f32 * ROW + 8. + 2.); // the rows, their padding and the border
            let room_below = win_h - b.bottom() - px(8.);
            let room_above = b.top() - margin.top - px(8.);
            let up = want > room_below && room_above > room_below;
            let pop_h = want.min(if up { room_above } else { room_below }).max(px(ROW + 8.));
            // the usual Linux fonts are wider
            let pop_w = b.size.width.max(px(if cfg!(windows) { 160. } else { 184. }));
            let (anchor, corner, dy) = if up {
                (Anchor::BottomLeft, Anchor::TopLeft, -2.)
            } else {
                (Anchor::TopLeft, Anchor::BottomLeft, 2.)
            };
            let st = state.clone();
            let rows = items.iter().enumerate().map(|(i, text)| {
                let (hover, click) = (state.clone(), choose.clone());
                let row = div()
                    .id(ElementId::from(SharedString::from(format!("{id}-item-{i}"))))
                    .relative()
                    .flex_none()
                    .h(px(ROW))
                    // without the list's border: the text is under the control's, the tick under its chevron
                    .px(px(if menu { 11. } else { 7. }))
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .whitespace_nowrap()
                    .text_color(c.text)
                    .when(hi == i, |d| d.bg(c.pick))
                    .role(Role::ListItem)
                    .aria_label(text.clone())
                    .aria_selected(!menu && index == i)
                    .aria_position_in_set(i + 1)
                    .aria_size_of_set(n)
                    .on_mouse_down(MouseButton::Left, |_, _, cx| set_keyboard(false, cx))
                    .on_mouse_move(move |_, _, cx| hover.update(cx, |s, cx| s.hover(i, cx)))
                    .on_click(move |e, window, cx| {
                        if !e.is_keyboard() {
                            click(i, window, cx);
                        }
                    })
                    .child(div().flex_1().min_w(px(0.)).overflow_hidden().text_ellipsis().child(text.clone()))
                    .when(!menu, |d| d.child(div().flex_none().w(px(10.)).h(px(10.)).when(index == i, |d| d.child(tick(c.text)))));
                // in one child with its first item: scrolling to the item shows the heading too
                match headings.iter().find(|h| h.0 == i) {
                    Some((_, name)) => {
                        let head = div().flex_none().h(px(ROW)).px(px(if menu { 11. } else { 7. })).flex().items_center().text_color(c.dim);
                        div().flex_none().flex().flex_col().child(head.child(name.clone())).child(row).into_any_element()
                    }
                    None => row.into_any_element(),
                }
            });
            let list = div()
                .id(ElementId::from(SharedString::from(format!("{id}-list"))))
                .w(pop_w)
                .h(pop_h)
                .bg(c.popup)
                .rounded(px(theme::RADIUS))
                .border_1()
                .border_color(c.ctl_line)
                .occlude()
                // the wheel over the list never moves the view behind it, even at the list's end
                .on_scroll(|_, _, cx| cx.stop_propagation())
                .role(Role::ListBox)
                .on_mouse_down_out(move |e, _, cx| {
                    // a press on the control itself is its own click's business (it closes the list)
                    if !control.get().contains(&e.position) {
                        st.update(cx, |s, cx| s.close(cx));
                    }
                })
                .child(
                    div()
                        .id(ElementId::from(SharedString::from(format!("{id}-scroll"))))
                        .size_full()
                        .py(px(4.))
                        .flex()
                        .flex_col()
                        .overflow_y_scroll()
                        .track_scroll(&scroll)
                        .children(rows),
                )
                // it opens with a short fade and slide away from the control, and closes at once
                .with_animation("open", Animation::new(OPENING).with_easing(ease_out_quint()), move |d, t| {
                    d.opacity(t.clamp(0., 1.)).top(px((1. - t) * if up { 6. } else { -6. }))
                });
            // an open list never passes the visible window's right edge
            let over = b.left() + pop_w - (window.viewport_size().width - margin.right);
            let dx = if over > px(0.) { -(over + px(8.)) } else { px(0.) };
            root = root.child(
                deferred(anchored().anchor(anchor).attach(b, corner).offset(point(dx, px(dy))).snap_to_window_with_margin(px(8.)).child(list))
                    .priority(1),
            );
        }
        root
    }
}

/// The mark of the chosen item.
fn tick(color: Rgba) -> impl IntoElement {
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
            path.move_to(at(1., 5.5));
            path.line_to(at(4., 8.5));
            path.line_to(at(9., 2.));
            if let Ok(path) = path.build() {
                window.paint_path(path, color);
            }
        },
    )
    .size_full()
}
