use std::rc::Rc;

use gpui::{
    canvas, div, point, prelude::*, px, App, ElementId, IntoElement, KeyDownEvent, LineCap, LineJoin, MouseButton, PathBuilder,
    PathStyle, Role, SharedString, StrokeOptions, Window,
};

use super::set_keyboard;
use crate::app::theme;

type OnChange = Rc<dyn Fn(i32, &mut Window, &mut App)>;

/// A number box (64x32) with a small arrow above and below: the arrows, the up/down keys and the
/// left/right keys step it. Digits type a number, in force as soon as it is within the limits; Enter ends the
/// typing, Escape takes it back.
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

/// A number being typed.
struct Typed {
    text: String,
    before: i32,
    made: Option<i32>, // the number it gave; None: not drawn since the last key
}

/// The text after one more key; None: the key is not for typing.
fn typed(text: &str, key: &str, max: i32) -> Option<String> {
    let mut text = text.to_string();
    match key {
        "backspace" => {
            text.pop();
        }
        "delete" => text.clear(),
        _ if key.len() == 1 && key.as_bytes()[0].is_ascii_digit() => text.push_str(key),
        _ => return None,
    }
    // no leading zeros, nothing over the maximum
    Some(match text.parse::<i64>() {
        Ok(n) => n.min(max as i64).to_string(),
        Err(_) => text,
    })
}

impl RenderOnce for Stepper {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let c = theme::colors(cx);
        let Stepper { id, label, value, min, max, enabled, on_change } = self;
        let eid = ElementId::from(id.clone());
        let focus = window.use_keyed_state(eid.clone(), cx, |_, cx| cx.focus_handle().tab_stop(true)).read(cx).clone();
        let focused = enabled && focus.is_focused(window);
        let typing = window.use_keyed_state(ElementId::from(SharedString::from(format!("{id}-typed"))), cx, |_, _| None::<Typed>);
        if typing.read(cx).is_some() {
            // typing ends with the focus, and when something else changes the number
            typing.update(cx, |t, _| {
                t.take_if(|t| !focused || *t.made.get_or_insert(value) != value);
            });
        }
        let text = typing.read(cx).as_ref().map(|t| t.text.clone());
        let caret = text.is_some();
        let shown = text.unwrap_or_else(|| value.to_string());
        if !enabled && focus.is_focused(window) {
            window.defer(cx, |window, cx| window.focus_next(cx));
        }
        let set = move |v: i32, window: &mut Window, cx: &mut App| {
            if let Some(f) = &on_change {
                f(v.clamp(min, max), window, cx);
            }
        };
        let (key_set, key_typing) = (set.clone(), typing.clone());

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
            let (set, focus, typing) = (set.clone(), focus.clone(), typing.clone());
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
                            typing.update(cx, |t, _| *t = None);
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
                    let (key, m) = (e.keystroke.key.as_str(), e.keystroke.modifiers);
                    let end = |cx: &mut App| {
                        key_typing.update(cx, |t, cx| {
                            cx.notify();
                            t.take()
                        })
                    };
                    match key {
                        "up" | "right" | "down" | "left" => {
                            set_keyboard(true, cx);
                            end(cx);
                            key_set(if matches!(key, "up" | "right") { value + 1 } else { value - 1 }, window, cx);
                        }
                        "enter" => {
                            end(cx);
                        }
                        "escape" => {
                            let Some(t) = end(cx) else { return };
                            key_set(t.before, window, cx);
                        }
                        _ if m.control || m.alt || m.platform => return,
                        _ => {
                            // the first digit replaces the number, Backspace shortens it
                            let old = key_typing.read(cx).as_ref().map(|t| (t.text.clone(), t.before));
                            let (old, before) = old.unwrap_or_else(|| (if key == "backspace" { value.to_string() } else { String::new() }, value));
                            // on some layouts a digit is another key's character
                            let key = e.keystroke.key_char.as_deref().filter(|k| k.len() == 1 && k.as_bytes()[0].is_ascii_digit()).unwrap_or(key);
                            let Some(text) = typed(&old, key, max) else { return };
                            let number = text.parse::<i32>().ok().filter(|n| *n >= min);
                            key_typing.update(cx, |t, cx| {
                                *t = Some(Typed { text, before, made: None });
                                cx.notify();
                            });
                            if let Some(n) = number {
                                key_set(n, window, cx);
                            }
                        }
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
                    .child(shown)
                    .when(caret, |d| d.child(div().w(px(1.)).h(px(16.)).bg(c.text))),
            )
            .child(arrow(0))
            .child(arrow(1))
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
    use super::typed;

    #[test]
    fn digits_make_a_number_within_the_maximum() {
        let t = |text, key| typed(text, key, 2000);
        assert_eq!(t("", "2").as_deref(), Some("2"));
        assert_eq!(t("2", "4").as_deref(), Some("24"));
        assert_eq!(t("0", "8").as_deref(), Some("8"));
        assert_eq!(t("300", "0").as_deref(), Some("2000"));
        assert_eq!(t("24", "backspace").as_deref(), Some("2"));
        assert_eq!(t("2", "backspace").as_deref(), Some(""));
        assert_eq!(t("", "backspace").as_deref(), Some(""));
        assert_eq!((t("2", "a"), t("2", "tab"), t("2", "-")), (None, None, None));
    }
}
