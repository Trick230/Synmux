// Synmux's native window on GPUI. It holds no conversion logic: that lives in the library
// (the `synmux` crate); this crate only lists the sources, picks the options and shows progress.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

#[cfg(feature = "drive")]
mod drive;
mod editor;
mod profiles;
mod queue;
mod settings;
mod theme;
mod widgets;
#[cfg(all(windows, feature = "drive"))]
mod winapi;
mod window;

fn main() {
    // test-only (drive builds): SYNMUX_HIDDEN=1 opens the window off the desktop, without focus
    #[cfg(feature = "drive")]
    let hidden = std::env::var_os("SYNMUX_HIDDEN").is_some();
    #[cfg(not(feature = "drive"))]
    let hidden = false;
    window::run(hidden);
}
