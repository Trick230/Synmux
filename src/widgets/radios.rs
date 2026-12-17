use std::rc::Rc;

use gpui::{div, prelude::*, px, App, ElementId, IntoElement, KeyDownEvent, MouseButton, Role, SharedString, Window};

use super::set_keyboard;
use crate::theme;

type OnChange = Rc<dyn Fn(i32, &mut Window, &mut App)>;

/// Two round choices side by side, one focus stop: the arrows pick. `reversed`: the first item
/// stands for index 1.
#[derive(IntoElement)]
pub struct Radios {
    id: SharedString,
    label: SharedString,
    items: [SharedString; 2],
    index: i32,
    reversed: bool,
    enabled: bool,
    on_change: Option<OnChange>,
}

impl Radios {
    pub fn new(
        id: impl Into<SharedString>,
        label: impl Into<SharedString>,
        left: impl Into<SharedString>,
        right: impl Into<SharedString>,
        index: i32,
    ) -> Self {
        Radios { id: id.into(), label: label.into(), items: [left.into(), right.into()], index, reversed: false, enabled: true, on_change: None }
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

impl RenderOnce for Radios {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let c = theme::colors(cx);
        let Radios { id, label, items, index, reversed, enabled, on_change } = self;
        let eid = ElementId::from(id.clone());
        let focus = window.use_keyed_state(eid.clone(), cx, |_, cx| cx.focus_handle().tab_stop(true)).read(cx).clone();
        let focused = enabled && focus.is_focused(window) && super::keyboard(cx);
        if !enabled && focus.is_focused(window) {
            window.defer(cx, |window, cx| window.focus_next(cx));
        }
        let val = move |i: i32| if reversed { 1 - i } else { i };
        let pick = move |v: i32, window: &mut Window, cx: &mut App| {
            if let Some(f) = &on_change {
                f(v, window, cx);
            }
        };
        let key_pick = pick.clone();

        let item = |i: usize, text: SharedString| {
            let selected = index == val(i as i32);
            let group = SharedString::from(format!("{id}-{i}"));
            let dot = div()
                .id(ElementId::from(SharedString::from(format!("{group}-dot"))))
                .size(px(16.))
                .rounded_full()
                .flex()
                .items_center()
                .justify_center()
                .when(selected, |d| {
                    d.bg(if enabled { c.accent } else { c.disabled })
                        .when(enabled, |d| {
                            d.group_hover(group.clone(), |s| s.bg(c.accent_hover)).group_active(group.clone(), |s| s.bg(c.accent_press))
                        })
                        .child(div().size(px(6.)).rounded_full().bg(c.on_accent))
                })
                .when(!selected, |d| {
                    d.bg(c.edit).border_1().border_color(if enabled { c.mark } else { c.disabled }).when(enabled, |d| {
                        d.group_hover(group.clone(), |s| s.bg(c.ctl_hover)).group_active(group.clone(), |s| s.bg(c.ctl_press))
                    })
                });
            let click = pick.clone();
            let focus = focus.clone();
            div()
                .id(ElementId::from(group.clone()))
                .group(group)
                .relative()
                .flex_none()
                .h(px(20.))
                .flex()
                .items_center()
                .role(Role::Tab)
                .aria_label(text.clone())
                .aria_selected(selected)
                .when(enabled, |d| {
                    d.on_mouse_down(MouseButton::Left, |_, _, cx| set_keyboard(false, cx)).on_click(move |_, window, cx| {
                        click(val(i as i32), window, cx);
                        window.focus(&focus, cx);
                    })
                })
                .child(div().w(px(24.)).h_full().pl(px(2.)).flex().items_center().child(dot))
                .child(div().whitespace_nowrap().text_color(if enabled { c.text } else { c.disabled }).child(text))
                .when(focused && selected, |d| d.child(div().absolute().inset_0().rounded(px(3.)).border_1().border_color(c.text)))
        };

        div()
            .id(ElementId::from(id.clone()))
            .flex()
            .flex_row()
            .flex_none()
            .gap(px(16.))
            .h(px(20.))
            .role(Role::TabList)
            .aria_label(label)
            .when(enabled, |d| {
                d.track_focus(&focus).on_key_down(move |e: &KeyDownEvent, window, cx| {
                    set_keyboard(true, cx);
                    match e.keystroke.key.as_str() {
                        "left" | "up" => key_pick(val(0), window, cx),
                        "right" | "down" => key_pick(val(1), window, cx),
                        _ => return,
                    }
                    cx.stop_propagation();
                })
            })
            .child(item(0, items[0].clone()))
            .child(item(1, items[1].clone()))
    }
}
