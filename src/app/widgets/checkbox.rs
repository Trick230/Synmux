use std::rc::Rc;

use gpui::{
    canvas, div, point, prelude::*, px, AnimationExt, App, ElementId, IntoElement, KeyDownEvent, LineCap, LineJoin,
    MouseButton, PathBuilder, PathStyle, Role, SharedString, SpringAnimation, StrokeOptions, Toggled, Window,
};

use super::set_keyboard;
use crate::app::theme;

type OnChange = Rc<dyn Fn(bool, &mut Window, &mut App)>;

/// A box with a label; a click or Space toggles it. Greyed out, it ignores both.
#[derive(IntoElement)]
pub struct CheckBox {
    id: ElementId,
    label: SharedString,
    columns: Vec<(f32, SharedString)>,
    said: Option<SharedString>,
    checked: bool,
    enabled: bool,
    on_change: Option<OnChange>,
}

impl CheckBox {
    pub fn new(id: impl Into<ElementId>, label: impl Into<SharedString>, checked: bool) -> Self {
        CheckBox { id: id.into(), label: label.into(), columns: vec![], said: None, checked, enabled: true, on_change: None }
    }

    /// What it is announced as, when the label says too little.
    pub fn said(mut self, said: impl Into<SharedString>) -> Self {
        self.said = Some(said.into());
        self
    }

    pub fn enabled(mut self, enabled: bool) -> Self {
        self.enabled = enabled;
        self
    }

    /// Shows the label as columns, each with its least width, so that the boxes of a list line up.
    pub fn columns(mut self, columns: Vec<(f32, SharedString)>) -> Self {
        self.columns = columns;
        self
    }

    pub fn on_change(mut self, f: impl Fn(bool, &mut Window, &mut App) + 'static) -> Self {
        self.on_change = Some(Rc::new(f));
        self
    }
}

impl RenderOnce for CheckBox {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let c = theme::colors(cx);
        let CheckBox { id, label, columns, said, checked, enabled, on_change } = self;
        let focus = window.use_keyed_state(id.clone(), cx, |_, cx| cx.focus_handle().tab_stop(true)).read(cx).clone();
        let ring = enabled && focus.is_focused(window) && super::keyboard(cx);
        if !enabled && focus.is_focused(window) {
            // a disabled control leaves the tab order: hand the focus on, or Tab goes dead
            window.defer(cx, |window, cx| window.focus_next(cx));
        }
        let toggle = move |window: &mut Window, cx: &mut App| {
            if let Some(f) = &on_change {
                f(!checked, window, cx);
            }
        };
        let click = toggle.clone();

        let mark = div()
            .id("mark")
            .relative()
            .size(px(16.))
            .rounded(px(3.))
            .bg(c.edit)
            .when(enabled, |d| d.group_hover("cb", |s| s.bg(c.ctl_hover)).group_active("cb", |s| s.bg(c.ctl_press)));
        let tick = canvas(
            |_, _, _| (),
            move |b, _, window, _| {
                // the check mark: viewbox 12x10 drawn into 10x8 at (3, 4) of the box
                let at = |x: f32, y: f32| b.origin + point(px(3. + x * 10. / 12.), px(4. + y * 8. / 10.));
                let mut path = PathBuilder::stroke(px(1.8)).with_style(PathStyle::Stroke(StrokeOptions {
                    line_width: 1.8,
                    line_cap: LineCap::Round,
                    line_join: LineJoin::Round,
                    ..StrokeOptions::default()
                }));
                path.move_to(at(1., 5.));
                path.line_to(at(4.5, 8.5));
                path.line_to(at(11., 1.5));
                if let Ok(path) = path.build() {
                    window.paint_path(path, c.on_accent);
                }
            },
        )
        .absolute()
        .size_full();

        // the box's outline is a child: a border of its own would be painted over the filled look
        let outline = div().absolute().inset_0().rounded(px(3.)).border_1().border_color(if enabled { c.mark } else { c.disabled });
        // the checked look, over the empty box: it fades in and out
        let filled = div()
            .id("filled")
            .absolute()
            .inset_0()
            .rounded(px(3.))
            .bg(if enabled { c.accent } else { c.disabled })
            .when(enabled, |d| d.group_hover("cb", |s| s.bg(c.accent_hover)).group_active("cb", |s| s.bg(c.accent_press)))
            .child(tick)
            .with_spring("filled-fade", SpringAnimation::new(super::QUICK).to(checked), |d, p| d.opacity(p.0.clamp(0., 1.)));

        div()
            .id(id)
            .group("cb")
            .relative()
            .h(px(20.))
            .flex()
            .flex_row()
            .items_center()
            .role(Role::CheckBox)
            .aria_label(said.unwrap_or_else(|| label.clone()))
            .aria_toggled(if checked { Toggled::True } else { Toggled::False })
            .when(enabled, |d| {
                d.track_focus(&focus)
                    .on_mouse_down(MouseButton::Left, |_, _, cx| set_keyboard(false, cx))
                    // Space is handled on key down (below); gpui also turns Enter and Space into a click on release
                    .on_click(move |e, window, cx| {
                        if !e.is_keyboard() {
                            click(window, cx);
                        }
                    })
                    .on_key_down(move |e: &KeyDownEvent, window, cx| {
                        set_keyboard(true, cx);
                        if e.keystroke.key == "space" {
                            toggle(window, cx);
                            cx.stop_propagation();
                        }
                    })
            })
            .child(div().w(px(24.)).h_full().pl(px(2.)).flex().items_center().child(mark.child(outline).child(filled)))
            .child(div().flex().flex_row().gap(px(12.)).text_color(if enabled { c.text } else { c.disabled }).whitespace_nowrap().map(|d| {
                if columns.is_empty() {
                    d.child(label)
                } else {
                    let last = columns.len() - 1;
                    d.flex_1().min_w(px(0.)).children(columns.into_iter().enumerate().map(|(i, (w, text))| {
                        // the last one gives way when there is no room
                        let cell = div().child(text);
                        if i == last { cell.flex_1().min_w(px(0.)).overflow_hidden().text_ellipsis() } else { cell.flex_none().min_w(px(w)) }
                    }))
                }
            }))
            .when(ring, |d| d.child(div().absolute().inset_0().rounded(px(3.)).border_1().border_color(c.text)))
    }
}
