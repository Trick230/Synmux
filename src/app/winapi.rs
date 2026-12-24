// The window's own Win32 handle, for the drive's steps (feature `drive`, Windows only).
use gpui::Window;
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use windows_sys::Win32::Foundation::HWND;

fn hwnd(window: &Window) -> Option<HWND> {
    let handle = HasWindowHandle::window_handle(window).ok()?;
    let RawWindowHandle::Win32(h) = handle.as_raw() else { return None };
    Some(h.hwnd.get() as _)
}

/// The handle as a number, for whoever takes the screenshot.
pub fn number(window: &Window) -> Option<usize> {
    hwnd(window).map(|h| h as usize)
}

/// What the title bar's X does: WM_CLOSE to the window itself.
pub fn post_close(window: &Window) {
    use windows_sys::Win32::UI::WindowsAndMessaging::{PostMessageW, WM_CLOSE};
    if let Some(h) = hwnd(window) {
        // SAFETY: the window's own HWND; the message is the one gpui gets from its title bar.
        unsafe {
            PostMessageW(h, WM_CLOSE, 0, 0);
        }
    }
}

/// SYNMUX_HIDDEN: moves the window left of the whole virtual screen (not its size, order or activation).
pub fn move_off(window: &Window) {
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        GetSystemMetrics, SetWindowPos, SM_XVIRTUALSCREEN, SWP_NOACTIVATE, SWP_NOSIZE, SWP_NOZORDER,
    };
    if let Some(h) = hwnd(window) {
        // SAFETY: the window's own HWND and a plain query.
        unsafe {
            SetWindowPos(h, std::ptr::null_mut(), GetSystemMetrics(SM_XVIRTUALSCREEN) - 800, 100, 0, 0, SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE);
        }
    }
}
