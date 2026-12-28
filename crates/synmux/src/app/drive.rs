// Test hook (cargo feature `drive`, off in normal builds): SYNMUX_DRIVE is a ";" list of steps
// played into the window through gpui's own event dispatch, for checks that cannot send real
// input (Windows keeps a background window from taking the foreground).
//   wait:MS  key:KEYSTROKE (tab, shift-tab, space, down, ctrl-a ...)  move:X,Y  click:X,Y  wheel:X,Y,DY
//   ctrlclick:X,Y  shiftclick:X,Y
//   text:STRING (typed through the focused text box's input handler; no ";")  dblclick:X,Y
//   hold:X,Y (button down)  held:X,Y (a move with it down)  release:X,Y
//   drag:X1,Y1,X2,Y2 (button down, moves, up, with a frame between)  resize:W,H
//   close (as the title bar's close button: WM_CLOSE on Windows, performClose: on macOS; nothing on Linux)
//   pick:PATH (the answer of the next script, model, watch-folder, join, attachment, chapters or iTunes dialog, which
//   is not opened; the join and attachment dialogs take several files, separated by |)
//   to:main / to:preview (the window the later steps go to; the main one at first)
//   shot:NAME (writes that window's HWND, decimal, in DIR/NAME.req, then waits for DIR/NAME.ack: the
//   caller takes the screenshot)  and, after the last step, DIR/done. Positions are logical pixels in
//   the window.
// SYNMUX_COUNTDOWN=SECONDS shortens the 60 s before "When done"; the sleep or shutdown is then a line in
// DIR/power.txt, never the real one.
// The clipboard is never touched: no ctrl-c, ctrl-x or ctrl-v in a script.
use std::path::PathBuf;
use std::sync::Mutex;
use std::time::Duration;

use gpui::{
    point, px, size, AnyWindowHandle, App, AppContext, KeyUpEvent, Keystroke, Modifiers, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, PlatformInput,
    Point, ScrollDelta, ScrollEvent, Window,
};

pub static PICK: Mutex<Option<PathBuf>> = Mutex::new(None);

fn down(position: Point<gpui::Pixels>, count: usize) -> PlatformInput {
    PlatformInput::MouseDown(MouseDownEvent {
        button: MouseButton::Left,
        position,
        modifiers: Modifiers::default(),
        click_count: count,
        first_mouse: false,
    })
}

fn up(position: Point<gpui::Pixels>, count: usize) -> PlatformInput {
    PlatformInput::MouseUp(MouseUpEvent { button: MouseButton::Left, position, modifiers: Modifiers::default(), click_count: count })
}

fn moved(position: Point<gpui::Pixels>, pressed: bool) -> PlatformInput {
    PlatformInput::MouseMove(MouseMoveEvent {
        position,
        pressed_button: pressed.then_some(MouseButton::Left),
        modifiers: Modifiers::default(),
    })
}

