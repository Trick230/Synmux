// The window's own controls: their look and keys.
mod button;
mod checkbox;
mod codebox;
mod dropdown;
mod radios;
mod scroll;
mod section;
mod slider;
mod stepper;
mod tabs;
mod textbox;

pub use button::{Btn, IconButton};
pub use checkbox::CheckBox;
pub use codebox::{CodeBox, CodeBoxEvent};
pub use dropdown::Dropdown;
pub use radios::Radios;
pub use scroll::ScrollView;
pub use section::Section;
pub use slider::Slider;
pub use stepper::Stepper;
pub use tabs::Tabs;
#[cfg(target_os = "macos")]
pub use textbox::edit_menu;
pub use textbox::{bind_keys, TextBox, TextBoxEvent};

use gpui::{App, Global};

/// Whether the last input was a key: only then do the focus rectangles show (keyboard mode).
/// gpui's own flag also flips on a mouse move, which is not wanted here.
struct KeyboardMode(bool);

impl Global for KeyboardMode {}

pub fn keyboard(cx: &App) -> bool {
    cx.try_global::<KeyboardMode>().is_some_and(|k| k.0)
}

pub fn set_keyboard(on: bool, cx: &mut App) {
    if keyboard(cx) != on {
        cx.set_global(KeyboardMode(on));
        cx.refresh_windows();
    }
}

/// The keyboard focus ring of a solid control: just inside its edge, where it shows on the fill.
fn inner_ring(c: crate::app::theme::Colors) -> gpui::Div {
    use gpui::{div, prelude::*, px};
    div().absolute().inset(px(2.)).rounded(px(crate::app::theme::RADIUS - 2.)).border(px(1.5)).border_color(c.on_accent)
}

/// How fast the controls answer: a fade of about a tenth of a second that never overshoots.
const QUICK: gpui::SpringConfig = gpui::SpringConfig::new(2025., 90., 1.);

/// The hover and pressed fills over a control's own: the hover one fades, a press shows at once.
/// `id` is the control's, `group` the group it is.
fn hover_fill(
    id: &gpui::ElementId,
    enabled: bool,
    group: &'static str,
    hover: gpui::Rgba,
    down: gpui::Rgba,
    window: &mut gpui::Window,
    cx: &mut App,
) -> impl gpui::IntoElement {
    use gpui::{div, prelude::*, px, AnimationExt, SpringAnimation};
    let over = window.use_keyed_state(gpui::ElementId::from((id.clone(), "hover")), cx, |_, _| false);
    let on = enabled && *over.read(cx);
    let layer = || div().absolute().inset_0().rounded(px(crate::app::theme::RADIUS));
    layer()
        .child(
            layer().bg(hover).with_spring("hover-fade", SpringAnimation::new(QUICK).to(on), |d, p| d.opacity(p.0.clamp(0., 1.))),
        )
        .child(
            // on its own layer: gpui ends the hover of an element with a click of its own while
            // that is pressed, and `group_active` needs the hitbox that `on_hover` brings
            layer()
                .id("press")
                .on_hover(move |on, _, cx| {
                    over.update(cx, |s, cx| {
                        *s = *on;
                        cx.notify();
                    })
                })
                .when(enabled, |d| d.group_active(group, move |s| s.bg(down))),
        )
}
