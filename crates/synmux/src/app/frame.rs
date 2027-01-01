// The title bar and the edges of a window that the system leaves to the program: Wayland desktops such as GNOME.
use gpui::{
    div, hsla, prelude::*, px, size, svg, AnyElement, App, BoxShadow, CursorStyle, Decorations, Edges, FontWeight, MouseButton, MouseDownEvent,
    Pixels, ResizeEdge, Rgba, Role, SharedString, Size, Stateful, Div, Tiling, Window, WindowButton, WindowButtonLayout,
};

use super::desktop::{Click, Desktop};
use super::theme;

pub const HEIGHT: f32 = 46.;
/// How far from the border the mouse takes hold of an edge.
const GRIP: f32 = 5.;
/// The corners' radius.
const ROUND: f32 = 12.;
/// The transparent margin around the window, for its shadow.
const SHADOW: f32 = 16.;
/// A button's hit area, the circle in it, the space between buttons and at the bar's ends.
const HIT: f32 = 34.;
const CIRCLE: f32 = 24.;
const GAP: f32 = 3.;
const PAD: f32 = 6.;

/// The sides against the screen or another window; all of them when maximized or fullscreen.
fn tiling(window: &Window) -> Option<Tiling> {
    let Decorations::Client { tiling } = window.window_decorations() else { return None };
    Some(if window.is_maximized() || window.is_fullscreen() { Tiling::tiled() } else { tiling })
}

/// The margins around the visible window.
pub fn insets(window: &Window) -> Edges<Pixels> {
    let Some(t) = tiling(window) else { return Edges::default() };
    let m = |tiled: bool| if tiled { px(0.) } else { px(SHADOW) };
    Edges { top: m(t.top), right: m(t.right), bottom: m(t.bottom), left: m(t.left) }
}

fn round_top<E: Styled + FluentBuilder>(el: E, t: Tiling) -> E {
    el.when(!(t.top || t.left), |d| d.rounded_tl(px(ROUND))).when(!(t.top || t.right), |d| d.rounded_tr(px(ROUND)))
}

fn round_low<E: Styled + FluentBuilder>(el: E, t: Tiling) -> E {
    el.when(!(t.bottom || t.left), |d| d.rounded_bl(px(ROUND))).when(!(t.bottom || t.right), |d| d.rounded_br(px(ROUND)))
}

/// For a page's own background, which would poke out of the frame's bottom corners.
pub fn round_bottom<E: Styled + FluentBuilder>(el: E, window: &Window) -> E {
    match tiling(window) {
        Some(t) => round_low(el, t),
        None => el,
    }
}

/// For a new window: the margin is added to its size, and a changed button layout redraws it.
pub fn opening(window: &mut Window, content: Size<Pixels>) {
    window.observe_button_layout_changed(|window, _| window.refresh()).detach();
    if tiling(window).is_some() {
        window.set_client_inset(px(SHADOW));
        window.resize(size(content.width + px(SHADOW * 2.), content.height + px(SHADOW * 2.)));
    }
}

fn click(action: Click, e: &MouseDownEvent, window: &mut Window) {
    let can = window.window_controls();
    match action {
        Click::Maximize if can.maximize => window.zoom_window(),
        Click::Minimize if can.minimize => window.minimize_window(),
        Click::Menu if can.window_menu => {
            window.show_window_menu(e.position);
        }
        _ => {}
    }
}

