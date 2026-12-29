// What the desktop's settings say of the title bar, through the settings portal. Without one the defaults stay.
use std::{
    fs,
    future::poll_fn,
    path::{Path, PathBuf},
    pin::Pin,
};

use ashpd::{desktop::settings::Settings, zbus::export::futures_core::Stream, zvariant::OwnedValue};
use gpui::{App, AppContext, Global, SharedString};

const WM: &str = "org.gnome.desktop.wm.preferences";
const INTERFACE: &str = "org.gnome.desktop.interface";

/// The title bar's icons in the icon theme, in the order of the frame's glyphs.
const ICONS: [&str; 4] =
    ["window-minimize-symbolic.svg", "window-maximize-symbolic.svg", "window-restore-symbolic.svg", "window-close-symbolic.svg"];
const THEMES: usize = 32;

pub type Icons = [Option<SharedString>; 4];

type Font = (Option<SharedString>, Option<f32>);

/// What a click on the title bar does.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Click {
    Maximize,
    Minimize,
    Menu,
    Nothing,
}

impl Click {
    fn of(value: &str) -> Click {
        match value {
            "toggle-maximize" => Click::Maximize,
            "minimize" => Click::Minimize,
            "menu" => Click::Menu,
            _ => Click::Nothing,
        }
    }
}

#[derive(Clone)]
pub struct Desktop {
    system_font: Option<bool>,
    interface_font: Font,
    titlebar_font: Font,
    pub icons: Icons,
    pub double_click: Click,
    pub middle_click: Click,
    pub right_click: Click,
}

impl Global for Desktop {}

impl Default for Desktop {
    fn default() -> Self {
        Desktop {
            system_font: None,
            interface_font: (None, None),
            titlebar_font: (None, None),
            icons: Icons::default(),
            double_click: Click::Maximize,
            middle_click: Click::Nothing,
            right_click: Click::Menu,
        }
    }
}

impl Desktop {
    /// The title's family and point size, where the settings give them.
    pub fn font(&self) -> Font {
        match self.system_font {
            Some(true) => (self.interface_font.0.clone(), None),
            Some(false) => self.titlebar_font.clone(),
            None => (None, None),
        }
    }
}

/// The family and point size of a Pango description, such as "Adwaita Sans Bold 12 @wght=700".
fn parse_font(description: &str) -> (Option<String>, Option<f32>) {
    const STYLES: [&str; 20] = [
        "thin", "ultra-light", "extra-light", "light", "semi-light", "book", "regular", "medium", "semi-bold", "demi-bold", "bold", "ultra-bold",
        "extra-bold", "heavy", "italic", "oblique", "condensed", "semi-condensed", "expanded", "semi-expanded",
    ];
    let mut words: Vec<&str> = description.split_whitespace().take_while(|w| !w.starts_with('@')).collect();
    let size = words.last().and_then(|w| w.parse::<f32>().ok()).filter(|s| s.is_finite() && *s > 0.);
    if size.is_some() {
        words.pop();
    }
    while words.last().is_some_and(|w| STYLES.iter().any(|s| w.replace('-', "").eq_ignore_ascii_case(&s.replace('-', "")))) {
        words.pop();
    }
    let family = words.join(" ");
    let family = family.trim_end_matches(',');
    ((!family.is_empty()).then(|| family.to_string()), size)
}

fn shared_font(description: &str) -> Font {
    let (family, size) = parse_font(description);
    (family.map(SharedString::from), size)
}

/// The folders that hold icon themes, the user's first.
fn icon_bases() -> Vec<PathBuf> {
    let var = |name: &str| std::env::var_os(name).filter(|v| !v.is_empty());
    let home = var("HOME").map(PathBuf::from);
    let data_home = var("XDG_DATA_HOME").map(PathBuf::from).or_else(|| home.as_ref().map(|h| h.join(".local/share")));
    let data_dirs = var("XDG_DATA_DIRS").unwrap_or_else(|| "/usr/local/share:/usr/share".into());
    let mut bases: Vec<PathBuf> = data_home.map(|d| d.join("icons")).into_iter().collect();
    bases.extend(home.map(|h| h.join(".icons")));
    bases.extend(std::env::split_paths(&data_dirs).filter(|d| !d.as_os_str().is_empty()).map(|d| d.join("icons")));
    bases.push("/run/host/share/icons".into()); // the host's, from a Flatpak
    bases
}

