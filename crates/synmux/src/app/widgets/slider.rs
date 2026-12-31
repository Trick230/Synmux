use std::cell::Cell;
use std::rc::Rc;

use gpui::{
    canvas, div, fill, point, prelude::*, px, size, App, Bounds, DispatchPhase, ElementId, IntoElement, KeyDownEvent, MouseButton,
    MouseDownEvent, MouseMoveEvent, MouseUpEvent, Pixels, Role, SharedString, Window,
};

use super::{keyboard, set_keyboard};
use crate::app::theme;

type OnChange = Rc<dyn Fn(i32, &mut Window, &mut App)>;

const WIDTH: f32 = 130.;
const THUMB: f32 = 12.;

/// A thin track (130x24) with a round thumb and a mark at 0: click or drag it, double-click for 0; the arrow keys step it
/// by 1 (10 with Shift) and Home sets 0.
#[derive(IntoElement)]
pub struct Slider {
    id: SharedString,
    label: SharedString,
    value: i32,
    min: i32,
    max: i32,
    enabled: bool,
    on_change: Option<OnChange>,
}

impl Slider {
    pub fn new(id: impl Into<SharedString>, label: impl Into<SharedString>, value: i32, min: i32, max: i32) -> Self {
        Slider { id: id.into(), label: label.into(), value, min, max, enabled: true, on_change: None }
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

/// Where the thumb's middle is for `value` on a track `width` wide.
fn place(value: i32, width: f32, min: i32, max: i32) -> f32 {
    THUMB / 2. + (value - min) as f32 / (max - min) as f32 * (width - THUMB)
}

/// The number at `x` pixels from the left of the track; the inverse of `place`.
fn number(x: f32, width: f32, min: i32, max: i32) -> i32 {
    let t = ((x - THUMB / 2.) / (width - THUMB).max(1.)).clamp(0., 1.);
    min + (t * (max - min) as f32).round() as i32
}

impl RenderOnce for Slider {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let c = theme::colors(cx);
        let Slider { id, label, value, min, max, enabled, on_change } = self;
        let eid = ElementId::from(id.clone());
        let focus = window.use_keyed_state(eid.clone(), cx, |_, cx| cx.focus_handle().tab_stop(true)).read(cx).clone();
        let ring = enabled && focus.is_focused(window) && keyboard(cx);
        let dragged = window.use_keyed_state(ElementId::from(SharedString::from(format!("{id}-drag"))), cx, |_, _| false);
        let dragging = enabled && *dragged.read(cx);
        if !enabled && focus.is_focused(window) {
            window.defer(cx, |window, cx| window.focus_next(cx));
        }
        let set = move |v: i32, window: &mut Window, cx: &mut App| {
            if let Some(f) = &on_change {
                f(v.clamp(min, max), window, cx);
            }
        };
        let (key_set, down_set, move_set) = (set.clone(), set.clone(), set);
        let rail = Rc::new(Cell::new(Bounds::<Pixels>::default()));
        let (laid, down_rail, move_rail) = (rail.clone(), rail.clone(), rail);
        let (down, up) = (dragged.clone(), dragged);

        let paint = canvas(
            move |b, _, _| laid.set(b),
            move |b, _, window, _| {
                let width = f32::from(b.size.width);
                let middle = b.size.height / 2.;
                let at = |v: i32| px(place(v, width, min, max));
                let bar = |from: Pixels, to: Pixels| Bounds::new(b.origin + point(from, middle - px(2.)), size(to - from, px(4.)));
                window.paint_quad(fill(bar(px(0.), b.size.width), c.track).corner_radii(px(2.)));
                let (zero, now) = (at(0.clamp(min, max)), at(value));
                let color = if enabled { c.accent } else { c.disabled };
                let (from, to) = if value < 0 { (now, zero) } else { (zero, now) };
                window.paint_quad(fill(bar(from, to), color));
                window.paint_quad(fill(Bounds::new(b.origin + point(zero - px(1.), middle - px(6.)), size(px(2.), px(12.))), c.mark));
                let thumb = Bounds::new(b.origin + point(now - px(THUMB / 2.), middle - px(THUMB / 2.)), size(px(THUMB), px(THUMB)));
                window.paint_quad(fill(thumb, color).corner_radii(px(THUMB / 2.)));
                if !dragging {
                    return;
                }
                // a drag goes on outside the track
                let (set, rail, done, up) = (move_set.clone(), move_rail.clone(), up.clone(), up.clone());
                window.on_mouse_event(move |e: &MouseMoveEvent, phase, window, cx| {
                    if phase != DispatchPhase::Bubble {
                        return;
                    }
                    if e.pressed_button == Some(MouseButton::Left) {
                        let b = rail.get();
                        set(number(f32::from(e.position.x - b.origin.x), f32::from(b.size.width), min, max), window, cx);
                    } else {
                        // the release came unseen
                        done.update(cx, |d, cx| {
                            *d = false;
                            cx.notify();
                        });
                    }
                });
                window.on_mouse_event(move |_: &MouseUpEvent, phase, _, cx| {
                    if phase == DispatchPhase::Bubble {
                        up.update(cx, |d, cx| {
                            *d = false;
                            cx.notify();
                        });
                    }
                });
            },
        )
        .size_full();

        div()
            .id(eid)
            .relative()
            .flex_none()
            .w(px(WIDTH))
            .h(px(24.))
            .rounded(px(theme::RADIUS))
            .role(Role::Slider)
            .aria_label(label)
            .aria_numeric_value(value as f64)
            .aria_min_numeric_value(min as f64)
            .aria_max_numeric_value(max as f64)
            .aria_numeric_value_step(1.)
            .when(enabled, |d| {
                d.track_focus(&focus)
                    .on_mouse_down(MouseButton::Left, move |e: &MouseDownEvent, window, cx| {
                        set_keyboard(false, cx);
                        if e.click_count >= 2 {
                            return down_set(0, window, cx);
                        }
                        let b = down_rail.get();
                        down.update(cx, |d, cx| {
                            *d = true;
                            cx.notify();
                        });
                        down_set(number(f32::from(e.position.x - b.origin.x), f32::from(b.size.width), min, max), window, cx);
                    })
                    .on_key_down(move |e: &KeyDownEvent, window, cx| {
                        let m = e.keystroke.modifiers;
                        if m.control || m.alt || m.platform {
                            return;
                        }
                        let step = if m.shift { 10 } else { 1 };
                        let v = match e.keystroke.key.as_str() {
                            "up" | "right" => value + step,
                            "down" | "left" => value - step,
                            "home" => 0,
                            _ => return,
                        };
                        set_keyboard(true, cx);
                        key_set(v, window, cx);
                        cx.stop_propagation();
                    })
            })
            .child(paint)
            .when(ring, |d| d.child(div().absolute().inset_0().rounded(px(theme::RADIUS)).border_2().border_color(c.accent)))
    }
}

#[cfg(test)]
mod tests {
    use super::{number, place};

    #[test]
    fn pixels_give_the_number_within_the_ends() {
        let n = |x| number(x, 130., -100, 100);
        assert_eq!((n(-50.), n(0.), n(6.), n(65.), n(124.), n(500.)), (-100, -100, -100, 0, 100, 100));
        for v in [-100, -37, 0, 1, 99, 100] {
            assert_eq!(n(place(v, 130., -100, 100)), v);
        }
    }
}