fn play(name: &str, arg: &str, n: &[f32], window: &mut Window, cx: &mut App) {
    let at = |i: usize| point(px(n[i]), px(n[i + 1]));
    match name {
        "key" => match Keystroke::parse(Box::leak(arg.to_string().into_boxed_str())) {
            Ok(k) => {
                // down, then up: gpui turns an Enter or Space press into a click on release
                window.dispatch_keystroke(k.clone(), cx);
                window.dispatch_event(PlatformInput::KeyUp(KeyUpEvent { keystroke: k }), cx);
            }
            Err(e) => eprintln!("drive: {arg}: {e:?}"),
        },
        "text" => {
            for ch in arg.chars() {
                let s = ch.to_string();
                let k = Keystroke { modifiers: Modifiers::default(), key: s.clone(), key_char: Some(s) };
                window.dispatch_keystroke(k, cx);
            }
        }
        "move" => {
            window.dispatch_event(moved(at(0), false), cx);
        }
        "click" => {
            let p = at(0);
            for ev in [moved(p, false), down(p, 1), up(p, 1)] {
                window.dispatch_event(ev, cx);
            }
        }
        "ctrlclick" | "shiftclick" => {
            let p = at(0);
            let held = if name == "ctrlclick" { Modifiers::secondary_key(cx) } else { Modifiers::shift() };
            for mut ev in [moved(p, false), down(p, 1), up(p, 1)] {
                match &mut ev {
                    PlatformInput::MouseDown(e) => e.modifiers = held,
                    PlatformInput::MouseUp(e) => e.modifiers = held,
                    _ => {}
                }
                window.dispatch_event(ev, cx);
            }
        }
        "hold" => {
            let p = at(0);
            for ev in [moved(p, false), down(p, 1)] {
                window.dispatch_event(ev, cx);
            }
        }
        "held" => {
            window.dispatch_event(moved(at(0), true), cx);
        }
        "release" => {
            window.dispatch_event(up(at(0), 1), cx);
        }
        "dblclick" => {
            let p = at(0);
            for ev in [moved(p, false), down(p, 1), up(p, 1), down(p, 2), up(p, 2)] {
                window.dispatch_event(ev, cx);
            }
        }
        "wheel" => {
            window.dispatch_event(
                PlatformInput::Scroll(ScrollEvent {
                    position: at(0),
                    delta: ScrollDelta::Pixels(point(px(0.), px(n[2]))),
                    modifiers: Modifiers::default(),
                    ..Default::default()
                }),
                cx,
            );
        }
        #[cfg(windows)]
        "resize" => crate::app::winapi::resize(window, size(px(n[0]), px(n[1])), cx),
        #[cfg(not(windows))]
        "resize" => window.resize(size(px(n[0]), px(n[1]))),
        #[cfg(windows)]
        "close" => crate::app::winapi::post_close(window),
        #[cfg(target_os = "macos")]
        "close" => crate::app::mac::close_a_window(),
        _ => eprintln!("drive: unknown step {name}"),
    }
}

/// The window's HWND for the caller's screenshot; nothing where there is none.
fn handle_text(window: &Window) -> String {
    #[cfg(windows)]
    return crate::app::winapi::number(window).map(|n| n.to_string()).unwrap_or_default();
    #[cfg(not(windows))]
    {
        let _ = window;
        String::new()
    }
}

pub fn start(window: &mut Window, cx: &mut App) {
    let Ok(script) = std::env::var("SYNMUX_DRIVE") else { return };
    let dir = PathBuf::from(std::env::var("SYNMUX_DRIVE_DIR").unwrap_or_default());
    window
        .spawn(cx, async move |cx| {
            let main: AnyWindowHandle = match cx.update(|window, _| window.window_handle()) {
                Ok(h) => h,
                Err(_) => return,
            };
            let mut target = main;
            for step in script.split(';') {
                let (name, arg) = step.split_once(':').unwrap_or((step, ""));
                let n: Vec<f32> = arg.split(',').filter_map(|v| v.parse().ok()).collect();
                match name {
                    "wait" => cx.background_executor().timer(Duration::from_millis(n[0] as u64)).await,
                    "to" => {
                        let found = match arg {
                            "main" => Some(main),
                            "preview" => cx.update(|_, cx| cx.windows().into_iter().find(|w| *w != main)).ok().flatten(),
                            _ => None,
                        };
                        match found {
                            Some(w) => target = w,
                            None => eprintln!("drive: no window {arg}"),
                        }
                    }
                    "pick" => *PICK.lock().unwrap() = Some(arg.into()),
                    "shot" => {
                        let hwnd = cx.update_window(target, |_, window, _| handle_text(window)).unwrap_or_default();
                        let _ = std::fs::write(dir.join(format!("{arg}.req")), hwnd);
                        while !dir.join(format!("{arg}.ack")).exists() {
                            cx.background_executor().timer(Duration::from_millis(50)).await;
                        }
                    }
                    "drag" if n.len() >= 4 => {
                        // a frame between the steps: the box listens for the drag once it has painted the press
                        let (a, b) = (point(px(n[0]), px(n[1])), point(px(n[2]), px(n[3])));
                        let mid = point((a.x + b.x) / 2., (a.y + b.y) / 2.);
                        let steps = [moved(a, false), down(a, 1), moved(mid, true), moved(b, true), up(b, 1)];
                        for ev in steps {
                            cx.update_window(target, |_, window, cx| window.dispatch_event(ev, cx)).ok();
                            cx.background_executor().timer(Duration::from_millis(200)).await;
                        }
                    }
                    _ => {
                        cx.update_window(target, |_, window, cx| play(name, arg, &n, window, cx)).ok();
                        cx.background_executor().timer(Duration::from_millis(250)).await;
                    }
                }
            }
            let _ = std::fs::write(dir.join("done"), "");
        })
        .detach();
}