/// A regular file of at most `max` bytes, links followed.
fn small_file(path: &Path, max: u64) -> bool {
    fs::metadata(path).is_ok_and(|m| m.is_file() && m.len() <= max)
}

/// Adds `name` and, depth first, what it inherits: each theme once, with its folders of scalable icons.
fn add_theme(bases: &[PathBuf], name: &str, themes: &mut Vec<(String, Vec<String>)>) {
    if matches!(name, "" | "." | "..") || name.contains('/') || themes.len() >= THEMES || themes.iter().any(|t| t.0 == name) {
        return;
    }
    let index = bases.iter().map(|b| b.join(name).join("index.theme")).find(|p| small_file(p, 1 << 20));
    let index = index.and_then(|p| fs::read_to_string(p).ok()).unwrap_or_default();
    let (mut dirs, mut parents) = (Vec::new(), Vec::new());
    let mut main = false;
    for line in index.lines().map(str::trim) {
        if line.starts_with('[') {
            main = line == "[Icon Theme]";
            continue;
        }
        let Some((key, value)) = line.split_once('=').filter(|_| main) else { continue };
        let values = value.split(',').map(str::trim).filter(|v| !v.is_empty()).map(str::to_string);
        match key.trim() {
            "Directories" | "ScaledDirectories" => dirs.extend(values.filter(|d| d.contains("symbolic") || d.contains("scalable"))),
            "Inherits" => parents.extend(values),
            _ => {}
        }
    }
    themes.push((name.to_string(), dirs));
    for parent in parents {
        add_theme(bases, &parent, themes);
    }
}

/// The files of the icons in `theme`, in what it inherits, or else in Adwaita.
fn find_icons(bases: &[PathBuf], theme: &str) -> Icons {
    let mut themes = Vec::new();
    add_theme(bases, theme, &mut themes);
    add_theme(bases, "Adwaita", &mut themes);
    ICONS.map(|file| {
        themes
            .iter()
            .flat_map(|(name, dirs)| dirs.iter().flat_map(move |dir| bases.iter().map(move |b| b.join(name).join(dir).join(file))))
            .find(|p| small_file(p, 64 << 10))
            .and_then(|p| p.into_os_string().into_string().ok())
            .map(SharedString::from)
    })
}

/// Reads the settings and follows their changes, without holding up the start.
pub fn start(cx: &mut App) {
    cx.set_global(Desktop::default());
    watch(cx, WM, "titlebar-uses-system-font", |d, v: bool| d.system_font = Some(v));
    watch(cx, WM, "titlebar-font", |d, v: String| d.titlebar_font = shared_font(&v));
    watch(cx, WM, "action-double-click-titlebar", |d, v: String| d.double_click = Click::of(&v));
    watch(cx, WM, "action-middle-click-titlebar", |d, v: String| d.middle_click = Click::of(&v));
    watch(cx, WM, "action-right-click-titlebar", |d, v: String| d.right_click = Click::of(&v));
    watch(cx, INTERFACE, "font-name", |d, v: String| d.interface_font = shared_font(&v));
    // the lookup reads the disk: with the settings, off the UI thread
    watch_as(cx, INTERFACE, "icon-theme", |v: String| find_icons(&icon_bases(), &v), |d, v| d.icons = v);
}

