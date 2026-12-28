// The title bar and the edges of a window that the system leaves to the program: Wayland desktops such as GNOME.
use gpui::{
    canvas, div, point, prelude::*, px, AnyElement, App, CursorStyle, Decorations, MouseButton, PathBuilder, Pixels, ResizeEdge, Rgba, Role, SharedString,
    Stateful, Div, Tiling, Window,
};

use super::theme;

pub const HEIGHT: f32 = 36.;
/// How far from the border the mouse takes hold of an edge.
const GRIP: f32 = 5.;

/// `content` as the whole window, inside a frame where the system draws none. The bar's X does `leave`, what the
/// window does when it is asked to close, and then closes it.
pub fn framed(window: &Window, cx: &App, title: impl Into<SharedString>, leave: impl Fn(&mut Window, &mut App) + 'static, content: impl IntoElement) -> AnyElement {
    let Decorations::Client { tiling } = window.window_decorations() else { return content.into_any_element() };
    let c = theme::colors(cx);
    let can = window.window_controls();
    // never focused: the shortcuts are the page's, and stop without its focus
    let button = |id: &'static str, label: &'static str, glyph: Glyph| {
        div()
            .id(id)
            .flex_none()
            .size(px(theme::HEIGHT))
            .rounded(px(theme::RADIUS))
            .flex()
            .items_center()
            .justify_center()
            .hover(|s| s.bg(c.ctl_hover))
            .active(|s| s.bg(c.ctl_press))
            .role(Role::Button)
            .aria_label(label)
            .child(mark(glyph, c.text))
    };
    let bar = div()
        .id("title-bar")
        .flex_none()
        .h(px(HEIGHT))
        .pl(px(16.))
        .pr(px(4.))
        .flex()
        .items_center()
        .bg(c.window)
        .text_color(c.dim)
        .text_size(px(13.))
        .child(
            div()
                .id("title")
                .flex_1()
                .h_full()
                .flex()
                .items_center()
                .on_mouse_down(MouseButton::Left, move |e, window, _| match e.click_count {
                    2 if can.maximize => window.zoom_window(),
                    _ => window.start_window_move(),
                })
                .when(can.window_menu, |d| d.on_mouse_down(MouseButton::Right, |e, window, _| window.show_window_menu(e.position)))
                .child(title.into()),
        )
        .when(can.minimize, |d| d.child(button("minimize", "Minimize", Glyph::Minimize).on_click(|_, window, _| window.minimize_window())))
        .when(can.maximize, |d| {
            let (label, glyph) = if window.is_maximized() { ("Restore", Glyph::Restore) } else { ("Maximize", Glyph::Maximize) };
            d.child(button("maximize", label, glyph).on_click(|_, window, _| window.zoom_window()))
        })
        .child(button("close", "Close", Glyph::Close).on_click(move |_, window, cx| {
            leave(window, cx);
            window.remove_window();
        }));
    div()
        .relative()
        .size_full()
        .flex()
        .flex_col()
        .bg(c.window)
        .child(bar)
        .child(div().flex_1().min_h(px(0.)).child(content))
        .when(!window.is_maximized() && !window.is_fullscreen(), |d| {
            d.child(div().absolute().inset_0().border_1().border_color(c.track)).children(edges(tiling).into_iter().map(grip))
        })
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

fn grip(edge: ResizeEdge) -> Stateful<Div> {
    use ResizeEdge::*;
    let (side, corner): (Pixels, Pixels) = (px(GRIP), px(GRIP * 2.));
    let d = div().id(("grip", edge as usize)).absolute().occlude();
    let d = match edge {
        Top => d.top_0().left_0().w_full().h(side),
        Bottom => d.bottom_0().left_0().w_full().h(side),
        Left => d.left_0().top_0().h_full().w(side),
        Right => d.right_0().top_0().h_full().w(side),
        TopLeft => d.top_0().left_0().size(corner),
        TopRight => d.top_0().right_0().size(corner),
        BottomLeft => d.bottom_0().left_0().size(corner),
        BottomRight => d.bottom_0().right_0().size(corner),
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

fn mark(glyph: Glyph, color: Rgba) -> impl IntoElement {
    let lines: &'static [&'static [(f32, f32)]] = match glyph {
        Glyph::Minimize => &[&[(1., 5.5), (10., 5.5)]],
        Glyph::Maximize => &[&[(1.5, 1.5), (9.5, 1.5), (9.5, 9.5), (1.5, 9.5), (1.5, 1.)]],
        Glyph::Restore => &[&[(1.5, 3.5), (7.5, 3.5), (7.5, 9.5), (1.5, 9.5), (1.5, 3.)], &[(3.5, 1.5), (9.5, 1.5), (9.5, 7.5)]],
        Glyph::Close => &[&[(1.5, 1.5), (9.5, 9.5)], &[(9.5, 1.5), (1.5, 9.5)]],
    };
    canvas(
        |_, _, _| (),
        move |b, _, window, _| {
            let mut path = PathBuilder::stroke(px(1.2));
            for line in lines {
                for (i, (x, y)) in line.iter().enumerate() {
                    let at = b.origin + point(px(*x), px(*y));
                    if i == 0 { path.move_to(at) } else { path.line_to(at) }
                }
            }
            if let Ok(path) = path.build() {
                window.paint_path(path, color);
            }
        },
    )
    .size(px(11.))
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
