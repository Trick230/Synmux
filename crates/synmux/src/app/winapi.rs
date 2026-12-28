// The window's own Win32 handle, for the drive's steps (feature `drive`, Windows only).
use gpui::{App, Pixels, Size, Window};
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

/// SYNMUX_HIDDEN: shows a window made with `show: false`, `size` inside its frame, left of the whole virtual
/// screen: never on a screen, never in front, no taskbar button. Done after the current update, because the
/// messages it causes reach gpui at once.
pub fn show_off(window: &Window, size: Size<Pixels>, cx: &App) {
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        GetSystemMetrics, GetWindowLongPtrW, SetWindowLongPtrW, GWL_EXSTYLE, SM_XVIRTUALSCREEN, SWP_SHOWWINDOW, WS_EX_APPWINDOW, WS_EX_NOACTIVATE,
        WS_EX_TOOLWINDOW,
    };
    let Some(h) = number(window) else { return };
    let scale = window.scale_factor();
    cx.spawn(async move |_| {
        // SAFETY: the window's own HWND (a closed one only makes the calls fail) and a plain query.
        unsafe {
            let style = GetWindowLongPtrW(h as HWND, GWL_EXSTYLE);
            let quiet = (WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW) as isize;
            SetWindowLongPtrW(h as HWND, GWL_EXSTYLE, (style | quiet) & !(WS_EX_APPWINDOW as isize));
            place(h, size, scale, Some((GetSystemMetrics(SM_XVIRTUALSCREEN) - 6000, 100)), SWP_SHOWWINDOW);
        }
    })
    .detach();
}

/// A new size inside the frame. Unlike `Window::resize`, it never brings the window to the front.
pub fn resize(window: &Window, size: Size<Pixels>, cx: &App) {
    let Some(h) = number(window) else { return };
    let scale = window.scale_factor();
    // SAFETY: as in `show_off`.
    cx.spawn(async move |_| unsafe { place(h, size, scale, None, 0) }).detach();
}

unsafe fn place(h: usize, size: Size<Pixels>, scale: f32, at: Option<(i32, i32)>, flags: u32) {
    use windows_sys::Win32::Foundation::RECT;
    use windows_sys::Win32::UI::WindowsAndMessaging::{GetClientRect, GetWindowRect, SetWindowPos, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOZORDER};
    let h = h as HWND;
    let (mut outer, mut inner) = (RECT::default(), RECT::default());
    unsafe {
        GetWindowRect(h, &mut outer);
        GetClientRect(h, &mut inner);
        let w = (f32::from(size.width) * scale) as i32 + (outer.right - outer.left) - inner.right;
        let t = (f32::from(size.height) * scale) as i32 + (outer.bottom - outer.top) - inner.bottom;
        let (x, y) = at.unwrap_or_default();
        let keep = if at.is_none() { SWP_NOMOVE } else { 0 };
        SetWindowPos(h, std::ptr::null_mut(), x, y, w, t, SWP_NOACTIVATE | SWP_NOZORDER | keep | flags);
    }
}