/// `content` as the whole window, inside a frame where the system draws none. The bar's X does `leave`, what the
/// window does when it is asked to close, and then closes it unless `leave` refused.
pub fn framed(window: &mut Window, cx: &App, title: impl Into<SharedString>, leave: impl Fn(&mut Window, &mut App) -> bool + 'static, content: impl IntoElement) -> AnyElement {
    // also maximized or fullscreen: GPUI drops it on the tiled sides, and a zero would lose it on the way back
    if tiling(window).is_some() && window.client_inset() != Some(px(SHADOW)) {
        window.set_client_inset(px(SHADOW));
        // the compositor is told the visible part's size only on a resize
        window.resize(window.viewport_size());
    }
    let Some(t) = tiling(window) else { return content.into_any_element() };
    let c = theme::colors(cx);
    let can = window.window_controls();
    let desktop = cx.try_global::<Desktop>().cloned().unwrap_or_default();
    let fg = if window.is_window_active() { c.text } else { Rgba { a: 0.5, ..c.text } };
    let faint = |a: f32| Rgba { a, ..c.text };
    // never focused: the shortcuts are the page's, and stop without its focus
    let button = |id: &'static str, label: &'static str, glyph: Glyph| {
        div()
            .id(id)
            .group(id)
            .occlude()
            .flex_none()
            .size(px(HIT))
            .flex()
            .items_center()
            .justify_center()
            .role(Role::Button)
            .aria_label(label)
            .child(
                div()
                    .id("circle")
                    .size(px(CIRCLE))
                    .rounded_full()
                    .flex()
                    .items_center()
                    .justify_center()
                    .bg(faint(0.1))
                    .group_hover(id, |s| s.bg(faint(0.15)))
                    .group_active(id, |s| s.bg(faint(0.3)))
                    .child(mark(glyph, desktop.icons[glyph as usize].clone(), fg)),
            )
    };
    let layout = cx.button_layout().unwrap_or_else(WindowButtonLayout::linux_default);
    let shown = |side: [Option<WindowButton>; 3]| -> Vec<WindowButton> {
        side.into_iter()
            .flatten()
            .filter(|b| match b {
                WindowButton::Minimize => can.minimize,
                WindowButton::Maximize => can.maximize,
                WindowButton::Close => true,
            })
            .collect()
    };
    let (left, right) = (shown(layout.left), shown(layout.right));
    // the same width on both sides: the title is centred in the window, and never under a button
    let n = left.len().max(right.len()) as f32;
    let side = px(PAD + n * HIT + (n - 1.).max(0.) * GAP);
    let leave = std::rc::Rc::new(leave);
    let group = |buttons: Vec<WindowButton>| {
        div().flex_none().w(side).flex().items_center().gap(px(GAP)).children(buttons.into_iter().map(|b| match b {
            WindowButton::Minimize => button(b.id(), "Minimize", Glyph::Minimize).on_click(|_, window, _| window.minimize_window()),
            WindowButton::Maximize => {
                let (label, glyph) = if window.is_maximized() { ("Restore", Glyph::Restore) } else { ("Maximize", Glyph::Maximize) };
                button(b.id(), label, glyph).on_click(|_, window, _| window.zoom_window())
            }
            WindowButton::Close => {
                let leave = leave.clone();
                button(b.id(), "Close", Glyph::Close).on_click(move |_, window, cx| {
                    if leave(window, cx) {
                        window.remove_window();
                    }
                })
            }
        }))
    };
    let (family, points) = desktop.font();
    let text_size = points.map_or(13., |p| (p * 96. / 72.).clamp(11., 20.));
    let (double, middle, menu) = (desktop.double_click, desktop.middle_click, desktop.right_click);
    let bar = div()
        .id("title-bar")
        .flex_none()
        .h(px(HEIGHT))
        .flex()
        .items_center()
        .text_color(fg)
        .text_size(px(text_size))
        .font_weight(FontWeight::BOLD)
        .when_some(family, |d, f| d.font_family(f))
        .on_mouse_down(MouseButton::Left, move |e, window, _| match e.click_count {
            2 => click(double, e, window),
            _ => window.start_window_move(),
        })
        .on_mouse_down(MouseButton::Middle, move |e, window, _| click(middle, e, window))
        .on_mouse_down(MouseButton::Right, move |e, window, _| click(menu, e, window))
        .child(group(left).pl(px(PAD)))
        .child(
            div()
                .id("title")
                .flex_1()
                .min_w(px(0.))
                .px(px(PAD))
                .flex()
                .justify_center()
                .child(div().min_w(px(0.)).truncate().child(title.into())),
        )
        .child(group(right).justify_end().pr(px(PAD)));
    let free = !window.is_maximized() && !window.is_fullscreen();
    let margins = insets(window);
    let inner = div()
        .relative()
        .size_full()
        .flex()
        .flex_col()
        .bg(c.window)
        .map(|d| round_low(round_top(d, t), t))
        .when(free, |d| d.shadow(vec![BoxShadow::new(px(0.), px(2.), hsla(0., 0., 0., 0.35)).blur_radius(px(6.))]))
        .child(bar)
        .child(div().flex_1().min_h(px(0.)).child(content))
        .when(free, |d| d.child(round_low(round_top(div().absolute().inset_0().border_1().border_color(c.track), t), t)));
    div()
        .relative()
        .size_full()
        .pt(margins.top)
        .pr(margins.right)
        .pb(margins.bottom)
        .pl(margins.left)
        .child(inner)
        .when(free, |d| d.children(edges(t).into_iter().map(|edge| grip(edge, margins))))
        .into_any_element()
}

