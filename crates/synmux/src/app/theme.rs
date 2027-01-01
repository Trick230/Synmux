// The colours of the window's theme, black on a near white and white on a near black, the boxes a step lighter, and the title bar's scheme.
use gpui::{rgb, rgba, App, Global, Rgba, Window, WindowAppearance};

/// The corners of the buttons, boxes and lists.
pub const RADIUS: f32 = 4.;
/// The height of the buttons, boxes and lists' rows.
pub const HEIGHT: f32 = 32.;

/// The colours of one scheme. Only what the controls in use draw with.
#[derive(Clone, Copy)]
pub struct Colors {
    pub window: Rgba,
    pub panel_line: Rgba,
    pub edit: Rgba,
    pub edit_line: Rgba,
    pub ctl: Rgba,
    pub ctl_hover: Rgba,
    pub ctl_press: Rgba,
    pub ctl_line: Rgba,
    pub text: Rgba,
    pub dim: Rgba,
    pub disabled: Rgba,
    pub warn: Rgba,
    pub accent: Rgba,
    pub accent_hover: Rgba,
    pub accent_press: Rgba,
    pub on_accent: Rgba,
    pub mark: Rgba, // the border of an unchecked box
    pub popup: Rgba,
    pub pick: Rgba, // the highlighted list item
    pub track: Rgba, // the progress bar's rail
    // the code box, on `edit`: Python's colours, the cursor's line and the line with the error
    pub code_comment: Rgba,
    pub code_string: Rgba,
    pub code_number: Rgba,
    pub code_keyword: Rgba,
    pub code_call: Rgba,
    pub code_line: Rgba,
    pub code_mark: Rgba,
}

impl Colors {
    fn of(dark: bool) -> Colors {
        let c = |d: u32, l: u32| rgb(if dark { d } else { l });
        Colors {
            window: c(0x0f0f11, 0xf1f1f4),
            panel_line: c(0x34343a, 0xd2d2d8),
            edit: c(0x19191c, 0xffffff),
            edit_line: c(0x45454d, 0xb4b4bc),
            ctl: c(0x19191c, 0xffffff),
            ctl_hover: c(0x242428, 0xe6e6ea),
            ctl_press: c(0x2e2e33, 0xdadadf),
            ctl_line: c(0x45454d, 0xb4b4bc),
            text: c(0xffffff, 0x000000),
            dim: c(0xa8a8b0, 0x5a5a62),
            disabled: c(0x6a6a72, 0x9c9ca4),
            warn: c(0xffb340, 0x9a5200),
            accent: c(0xffffff, 0x000000),
            accent_hover: c(0xd9d9d9, 0x333333),
            accent_press: c(0xb8b8b8, 0x4d4d4d),
            on_accent: c(0x000000, 0xffffff),
            mark: c(0x85858e, 0x74747c),
            popup: c(0x212125, 0xffffff),
            pick: rgba(if dark { 0xffffff24 } else { 0x0000001f }),
            track: c(0x34343a, 0xd2d2d8),
            code_comment: c(0x939ca6, 0x56616b),
            code_string: c(0xa5d6a7, 0x1a6b2a),
            code_number: c(0xf0b37e, 0x9a4a00),
            code_keyword: c(0xc4a1ff, 0x7a2ec0),
            code_call: c(0x7cc4ff, 0x005cb8),
            code_line: rgba(if dark { 0xffffff0d } else { 0x0000000a }),
            code_mark: rgba(if dark { 0xff505030 } else { 0xd000001c }),
        }
    }
}

/// The scheme in force: the system's, or SYNMUX_SCHEME (light or dark).
pub struct Theme {
    system_dark: bool,
    forced: Option<bool>,
}

impl Global for Theme {}

fn forced_scheme() -> Option<bool> {
    match std::env::var("SYNMUX_SCHEME").as_deref() {
        Ok("light") => Some(false),
        Ok("dark") => Some(true),
        _ => None,
    }
}

/// The system's "Animation effects" setting, read when the window is made.
#[cfg(windows)]
fn animations_on() -> bool {
    use windows_sys::Win32::UI::WindowsAndMessaging::{SystemParametersInfoW, SPI_GETCLIENTAREAANIMATION};
    let mut on = 1i32;
    // SAFETY: the call writes one BOOL to the pointer, which outlives it; on failure `on` stays 1.
    unsafe { SystemParametersInfoW(SPI_GETCLIENTAREAANIMATION, 0, &mut on as *mut i32 as *mut _, 0) };
    on != 0
}

