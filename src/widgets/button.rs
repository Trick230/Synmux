use std::rc::Rc;

use gpui::{div, prelude::*, px, AnyElement, App, ElementId, IntoElement, KeyDownEvent, MouseButton, Role, SharedString, Window};

use super::set_keyboard;
use crate::theme;

type OnClick = Rc<dyn Fn(&mut Window, &mut App)>;

/// The control's focus handle, kept between frames; a disabled control hands the focus on.
fn focus_of(id: &ElementId, own: Option<gpui::FocusHandle>, enabled: bool, window: &mut Window, cx: &mut App) -> gpui::FocusHandle {
    let focus = match own {
        Some(f) => f,
        None => window.use_keyed_state(id.clone(), cx, |_, cx| cx.focus_handle().tab_stop(true)).read(cx).clone(),
    };
    if !enabled && focus.is_focused(window) {
        window.defer(cx, |window, cx| window.focus_next(cx));
    }
    focus
}

/// The one button style: 30px, flat. The primary one is the solid accent, the other has a border.
/// Enter and Space press it.
#[derive(IntoElement)]
pub struct Btn {
    id: ElementId,
    text: SharedString,
    enabled: bool,
    primary: bool,
    on_click: Option<OnClick>,
    min_width: Option<f32>,
}

impl Btn {
    pub fn new(id: impl Into<ElementId>, text: impl Into<SharedString>) -> Self {
        Btn { id: id.into(), text: text.into(), enabled: true, primary: false, on_click: None, min_width: None }
    }

    pub fn min_width(mut self, width: f32) -> Self {
        self.min_width = Some(width);
        self
    }

    pub fn enabled(mut self, enabled: bool) -> Self {
        self.enabled = enabled;
        self
    }

    pub fn primary(mut self, primary: bool) -> Self {
        self.primary = primary;
        self
    }

    pub fn on_click(mut self, f: impl Fn(&mut Window, &mut App) + 'static) -> Self {
        self.on_click = Some(Rc::new(f));
        self
    }
}

impl RenderOnce for Btn {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let c = theme::colors(cx);
        let Btn { id, text, enabled, primary, on_click, min_width } = self;
        let focus = focus_of(&id, None, enabled, window, cx);
        let ring = enabled && focus.is_focused(window) && super::keyboard(cx);
        let press = move |window: &mut Window, cx: &mut App| {
            if let Some(f) = &on_click {
                f(window, cx);
            }
        };
        let click = press.clone();
        let (rest, hover, down) = if primary { (c.accent, c.accent_hover, c.accent_press) } else { (c.ctl, c.ctl_hover, c.ctl_press) };
        div()
            .id(id)
            .group("btn")
            .relative()
            .flex_none()
            .h(px(30.))
            .min_w(px(min_width.unwrap_or(if primary { 96. } else { 80. })))
            .px(px(12.))
            .rounded(px(4.))
            .flex()
            .items_center()
            .justify_center()
            .bg(rest)
            // a disabled primary one fades; the other greys its text
            .when(primary && !enabled, |d| d.opacity(0.5))
            .role(Role::Button)
            .aria_label(text.clone())
            .when(enabled, |d| {
                d.group_hover("btn", |s| s.bg(hover))
                    .group_active("btn", |s| s.bg(down))
                    .track_focus(&focus)
                    .on_mouse_down(MouseButton::Left, |_, _, cx| set_keyboard(false, cx))
                    // Enter and Space act on key down; gpui also clicks when they are released
                    .on_click(move |e, window, cx| {
                        if !e.is_keyboard() {
                            click(window, cx);
                        }
                    })
                    .on_key_down(move |e: &KeyDownEvent, window, cx| {
                        set_keyboard(true, cx);
                        if matches!(e.keystroke.key.as_str(), "enter" | "space") {
                            press(window, cx);
                            cx.stop_propagation();
                        }
                    })
            })
            .child(
                div()
                    .id("btn-text")
                    .whitespace_nowrap()
                    .text_color(if !enabled {
                        c.disabled
                    } else if primary {
                        c.on_accent
                    } else {
                        c.text
                    })
                    .when(enabled && !primary, |d| d.group_active("btn", |s| s.text_color(c.dim)))
                    .child(text),
            )
            .child({
                let line = div().absolute().inset_0().rounded(px(4.));
                if ring {
                    line.border(px(2.)).border_color(if primary { c.text } else { c.accent })
                } else if primary {
                    line
                } else {
                    line.border(px(1.)).border_color(c.ctl_line)
                }
            })
    }
}

/// A small flat button (28x30) whose glyph is its child.
#[derive(IntoElement)]
pub struct IconButton {
    id: ElementId,
    label: SharedString,
    glyph: Option<AnyElement>,
    focus: Option<gpui::FocusHandle>,
    on_click: Option<OnClick>,
}

impl IconButton {
    pub fn new(id: impl Into<ElementId>, label: impl Into<SharedString>) -> Self {
        IconButton { id: id.into(), label: label.into(), glyph: None, focus: None, on_click: None }
    }

    pub fn glyph(mut self, glyph: impl IntoElement) -> Self {
        self.glyph = Some(glyph.into_any_element());
        self
    }

    pub fn on_click(mut self, f: impl Fn(&mut Window, &mut App) + 'static) -> Self {
        self.on_click = Some(Rc::new(f));
        self
    }
}

impl RenderOnce for IconButton {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let c = theme::colors(cx);
        let IconButton { id, label, glyph, focus, on_click } = self;
        let enabled = true;
        let focus = focus_of(&id, focus, enabled, window, cx);
        let ring = enabled && focus.is_focused(window) && super::keyboard(cx);
        let press = move |window: &mut Window, cx: &mut App| {
            if let Some(f) = &on_click {
                f(window, cx);
            }
        };
        let click = press.clone();
        div()
            .id(id)
            .group("icon-btn")
            .relative()
            .flex_none()
            .w(px(28.))
            .h(px(30.))
            .rounded(px(4.))
            .flex()
            .items_center()
            .justify_center()
            .role(Role::Button)
            .aria_label(label)
            .when(enabled, |d| {
                d.group_hover("icon-btn", |s| s.bg(c.ctl_hover))
                    .group_active("icon-btn", |s| s.bg(c.ctl_press))
                    .track_focus(&focus)
                    .on_mouse_down(MouseButton::Left, |_, _, cx| set_keyboard(false, cx))
                    .on_click(move |e, window, cx| {
                        if !e.is_keyboard() {
                            click(window, cx);
                        }
                    })
                    .on_key_down(move |e: &KeyDownEvent, window, cx| {
                        set_keyboard(true, cx);
                        if matches!(e.keystroke.key.as_str(), "enter" | "space") {
                            press(window, cx);
                            cx.stop_propagation();
                        }
                    })
            })
            .children(glyph)
            .when(ring, |d| d.child(div().absolute().inset_0().rounded(px(4.)).border_2().border_color(c.accent)))
    }
}
