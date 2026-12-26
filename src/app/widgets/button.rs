use std::rc::Rc;

use gpui::{div, prelude::*, px, AnyElement, App, Div, ElementId, FontWeight, IntoElement, KeyDownEvent, MouseButton, Role, SharedString, Stateful, Window};

use super::set_keyboard;
use crate::app::theme;

type OnClick = Rc<dyn Fn(&mut Window, &mut App)>;
type With = Box<dyn FnOnce(Stateful<Div>) -> Stateful<Div>>;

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

/// The one button style: 32px, flat and solid. One of a set of choices that is not the chosen one is
/// an outline instead.
/// Enter and Space press it.
#[derive(IntoElement)]
pub struct Btn {
    id: ElementId,
    text: SharedString,
    label: Option<SharedString>,
    enabled: bool,
    solid: bool,
    on_click: Option<OnClick>,
    min_width: Option<f32>,
    focus: Option<gpui::FocusHandle>,
}

impl Btn {
    pub fn new(id: impl Into<ElementId>, text: impl Into<SharedString>) -> Self {
        Btn { id: id.into(), text: text.into(), label: None, enabled: true, solid: true, on_click: None, min_width: None, focus: None }
    }

    /// What it is announced as, when the text says too little.
    pub fn label(mut self, label: impl Into<SharedString>) -> Self {
        self.label = Some(label.into());
        self
    }

    pub fn min_width(mut self, width: f32) -> Self {
        self.min_width = Some(width);
        self
    }

    pub fn enabled(mut self, enabled: bool) -> Self {
        self.enabled = enabled;
        self
    }

    /// The owner's handle, to give the button the focus.
    pub fn focus(mut self, focus: &gpui::FocusHandle) -> Self {
        self.focus = Some(focus.clone());
        self
    }

    pub fn solid(mut self, solid: bool) -> Self {
        self.solid = solid;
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
        let Btn { id, text, label, enabled, solid, on_click, min_width, focus } = self;
        let focus = focus_of(&id, focus, enabled, window, cx);
        let ring = enabled && focus.is_focused(window) && super::keyboard(cx);
        let press = move |window: &mut Window, cx: &mut App| {
            if let Some(f) = &on_click {
                f(window, cx);
            }
        };
        let click = press.clone();
        let (rest, hover, down) = if solid { (if enabled { c.accent } else { c.disabled }, c.accent_hover, c.accent_press) } else { (c.ctl, c.ctl_hover, c.ctl_press) };
        let fill = super::hover_fill(&id, enabled, "btn", hover, down, window, cx);
        div()
            .id(id)
            .group("btn")
            .relative()
            .flex_none()
            .h(px(theme::HEIGHT))
            .min_w(px(min_width.unwrap_or(90.)))
            .px(px(12.))
            .rounded(px(theme::RADIUS))
            .flex()
            .items_center()
            .justify_center()
            .bg(rest)
            .child(fill)
            .role(Role::Button)
            .aria_label(label.unwrap_or_else(|| text.clone()))
            .when(enabled, |d| {
                d.track_focus(&focus)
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
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(if solid {
                        c.on_accent
                    } else if !enabled {
                        c.disabled
                    } else {
                        c.text
                    })
                    .when(enabled && !solid, |d| d.group_active("btn", |s| s.text_color(c.dim)))
                    .child(text),
            )
            .child({
                let line = div().absolute().inset_0().rounded(px(theme::RADIUS));
                match (solid, ring) {
                    (true, true) => super::inner_ring(c),
                    (true, false) => line,
                    (false, true) => line.border(px(2.)).border_color(c.accent),
                    (false, false) => line.border(px(1.)).border_color(c.ctl_line),
                }
            })
    }
}

/// A small flat button (32x32) whose glyph is its child.
#[derive(IntoElement)]
pub struct IconButton {
    id: ElementId,
    label: SharedString,
    glyph: Option<AnyElement>,
    focus: Option<gpui::FocusHandle>,
    on_click: Option<OnClick>,
    width: f32,
    with: Option<With>,
    enabled: bool,
}

impl IconButton {
    pub fn new(id: impl Into<ElementId>, label: impl Into<SharedString>) -> Self {
        IconButton { id: id.into(), label: label.into(), glyph: None, focus: None, on_click: None, width: 32., with: None, enabled: true }
    }

    pub fn enabled(mut self, enabled: bool) -> Self {
        self.enabled = enabled;
        self
    }

    pub fn width(mut self, width: f32) -> Self {
        self.width = width;
        self
    }

    /// Other things the button does, such as being dragged.
    pub fn with(mut self, f: impl FnOnce(Stateful<Div>) -> Stateful<Div> + 'static) -> Self {
        self.with = Some(Box::new(f));
        self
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
        let IconButton { id, label, glyph, focus, on_click, width, with, enabled } = self;
        let focus = focus_of(&id, focus, enabled, window, cx);
        let ring = enabled && focus.is_focused(window) && super::keyboard(cx);
        let press = move |window: &mut Window, cx: &mut App| {
            if let Some(f) = &on_click {
                f(window, cx);
            }
        };
        let click = press.clone();
        let fill = super::hover_fill(&id, enabled, "icon-btn", c.ctl_hover, c.ctl_press, window, cx);
        div()
            .id(id)
            .group("icon-btn")
            .relative()
            .flex_none()
            .w(px(width))
            .h(px(theme::HEIGHT))
            .rounded(px(theme::RADIUS))
            .flex()
            .items_center()
            .justify_center()
            .role(Role::Button)
            .aria_label(label)
            .child(fill)
            .when(enabled, |d| {
                d.track_focus(&focus)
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
            .when(ring, |d| d.child(div().absolute().inset_0().rounded(px(theme::RADIUS)).border_2().border_color(c.accent)))
            .map(|d| match with {
                Some(f) => f(d),
                None => d,
            })
    }
}