#[cfg(target_os = "macos")]
fn animations_on() -> bool {
    !crate::app::mac::reduce_motion()
}

#[cfg(not(any(windows, target_os = "macos")))]
fn animations_on() -> bool {
    true
}

fn is_dark(a: WindowAppearance) -> bool {
    matches!(a, WindowAppearance::Dark | WindowAppearance::VibrantDark)
}

impl Theme {
    pub fn install(window: &Window, cx: &mut App) {
        cx.set_global(Theme { system_dark: is_dark(window.appearance()), forced: forced_scheme() });
        cx.set_reduce_motion(!animations_on());
    }

    pub fn dark(&self) -> bool {
        self.forced.unwrap_or(self.system_dark)
    }

    /// The system's scheme changed: the colours follow.
    pub fn system_changed(window: &Window, cx: &mut App) {
        cx.global_mut::<Theme>().system_dark = is_dark(window.appearance());
    }
}

pub fn colors(cx: &App) -> Colors {
    Colors::of(cx.global::<Theme>().dark())
}

/// The title bar's light or dark scheme (Windows) and its colour, the window's (Windows 11). gpui sets
/// the scheme from the system when the window is made and again when the system's scheme changes, so
/// the caller applies it deferred.
#[cfg(windows)]
pub fn apply_caption(window: &Window, cx: &App) {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    use windows_sys::Win32::Graphics::Dwm::{DwmSetWindowAttribute, DWMWA_CAPTION_COLOR, DWMWA_USE_IMMERSIVE_DARK_MODE};
    let Ok(handle) = HasWindowHandle::window_handle(window) else { return };
    let RawWindowHandle::Win32(h) = handle.as_raw() else { return };
    let dark = i32::from(cx.global::<Theme>().dark());
    let caption: u32 = if dark != 0 { 0x110f0f } else { 0xf4f1f1 }; // Colors::window, as 0x00bbggrr
    // SAFETY: the window's own HWND, a 4-byte BOOL and a 4-byte COLORREF, as the two attributes want.
    unsafe {
        DwmSetWindowAttribute(h.hwnd.get() as _, DWMWA_USE_IMMERSIVE_DARK_MODE as u32, &dark as *const i32 as *const _, 4);
        DwmSetWindowAttribute(h.hwnd.get() as _, DWMWA_CAPTION_COLOR as u32, &caption as *const u32 as *const _, 4);
    }
}

#[cfg(not(windows))]
pub fn apply_caption(_window: &Window, _cx: &App) {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_colours_are_the_theme_ones() {
        let (d, l) = (Colors::of(true), Colors::of(false));
        assert_eq!(d.window, rgb(0x0f0f11));
        assert_eq!(l.accent, rgb(0x000000));
        assert_eq!(l.window, rgb(0xf1f1f4));
        assert_eq!(l.edit, d.accent);
        assert_eq!(d.pick, rgba(0xffffff24));
        assert_eq!(l.pick, rgba(0x0000001f));
    }

    /// WCAG's contrast of two colours, `over` first laid on `under`.
    fn contrast(text: Rgba, over: Rgba, under: Rgba) -> f32 {
        let lum = |r: f32, g: f32, b: f32| {
            let lin = |v: f32| if v <= 0.04045 { v / 12.92 } else { ((v + 0.055) / 1.055).powf(2.4) };
            0.2126 * lin(r) + 0.7152 * lin(g) + 0.0722 * lin(b)
        };
        let mix = |o: f32, u: f32| o * over.a + u * (1. - over.a);
        let (a, b) = (lum(text.r, text.g, text.b), lum(mix(over.r, under.r), mix(over.g, under.g), mix(over.b, under.b)));
        (a.max(b) + 0.05) / (a.min(b) + 0.05)
    }

    #[test]
    fn the_code_colours_can_be_read() {
        for c in [Colors::of(true), Colors::of(false)] {
            for text in [c.text, c.code_comment, c.code_string, c.code_number, c.code_keyword, c.code_call] {
                for over in [c.edit, c.code_line, c.code_mark] {
                    let got = contrast(text, over, c.edit);
                    assert!(got >= 4.5, "{text:?} on {over:?}: {got}");
                }
            }
        }
    }
}
