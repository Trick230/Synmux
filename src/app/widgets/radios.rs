use std::rc::Rc;

use gpui::{
    div, prelude::*, px, AnimationExt, App, ElementId, FontWeight, IntoElement, KeyDownEvent,
    MouseButton, Role, SharedString, SpringAnimation, Window,
};

use super::set_keyboard;
use crate::app::theme;

type OnChange = Rc<dyn Fn(i32, &mut Window, &mut App)>;

/// A switch between two choices, the chosen one a step off the box; one focus stop: the arrows pick.
#[derive(IntoElement)]
pub struct Radios {
    id: SharedString,
    label: SharedString,
    items: [SharedString; 2],
    index: i32,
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
        Radios { id: id.into(), label: label.into(), items: [left.into(), right.into()], index, enabled: true, on_change: None }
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
        let Radios { id, label, items, index, enabled, on_change } = self;
        let eid = ElementId::from(id.clone());
        let focus = window.use_keyed_state(eid.clone(), cx, |_, cx| cx.focus_handle().tab_stop(true)).read(cx).clone();
        let focused = enabled && focus.is_focused(window) && super::keyboard(cx);
        if !enabled && focus.is_focused(window) {
            window.defer(cx, |window, cx| window.focus_next(cx));
        }
        let pick = move |v: i32, window: &mut Window, cx: &mut App| {
            if let Some(f) = &on_change {
                f(v, window, cx);
            }
        };
        let key_pick = pick.clone();

        let item = |i: usize, text: SharedString| {
            let selected = index == i as i32;
            let group = SharedString::from(format!("{id}-{i}"));
            let click = pick.clone();
            let focus = focus.clone();
            div()
                .id(ElementId::from(group.clone()))
                .group(group.clone())
                .relative()
                .flex_none()
                .h_full()
                .px(px(12.))
                .rounded(px(theme::RADIUS - 2.))
                .flex()
                .items_center()
                .whitespace_nowrap()
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(if !enabled {
                    c.disabled
                } else if selected {
                    c.text
                } else {
                    c.dim
                })
                // the fill fades from the old choice to the new one
                .child(
                    div()
                        .absolute()
                        .inset_0()
                        .rounded(px(theme::RADIUS - 2.))
                        .bg(c.pick)
                        .with_spring("chosen", SpringAnimation::new(super::QUICK).to(selected), |d, p| d.opacity(p.0.clamp(0., 1.))),
                )
                .when(!selected && enabled, |d| d.group_hover(group, |s| s.text_color(c.text)))
                .role(Role::Tab)
                .aria_label(text.clone())
                .aria_selected(selected)
                .when(enabled, |d| {
                    d.on_mouse_down(MouseButton::Left, |_, _, cx| set_keyboard(false, cx)).on_click(move |_, window, cx| {
                        click(i as i32, window, cx);
                        window.focus(&focus, cx);
                    })
                })
                .child(text)
                .when(focused && selected, |d| d.child(div().absolute().inset_0().rounded(px(theme::RADIUS - 2.)).border_2().border_color(c.accent)))
        };

        div()
            .id(ElementId::from(id.clone()))
            .relative()
            .flex()
            .flex_row()
            .flex_none()
            .h(px(theme::HEIGHT))
            .p(px(2.))
            .rounded(px(theme::RADIUS))
            .bg(c.pick)
            .role(Role::TabList)
            .aria_label(label)
            .when(enabled, |d| {
                d.track_focus(&focus).on_key_down(move |e: &KeyDownEvent, window, cx| {
                    set_keyboard(true, cx);
                    match e.keystroke.key.as_str() {
                        "left" | "up" => key_pick(0, window, cx),
                        "right" | "down" => key_pick(1, window, cx),
                        _ => return,
                    }
                    cx.stop_propagation();
                })
            })
            .child(item(0, items[0].clone()))
            .child(item(1, items[1].clone()))
            .child(div().absolute().inset_0().rounded(px(theme::RADIUS)).border_1().border_color(c.ctl_line))
    }
}
