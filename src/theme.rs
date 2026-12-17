// The colours of the window's theme, light and dark, and the title bar's scheme.
use gpui::{rgb, rgba, App, Global, Rgba, Window, WindowAppearance};

/// The colours of one scheme. Only what the controls in use draw with.
#[derive(Clone, Copy)]
pub struct Colors {
    pub window: Rgba,
    pub panel_line: Rgba,
    pub edit: Rgba,
    pub edit_line: Rgba,
    pub edit_base: Rgba, // a text box's bottom border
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
            window: c(0x202020, 0xf0f0f0),
            panel_line: c(0x3a3a3a, 0xdcdcdc),
            edit: c(0x2d2d2d, 0xffffff),
            edit_line: c(0x3f3f3f, 0xc8c8c8),
            edit_base: c(0x9a9a9a, 0x868686),
            ctl: c(0x2d2d2d, 0xfdfdfd),
            ctl_hover: c(0x323232, 0xf6f6f6),
            ctl_press: c(0x272727, 0xf0f0f0),
            ctl_line: c(0x3f3f3f, 0xd0d0d0),
            text: c(0xffffff, 0x1b1b1b),
            dim: c(0xc5c5c5, 0x5c5c5c),
            disabled: c(0x7d7d7d, 0xa0a0a0),
            warn: c(0xffb340, 0x9a5200),
            accent: c(0x60cdff, 0x0067c0),
            accent_hover: c(0x53b9ea, 0x005aa8),
            accent_press: c(0x47a7d4, 0x004d90),
            on_accent: c(0x000000, 0xffffff),
            mark: c(0x9a9a9a, 0x6b6b6b),
            popup: c(0x2c2c2c, 0xfcfcfc),
            pick: rgba(if dark { 0xffffff14 } else { 0x0000000d }),
            track: c(0x404040, 0xd6d6d6),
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

fn is_dark(a: WindowAppearance) -> bool {
    matches!(a, WindowAppearance::Dark | WindowAppearance::VibrantDark)
}

impl Theme {
    pub fn install(window: &Window, cx: &mut App) {
        cx.set_global(Theme { system_dark: is_dark(window.appearance()), forced: forced_scheme() });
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

/// The title bar's light or dark scheme (Windows). gpui sets it from the system when the window
/// is made and again when the system's scheme changes, so the caller applies it deferred.
#[cfg(windows)]
pub fn apply_caption(window: &Window, cx: &App) {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    use windows_sys::Win32::Graphics::Dwm::{DwmSetWindowAttribute, DWMWA_USE_IMMERSIVE_DARK_MODE};
    let Ok(handle) = HasWindowHandle::window_handle(window) else { return };
    let RawWindowHandle::Win32(h) = handle.as_raw() else { return };
    let dark = i32::from(cx.global::<Theme>().dark());
    // SAFETY: the window's own HWND and a 4-byte BOOL, as DWMWA_USE_IMMERSIVE_DARK_MODE wants.
    unsafe {
        DwmSetWindowAttribute(h.hwnd.get() as _, DWMWA_USE_IMMERSIVE_DARK_MODE as u32, &dark as *const i32 as *const _, 4);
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
        assert_eq!(d.window, rgb(0x202020));
        assert_eq!(l.accent, rgb(0x0067c0));
        assert_eq!(d.pick, rgba(0xffffff14));
        assert_eq!(l.pick, rgba(0x0000000d));
    }
}
