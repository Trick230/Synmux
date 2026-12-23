use std::rc::Rc;

use gpui::{
    canvas, div, point, prelude::*, px, App, ElementId, IntoElement, KeyDownEvent, LineCap, LineJoin, MouseButton, PathBuilder,
    PathStyle, Role, SharedString, StrokeOptions, Window,
};

use super::set_keyboard;
use crate::theme;

type OnChange = Rc<dyn Fn(i32, &mut Window, &mut App)>;

/// A number box (64x32) with a small arrow above and below: the arrows, the up/down keys and the
/// left/right keys step it.
#[derive(IntoElement)]
pub struct Stepper {
    id: SharedString,
    label: SharedString,
    value: i32,
    min: i32,
    max: i32,
    enabled: bool,
    on_change: Option<OnChange>,
}

impl Stepper {
    pub fn new(id: impl Into<SharedString>, label: impl Into<SharedString>, value: i32, min: i32, max: i32) -> Self {
        Stepper { id: id.into(), label: label.into(), value, min, max, enabled: true, on_change: None }
    }

    pub fn enabled(mut self, enabled: bool) -> Self {
        self.enabled = enabled;
        self
    }

    pub fn on_change(mut self, f: impl Fn(i32, &mut Window, &mut App) + 'static) -> Self {
        self.on_change = Some(Rc::new(f));
        self
    }
}

impl RenderOnce for Stepper {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let c = theme::colors(cx);
        let Stepper { id, label, value, min, max, enabled, on_change } = self;
        let eid = ElementId::from(id.clone());
        let focus = window.use_keyed_state(eid.clone(), cx, |_, cx| cx.focus_handle().tab_stop(true)).read(cx).clone();
        let ring = enabled && focus.is_focused(window) && super::keyboard(cx);
        if !enabled && focus.is_focused(window) {
            window.defer(cx, |window, cx| window.focus_next(cx));
        }
        let set = move |v: i32, window: &mut Window, cx: &mut App| {
            if let Some(f) = &on_change {
                f(v.clamp(min, max), window, cx);
            }
        };
        let key_set = set.clone();

        let arrow = |k: usize| {
            let up = k == 0;
            let usable = enabled && if up { value < max } else { value > min };
            let group = SharedString::from(format!("{id}-{k}"));
            let glyph = canvas(
                |_, _, _| (),
                move |b, _, window, _| {
                    let at = |x: f32, y: f32| b.origin + point(px(x), px(y));
                    let mut path = PathBuilder::stroke(px(1.3)).with_style(PathStyle::Stroke(StrokeOptions {
                        line_width: 1.3,
                        line_cap: LineCap::Round,
                        line_join: LineJoin::Round,
                        ..StrokeOptions::default()
                    }));
                    // the 8x5 chevron
                    if up {
                        path.move_to(at(1., 4.));
                        path.line_to(at(4., 1.));
                        path.line_to(at(7., 4.));
                    } else {
                        path.move_to(at(1., 1.));
                        path.line_to(at(4., 4.));
                        path.line_to(at(7., 1.));
                    }
                    if let Ok(path) = path.build() {
                        window.paint_path(path, if usable { c.text } else { c.disabled });
                    }
                },
            )
            .w(px(8.))
            .h(px(5.));
            let (set, focus) = (set.clone(), focus.clone());
            div()
                .id(ElementId::from(group.clone()))
                .group(group.clone())
                .absolute()
                .right(px(3.))
                .top(px(3. + k as f32 * 13.))
                .w(px(18.))
                .h(px(13.))
                .rounded(px(2.))
                .flex()
                .items_center()
                .justify_center()
                .role(Role::Button)
                .aria_label(if up { "+" } else { "\u{2212}" })
                .when(usable, |d| {
                    d.group_hover(group.clone(), |s| s.bg(c.ctl_hover))
                        .group_active(group, |s| s.bg(c.ctl_press))
                        .on_mouse_down(MouseButton::Left, |_, _, cx| set_keyboard(false, cx))
                        .on_click(move |_, window, cx| {
                            window.focus(&focus, cx);
                            set(if up { value + 1 } else { value - 1 }, window, cx);
                        })
                })
                .child(glyph)
        };

        div()
            .id(eid)
            .relative()
            .flex_none()
            .w(px(64.))
            .h(px(theme::HEIGHT))
            .rounded(px(theme::RADIUS))
            .bg(c.edit)
            .role(Role::SpinButton)
            .aria_label(label)
            .aria_numeric_value(value as f64)
            .aria_min_numeric_value(min as f64)
            .aria_max_numeric_value(max as f64)
            .aria_numeric_value_step(1.)
            .when(enabled, |d| {
                d.track_focus(&focus).on_key_down(move |e: &KeyDownEvent, window, cx| {
                    set_keyboard(true, cx);
                    match e.keystroke.key.as_str() {
                        "up" | "right" => key_set(value + 1, window, cx),
                        "down" | "left" => key_set(value - 1, window, cx),
                        _ => return,
                    }
                    cx.stop_propagation();
                })
            })
            .child(
                div()
                    .absolute()
                    .left(px(8.))
                    .w(px(34.))
                    .h_full()
                    .flex()
                    .items_center()
                    .text_color(if enabled { c.text } else { c.disabled })
                    .child(value.to_string()),
            )
            .child(arrow(0))
            .child(arrow(1))
            .child(
                div()
                    .absolute()
                    .inset_0()
                    .rounded(px(theme::RADIUS))
                    .border(px(if ring { 2. } else { 1. }))
                    .border_color(if ring { c.accent } else { c.edit_line }),
            )
    }
}
