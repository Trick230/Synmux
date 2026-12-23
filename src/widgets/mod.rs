// The window's own controls: their look and keys.
mod button;
mod checkbox;
mod dropdown;
mod radios;
mod scroll;
mod section;
mod stepper;
mod tabs;
mod textbox;

pub use button::{Btn, IconButton};
pub use checkbox::CheckBox;
pub use dropdown::Dropdown;
pub use radios::Radios;
pub use scroll::ScrollView;
pub use section::Section;
pub use stepper::Stepper;
pub use tabs::Tabs;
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
fn inner_ring(c: crate::theme::Colors) -> gpui::Div {
    use gpui::{div, prelude::*, px};
    div().absolute().inset(px(2.)).rounded(px(crate::theme::RADIUS - 2.)).border(px(1.5)).border_color(c.on_accent)
}
