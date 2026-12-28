// What a Mac app has besides its window: the menu bar with its keys, and two things AppKit is asked.
use gpui::{actions, App, KeyBinding, Menu, MenuItem, SystemMenuType, Window};
use objc2::runtime::{AnyObject, Bool};
use objc2::{class, msg_send, sel};

actions!(synmux_mac, [Hide, HideOthers, ShowAll, Quit, Minimize, Zoom, CloseWindow]);

/// The menu bar and its keys. The menus show the keys bound when they are made: the other keys come first.
pub fn install(cx: &mut App) {
    cx.bind_keys([
        KeyBinding::new("cmd-h", Hide, None),
        KeyBinding::new("alt-cmd-h", HideOthers, None),
        KeyBinding::new("cmd-q", Quit, None),
        KeyBinding::new("cmd-m", Minimize, None),
        KeyBinding::new("cmd-w", CloseWindow, None),
    ]);
    cx.on_action(|_: &Hide, cx| cx.hide());
    cx.on_action(|_: &HideOthers, cx| cx.hide_other_apps());
    cx.on_action(|_: &ShowAll, cx| cx.unhide_other_apps());
    cx.on_action(|_: &Quit, cx| cx.quit());
    // deferred: the menu's dispatch already holds the window
    cx.on_action(|_: &Minimize, cx| cx.defer(|cx| on_active(cx, Window::minimize_window)));
    cx.on_action(|_: &Zoom, cx| cx.defer(|cx| on_active(cx, Window::zoom_window)));
    cx.on_action(|_: &CloseWindow, _| close_key_window());
    cx.set_menus([
        Menu::new("Synmux").items([
            MenuItem::os_submenu("Services", SystemMenuType::Services),
            MenuItem::separator(),
            MenuItem::action("Hide Synmux", Hide),
            MenuItem::action("Hide Others", HideOthers),
            MenuItem::action("Show All", ShowAll),
            MenuItem::separator(),
            MenuItem::action("Quit Synmux", Quit),
        ]),
        crate::app::widgets::edit_menu(),
        Menu::new("Window").items([
            MenuItem::action("Minimize", Minimize),
            MenuItem::action("Zoom", Zoom),
            MenuItem::action("Close", CloseWindow),
        ]),
    ]);
}

fn on_active(cx: &mut App, f: fn(&Window)) {
    if let Some(w) = cx.active_window() {
        w.update(cx, |_, window, _| f(window)).ok();
    }
}

/// As the title bar's close button, so that what it saves and cancels happens. Nothing with no key window.
pub fn close_key_window() {
    // SAFETY: on the main thread, as every action is; keyWindow is a live window or nil.
    unsafe {
        let app: *mut AnyObject = msg_send![class!(NSApplication), sharedApplication];
        let window: *mut AnyObject = msg_send![app, keyWindow];
        perform_close(window);
    }
}

/// The drive script's close: a window on a CI machine may not be the key one.
#[cfg(feature = "drive")]
pub fn close_a_window() {
    // SAFETY: on the main thread, as the script is played; each answer is a live object or nil.
    unsafe {
        let app: *mut AnyObject = msg_send![class!(NSApplication), sharedApplication];
        let mut window: *mut AnyObject = msg_send![app, keyWindow];
        if window.is_null() {
            let all: *mut AnyObject = msg_send![app, windows];
            window = msg_send![all, firstObject];
        }
        perform_close(window);
    }
}

/// # Safety
/// `window` is a live NSWindow or nil, and this is the main thread.
unsafe fn perform_close(window: *mut AnyObject) {
    if window.is_null() {
        return;
    }
    let sender: *mut AnyObject = std::ptr::null_mut();
    // delayed: the app is borrowed during an action, and the close asks it
    let _: () = msg_send![window, performSelector: sel!(performClose:), withObject: sender, afterDelay: 0.0f64];
}

/// The system's "Reduce motion" setting.
pub fn reduce_motion() -> bool {
    // SAFETY: the shared workspace lives as long as the process; the call returns one BOOL.
    let on: Bool = unsafe {
        let workspace: *mut AnyObject = msg_send![class!(NSWorkspace), sharedWorkspace];
        msg_send![workspace, accessibilityDisplayShouldReduceMotion]
    };
    on.as_bool()
}