/// The edges and corners that can be dragged: not those against another window or the screen's side.
fn edges(t: Tiling) -> Vec<ResizeEdge> {
    use ResizeEdge::*;
    // the corners last: they are above the sides
    [
        (Top, !t.top),
        (Bottom, !t.bottom),
        (Left, !t.left),
        (Right, !t.right),
        (TopLeft, !t.top && !t.left),
        (TopRight, !t.top && !t.right),
        (BottomLeft, !t.bottom && !t.left),
        (BottomRight, !t.bottom && !t.right),
    ]
    .into_iter()
    .filter_map(|(edge, free)| free.then_some(edge))
    .collect()
}

/// At the visible edge, reaching into the margin around it.
fn grip(edge: ResizeEdge, m: Edges<Pixels>) -> Stateful<Div> {
    use ResizeEdge::*;
    let reach = |inset: Pixels| inset.min(px(GRIP));
    let at = |inset: Pixels| inset - reach(inset);
    let (top, right, bottom, left) = (at(m.top), at(m.right), at(m.bottom), at(m.left));
    let side = |inset: Pixels| reach(inset) + px(GRIP);
    let corner = |inset: Pixels| reach(inset) + px(GRIP * 2.);
    let d = div().id(("grip", edge as usize)).absolute().occlude();
    let d = match edge {
        Top => d.top(top).left(left).right(right).h(side(m.top)),
        Bottom => d.bottom(bottom).left(left).right(right).h(side(m.bottom)),
        Left => d.left(left).top(top).bottom(bottom).w(side(m.left)),
        Right => d.right(right).top(top).bottom(bottom).w(side(m.right)),
        TopLeft => d.top(top).left(left).w(corner(m.left)).h(corner(m.top)),
        TopRight => d.top(top).right(right).w(corner(m.right)).h(corner(m.top)),
        BottomLeft => d.bottom(bottom).left(left).w(corner(m.left)).h(corner(m.bottom)),
        BottomRight => d.bottom(bottom).right(right).w(corner(m.right)).h(corner(m.bottom)),
    };
    d.cursor(match edge {
        Top | Bottom => CursorStyle::ResizeUpDown,
        Left | Right => CursorStyle::ResizeLeftRight,
        TopLeft | BottomRight => CursorStyle::ResizeUpLeftDownRight,
        TopRight | BottomLeft => CursorStyle::ResizeUpRightDownLeft,
    })
    .on_mouse_down(MouseButton::Left, move |_, window, cx| {
        window.start_window_resize(edge);
        cx.stop_propagation();
    })
}

#[derive(Clone, Copy)]
enum Glyph {
    Minimize,
    Maximize,
    Restore,
    Close,
}

/// The icon theme's file, or else our own shape.
fn mark(glyph: Glyph, file: Option<SharedString>, color: Rgba) -> impl IntoElement {
    macro_rules! shape {
        ($d:literal) => {
            concat!(r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 16"><path fill-rule="evenodd" d=""#, $d, r#""/></svg>"#)
        };
    }
    let own = match glyph {
        Glyph::Minimize => shape!("M4 10h8v2H4z"),
        Glyph::Maximize => shape!("M4 4h8v8H4zM6 6v4h4V6z"),
        Glyph::Restore => shape!("M5 5h6v6H5zM7 7v2h2V7z"),
        Glyph::Close => shape!("M4 5.4L5.4 4L8 6.6L10.6 4L12 5.4L9.4 8L12 10.6L10.6 12L8 9.4L5.4 12L4 10.6L6.6 8z"),
    };
    let icon = svg().flex_none().size(px(16.)).text_color(color);
    match file {
        Some(file) => icon.external_path(file),
        None => icon.data(own.as_bytes()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_edge_against_the_screen_is_not_dragged() {
        assert_eq!(edges(Tiling::default()).len(), 8);
        // the left half of the screen
        let half = Tiling { top: true, left: true, bottom: true, right: false };
        assert_eq!(edges(half), [ResizeEdge::Right]);
        assert!(edges(Tiling::tiled()).is_empty());
    }
}
