// The colours of the window's theme, black on white and white on black, and the title bar's scheme.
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
}

impl Colors {
    fn of(dark: bool) -> Colors {
        let c = |d: u32, l: u32| rgb(if dark { d } else { l });
        Colors {
            window: c(0x000000, 0xffffff),
            panel_line: c(0x444444, 0xc4c4c4),
            edit: c(0x000000, 0xffffff),
            edit_line: c(0x5c5c5c, 0x9e9e9e),
            ctl: c(0x000000, 0xffffff),
            ctl_hover: c(0x1a1a1a, 0xf2f2f2),
            ctl_press: c(0x262626, 0xe6e6e6),
            ctl_line: c(0x5c5c5c, 0x9e9e9e),
            text: c(0xffffff, 0x000000),
            dim: c(0xa6a6a6, 0x5c5c5c),
            disabled: c(0x666666, 0xa0a0a0),
            warn: c(0xffb340, 0x9a5200),
            accent: c(0xffffff, 0x000000),
            accent_hover: c(0xd9d9d9, 0x333333),
            accent_press: c(0xb8b8b8, 0x4d4d4d),
            on_accent: c(0x000000, 0xffffff),
            mark: c(0x8a8a8a, 0x767676),
            popup: c(0x1c1c1c, 0xffffff),
            pick: rgba(if dark { 0xffffff2e } else { 0x0000001f }),
            track: c(0x333333, 0xdadada),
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

#[cfg(not(windows))]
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
    let caption: u32 = if dark != 0 { 0x000000 } else { 0xffffff }; // Colors::window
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
        assert_eq!(d.window, rgb(0x000000));
        assert_eq!(l.accent, rgb(0x000000));
        assert_eq!(l.window, d.accent);
        assert_eq!(d.pick, rgba(0xffffff2e));
        assert_eq!(l.pick, rgba(0x0000001f));
    }
}
