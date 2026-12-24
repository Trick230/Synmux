use std::rc::Rc;

use gpui::{
    div, prelude::*, px, relative, AnimationExt, App, ElementId, FontWeight, IntoElement, KeyDownEvent,
    MouseButton, Role, SharedString, SpringAnimation, Window,
};

use super::set_keyboard;
use crate::app::theme;

type OnChange = Rc<dyn Fn(usize, &mut Window, &mut App)>;

/// A row of captions over a line, one of them chosen; one focus stop: left and right pick.
#[derive(IntoElement)]
pub struct Tabs {
    id: SharedString,
    label: SharedString,
    items: Vec<SharedString>,
    index: usize,
    on_change: Option<OnChange>,
}

impl Tabs {
    pub fn new(id: impl Into<SharedString>, label: impl Into<SharedString>, items: Vec<SharedString>, index: usize) -> Self {
        Tabs { id: id.into(), label: label.into(), items, index, on_change: None }
    }

    pub fn on_change(mut self, f: impl Fn(usize, &mut Window, &mut App) + 'static) -> Self {
        self.on_change = Some(Rc::new(f));
        self
    }
}

impl RenderOnce for Tabs {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let c = theme::colors(cx);
        let Tabs { id, label, items, index, on_change } = self;
        let eid = ElementId::from(id.clone());
        let focus = window.use_keyed_state(eid.clone(), cx, |_, cx| cx.focus_handle().tab_stop(true)).read(cx).clone();
        let focused = focus.is_focused(window) && super::keyboard(cx);
        let pick = move |i: usize, window: &mut Window, cx: &mut App| {
            if let Some(f) = &on_change {
                f(i, window, cx);
            }
        };
        let key_pick = pick.clone();
        let last = items.len().saturating_sub(1);

        let tabs: Vec<_> = items
            .into_iter()
            .enumerate()
            .map(|(i, text)| {
                let selected = index == i;
                let group = SharedString::from(format!("{id}-{i}"));
                let click = pick.clone();
                let focus = focus.clone();
                div()
                    .id(ElementId::from(group.clone()))
                    .group(group.clone())
                    .relative()
                    .flex_none()
                    .h_full()
                    .flex()
                    .items_center()
                    .role(Role::Tab)
                    .aria_label(text.clone())
                    .aria_selected(selected)
                    .on_mouse_down(MouseButton::Left, |_, _, cx| set_keyboard(false, cx))
                    .on_click(move |_, window, cx| {
                        click(i, window, cx);
                        window.focus(&focus, cx);
                    })
                    .child(
                        div()
                            .whitespace_nowrap()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(if selected { c.text } else { c.dim })
                            .when(!selected, |d| d.group_hover(group, |s| s.text_color(c.text)))
                            .child(text),
                    )
                    // the chosen one's line grows from its middle
                    .child(div().absolute().bottom_0().h(px(2.)).bg(c.accent).with_spring(
                        "line",
                        SpringAnimation::new(super::QUICK).to(selected),
                        |d, p| {
                            let w = p.0.clamp(0., 1.);
                            d.left(relative((1. - w) / 2.)).w(relative(w))
                        },
                    ))
                    .when(focused && selected, |d| {
                        d.child(div().absolute().top(px(4.)).bottom(px(4.)).left(px(-4.)).right(px(-4.)).rounded(px(3.)).border_1().border_color(c.text))
                    })
            })
            .collect();

        div()
            .id(eid)
            .relative()
            .flex()
            .flex_row()
            .flex_none()
            .gap(px(20.))
            .h(px(34.))
            .role(Role::TabList)
            .aria_label(label)
            .track_focus(&focus)
            .on_key_down(move |e: &KeyDownEvent, window, cx| {
                set_keyboard(true, cx);
                match e.keystroke.key.as_str() {
                    "left" => key_pick(index.saturating_sub(1), window, cx),
                    "right" => key_pick((index + 1).min(last), window, cx),
                    _ => return,
                }
                cx.stop_propagation();
            })
            // under the tabs, so that the chosen one's line covers it
            .child(div().absolute().left_0().right_0().bottom_0().h(px(1.)).bg(c.panel_line))
            .children(tabs)
    }
}
