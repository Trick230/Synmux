// The front end of the binary: the window and its widgets.
#[cfg(feature = "drive")]
pub mod drive;
#[cfg(target_os = "linux")]
pub mod desktop;
pub mod editor;
#[cfg(target_os = "linux")]
pub mod frame;
/// The system draws the title bar and the edges.
#[cfg(not(target_os = "linux"))]
pub mod frame {
    use gpui::{AnyElement, App, Edges, IntoElement, Pixels, SharedString, Styled, Window};

    pub fn framed(_: &mut Window, _: &App, _: impl Into<SharedString>, _: impl Fn(&mut Window, &mut App) -> bool + 'static, content: impl IntoElement) -> AnyElement {
        content.into_any_element()
    }

    pub fn insets(_: &Window) -> Edges<Pixels> {
        Edges::default()
    }

    pub fn round_bottom<E: Styled>(el: E, _: &Window) -> E {
        el
    }
}
#[cfg(target_os = "macos")]
pub mod mac;
pub mod python;
pub mod theme;
pub mod widgets;
#[cfg(all(windows, feature = "drive"))]
pub mod winapi;
pub mod window;