fn watch<T>(cx: &App, namespace: &'static str, key: &'static str, set: impl Fn(&mut Desktop, T) + 'static)
where
    T: TryFrom<OwnedValue> + Send + 'static,
    ashpd::Error: From<<T as TryFrom<OwnedValue>>::Error>,
{
    watch_as(cx, namespace, key, |v| v, set);
}

/// `watch`, with the value turned into what is kept off the UI thread.
fn watch_as<T, V>(cx: &App, namespace: &'static str, key: &'static str, of: fn(T) -> V, set: impl Fn(&mut Desktop, V) + 'static)
where
    T: TryFrom<OwnedValue> + Send + 'static,
    V: Send + 'static,
    ashpd::Error: From<<T as TryFrom<OwnedValue>>::Error>,
{
    cx.spawn(async move |cx| {
        let subscribed = cx.background_spawn(async move {
            let settings = Settings::new().await.ok()?;
            // before the read: no change is missed between them
            let changes = settings.receive_setting_changed_with_args::<T>(namespace, key).await.ok()?;
            Some((Box::pin(changes), settings.read::<T>(namespace, key).await.ok().map(of)))
        });
        let Some((mut changes, mut value)) = subscribed.await else { return };
        loop {
            if let Some(v) = value {
                cx.update(|cx| {
                    set(cx.global_mut::<Desktop>(), v);
                    cx.refresh_windows();
                });
            }
            let next = cx.background_spawn(async move {
                let next = poll_fn(|t| Pin::new(&mut changes).poll_next(t)).await;
                (next.map(|v| v.ok().map(of)), changes)
            });
            let (next, rest) = next.await;
            let Some(next) = next else { return };
            (value, changes) = (next, rest);
        }
    })
    .detach();
}

#[cfg(test)]
mod tests {
    use super::*;

    fn font(family: &str, size: f32) -> (Option<String>, Option<f32>) {
        (Some(family.to_string()), Some(size))
    }

    #[test]
    fn a_font_description_gives_family_and_size() {
        assert_eq!(parse_font("Cantarell 11"), font("Cantarell", 11.));
        assert_eq!(parse_font("Adwaita Sans Bold 12 @wght=700"), font("Adwaita Sans", 12.));
        assert_eq!(parse_font("Noto Sans Mono Semi-Bold Italic Condensed 10.5"), font("Noto Sans Mono", 10.5));
        assert_eq!(parse_font("DejaVu Sans Medium"), (Some("DejaVu Sans".to_string()), None));
        assert_eq!(parse_font(""), (None, None));
    }

    #[test]
    fn an_icon_comes_from_the_theme_what_it_inherits_or_adwaita() {
        let root = std::env::temp_dir().join(format!("synmux-icons-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let put = |path: &str, text: &str| {
            let at = root.join(path);
            fs::create_dir_all(at.parent().unwrap()).unwrap();
            fs::write(at, text).unwrap();
        };
        let index = |dirs: &str, inherits: &str| format!("[Icon Theme]\nInherits={inherits}\nDirectories={dirs}\n");
        // a loop of Inherits
        put("a/Mine/index.theme", &index("16x16/apps,scalable/ui", "Parent"));
        put("a/Parent/index.theme", &index("symbolic/ui", "Mine"));
        put("b/Adwaita/index.theme", &index("symbolic/ui", "hicolor"));
        put("a/Mine/16x16/apps/window-close-symbolic.svg", "not scalable");
        put("b/Mine/scalable/ui/window-minimize-symbolic.svg", "mine");
        put("a/Parent/symbolic/ui/window-minimize-symbolic.svg", "parent");
        put("a/Parent/symbolic/ui/window-maximize-symbolic.svg", "parent");
        put("a/Parent/symbolic/ui/window-restore-symbolic.svg", &"x".repeat((64 << 10) + 1));
        put("b/Adwaita/symbolic/ui/window-restore-symbolic.svg", "adwaita");
        let bases = [root.join("a"), root.join("b")];
        let found = |path: &str| Some(SharedString::from(root.join(path).to_str().unwrap().to_string()));
        assert_eq!(
            find_icons(&bases, "Mine"),
            [
                found("b/Mine/scalable/ui/window-minimize-symbolic.svg"),
                found("a/Parent/symbolic/ui/window-maximize-symbolic.svg"),
                found("b/Adwaita/symbolic/ui/window-restore-symbolic.svg"),
                None,
            ]
        );
        // a bad name is not looked into
        for bad in ["", ".", "..", "../a/Mine"] {
            let icons = find_icons(&bases, bad);
            assert_eq!(icons, [None, None, found("b/Adwaita/symbolic/ui/window-restore-symbolic.svg"), None], "{bad}");
        }
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn an_unknown_click_action_does_nothing() {
        assert_eq!(Click::of("toggle-maximize"), Click::Maximize);
        assert_eq!(Click::of("lower"), Click::Nothing);
    }
}
