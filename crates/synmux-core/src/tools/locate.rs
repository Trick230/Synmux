// Where the command-line tools are, and how to start one without a console window.
use std::fs::File;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;

use crate::tools::engine::is_id;

#[derive(Clone, Debug)]
pub struct Tools {
    pub ffmpeg: PathBuf,
    pub mkvmerge: PathBuf,
    pub mkvextract: PathBuf,
    pub x264: PathBuf,
    pub x265: PathBuf,
    pub svtav1: PathBuf,
    pub nvencc: PathBuf,
    pub vceencc: PathBuf,
    pub qsvencc: PathBuf,
    pub qaac: PathBuf,
    pub opusenc: PathBuf,
    /// for Dolby Vision and HDR10+; they may not exist
    pub dovi_tool: PathBuf,
    pub hdr10plus_tool: PathBuf,
    /// the AviSynth+ and BestSource libraries, for script sources; they may not exist. On Linux BestSource is the filter
    /// engine's
    pub avisynth: PathBuf,
    pub bestsource: PathBuf,
    /// what `at` was given
    root: PathBuf,
    /// markers of the updates in use: their folders cannot be removed while a clone lives
    pub(crate) held: Vec<Arc<File>>,
}

/// The folder beside mkvmerge with the libraries of MKVToolNix's own Linux build.
pub(crate) const MKV_LIB: &str = "lib";

/// English, as MKVToolNix names it: on Windows by the language alone, elsewhere by the locale.
pub const ENGLISH: &str = if cfg!(windows) { "en" } else { "en_US" };

fn exe(dir: &Path, sub: &str, name: &str) -> PathBuf {
    let file = match name {
        _ if cfg!(windows) => format!("{name}.exe"),
        "NVEncC64" | "VCEEncC64" | "QSVEncC64" => name.trim_end_matches("64").to_lowercase(),
        _ => name.to_string(),
    };
    dir.join(sub).join(file)
}

/// The folder of a tool's own files: `new`, or the older layout's `old` when only that one has all its programs.
fn own<'a>(dir: &Path, new: &'a str, old: &'a str, names: &[&str]) -> &'a str {
    let all = |sub: &str| names.iter().all(|n| exe(dir, sub, n).is_file());
    if !all(new) && all(old) { old } else { new }
}

/// Whether the program is in a folder of the system: nothing is kept beside it, not even by root, who could write there.
pub(crate) fn installed(exe_dir: &Path) -> bool {
    // on macOS also a bundle, which is signed as a whole
    let bundled = || exe_dir.starts_with("/Applications") || exe_dir.components().any(|c| c.as_os_str().as_encoded_bytes().ends_with(b".app"));
    cfg!(not(windows)) && ["/usr", "/opt", "/nix"].iter().any(|d| exe_dir.starts_with(d)) || cfg!(target_os = "macos") && bundled()
}

/// The PATH in which the system's tools are looked for. A program started from the Finder has only the system's, so
/// macOS has Homebrew's folders at its end. Homebrew's plain ffmpeg has no zscale and no libass, and it keeps the one that
/// has, ffmpeg-full, out of the PATH: that one comes first.
pub(crate) fn tool_path() -> std::ffi::OsString {
    let path = std::env::var_os("PATH").unwrap_or_default();
    if !cfg!(target_os = "macos") {
        return path;
    }
    let brew = ["/opt/homebrew/bin", "/usr/local/bin"].map(PathBuf::from);
    let full = ["/opt/homebrew/opt/ffmpeg-full/bin", "/usr/local/opt/ffmpeg-full/bin"].map(PathBuf::from);
    std::env::join_paths(full.into_iter().chain(std::env::split_paths(&path)).chain(brew)).unwrap_or(path)
}

/// Where the tools of a program that cannot have them beside it go: installed, run from a mounted or unpacked AppImage,
/// or in a folder this user cannot write to.
#[cfg(not(windows))]
fn own_place(exe_dir: &Path, temp: &Path, data: Option<PathBuf>) -> Option<PathBuf> {
    use std::os::unix::ffi::OsStrExt;
    let writable = || {
        // SAFETY: a NUL terminated path.
        std::ffi::CString::new(exe_dir.as_os_str().as_bytes()).is_ok_and(|p| unsafe { libc::access(p.as_ptr(), libc::W_OK) } == 0)
    };
    if !installed(exe_dir) && !crate::batch::settings::in_temp(exe_dir, temp) && writable() {
        return None;
    }
    Some(data?.join(if cfg!(target_os = "macos") { "Synmux" } else { "synmux" }).join("tools"))
}

#[cfg(not(windows))]
fn data_dir() -> Option<PathBuf> {
    // a relative one is to be ignored
    let var = |k: &str| std::env::var_os(k).map(PathBuf::from).filter(|p| p.is_absolute());
    if cfg!(target_os = "macos") {
        return Some(var("HOME")?.join("Library/Application Support"));
    }
    var("XDG_DATA_HOME").or_else(|| Some(var("HOME")?.join(".local/share")))
}

impl Tools {
    /// The tools in `dir`.
    pub fn at(dir: &Path) -> Tools {
        let mkv = own(dir, "mkvtoolnix", "mkvtools", &["mkvmerge", "mkvextract"]);
        let one = |new: &str, old: &str, name: &str| exe(dir, own(dir, new, old, &[name]), name);
        Tools {
            ffmpeg: exe(dir, "ffmpeg", "ffmpeg"),
            mkvmerge: exe(dir, mkv, "mkvmerge"),
            mkvextract: exe(dir, mkv, "mkvextract"),
            x264: one("x264", "Video/x264", "x264"),
            x265: one("x265", "Video/x265", "x265"),
            svtav1: one("svtav1", "Video/Av1", "SvtAv1EncApp"),
            nvencc: one("nvencc", "Video/NVEncC", "NVEncC64"),
            vceencc: one("vceencc", "Video/VCEEncC", "VCEEncC64"),
            qsvencc: one("qsvencc", "Video/QSVEncC", "QSVEncC64"),
            // the Windows program everywhere: on Linux it runs in Wine
            qaac: match cfg!(windows) {
                true => one("qaac", "Audio/qaac", "qaac64"),
                false => dir.join("qaac").join("qaac64.exe"),
            },
            opusenc: one("opus", "Audio/opus", "opusenc"),
            dovi_tool: exe(dir, "dovi_tool", "dovi_tool"),
            hdr10plus_tool: exe(dir, "hdr10plus_tool", "hdr10plus_tool"),
            avisynth: dir.join("avisynth").join(match () {
                _ if cfg!(windows) => "AviSynth.dll",
                _ if cfg!(target_os = "macos") => "libavisynth.dylib",
                _ => "libavisynth.so",
            }),
            bestsource: dir.join("bestsource").join("BestSource.dll"),
            root: dir.to_path_buf(),
            held: Vec::new(),
        }
    }

    /// The folder the tools are in (what `at` was given).
    pub fn dir(&self) -> PathBuf {
        self.root.clone()
    }

    /// First existing of $SYNMUX_TOOLS, <exe dir>/tools, then runtime/tools of any ancestor of the exe; off Windows,
    /// a program that is installed or in an AppImage has the user's own folder in place of the last. Updated tools are used in place of the originals;
    /// on macOS, and on Linux without room to install them, what is in none of these is looked for in the PATH.
    pub fn find() -> Tools {
        crate::tools::updates::overlay(Tools::originals())
    }

    fn originals() -> Tools {
        if let Some(d) = std::env::var_os("SYNMUX_TOOLS").map(PathBuf::from).filter(|d| d.is_dir()) {
            return Tools::at(&d);
        }
        let exe_dir = std::env::current_exe().ok().and_then(|p| p.parent().map(Path::to_path_buf)).unwrap_or_default();
        let beside = exe_dir.join("tools");
        if beside.is_dir() {
            return Tools::at(&beside);
        }
        // above an AppImage is /tmp, where anyone could put programs for this one to run
        let own = cfg!(not(windows)) && (installed(&exe_dir) || crate::batch::settings::in_temp(&exe_dir, &std::env::temp_dir()));
        for a in exe_dir.ancestors().filter(|_| !own) {
            let d = a.join("runtime").join("tools");
            if d.is_dir() {
                return Tools::at(&d);
            }
        }
        #[cfg(not(windows))]
        if let Some(d) = own_place(&exe_dir, &std::env::temp_dir(), data_dir()) {
            return Tools::at(&d);
        }
        Tools::at(&beside)
    }

    /// Names (file names) of the tools that are not there.
    pub fn missing(&self) -> Vec<String> {
        // qaac is optional, a card's encoder program is of no use without the card, and on Linux none has the
        // 5fish SVT-AV1: those that are asked for say so themselves
        let windows = [&self.svtav1].into_iter().filter(|_| cfg!(windows));
        [&self.ffmpeg, &self.mkvmerge, &self.mkvextract, &self.x264, &self.x265]
            .into_iter()
            .chain(windows)
            .chain([&self.opusenc, &self.dovi_tool, &self.hdr10plus_tool])
            .filter(|p| !p.exists())
            .map(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default())
            .collect()
    }

    /// The subset of `missing` without which no job can run (the encoders are checked per job).
    pub fn missing_required(&self) -> Vec<String> {
        [&self.ffmpeg, &self.mkvmerge, &self.mkvextract]
            .iter()
            .filter(|p| !p.exists())
            .map(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default())
            .collect()
    }

    /// Points the programs that are not in the tools folder at the system's own, where `path` (the PATH) has them.
    /// Not SVT-AV1: the options used are those of the 5fish build, which the usual one refuses.
    pub(crate) fn or_system(&mut self, path: &std::ffi::OsStr) {
        let program = |f: &PathBuf| {
            #[cfg(unix)]
            let runs = |m: &std::fs::Metadata| std::os::unix::fs::PermissionsExt::mode(&m.permissions()) & 0o111 != 0;
            #[cfg(not(unix))]
            let runs = |_: &std::fs::Metadata| true;
            std::fs::metadata(f).is_ok_and(|m| m.is_file() && runs(&m))
        };
        let programs = [
            &mut self.ffmpeg, &mut self.mkvmerge, &mut self.mkvextract, &mut self.x264, &mut self.x265,
            &mut self.nvencc, &mut self.vceencc, &mut self.qsvencc, &mut self.opusenc, &mut self.dovi_tool, &mut self.hdr10plus_tool,
        ];
        for p in programs.into_iter().filter(|p| !p.is_file()) {
            let Some(name) = p.file_name() else { continue };
            // a relative entry would mean another folder for each child
            if let Some(found) = std::env::split_paths(path).filter(|d| d.is_absolute()).map(|d| d.join(name)).find(program) {
                *p = found;
            }
        }
    }

    /// The same tools with absolute paths, so they still resolve when a child runs in another folder.
    pub fn absolute(&self) -> Tools {
        let a = |p: &PathBuf| std::path::absolute(p).unwrap_or_else(|_| p.clone());
        Tools {
            ffmpeg: a(&self.ffmpeg),
            mkvmerge: a(&self.mkvmerge),
            mkvextract: a(&self.mkvextract),
            x264: a(&self.x264),
            x265: a(&self.x265),
            svtav1: a(&self.svtav1),
            nvencc: a(&self.nvencc),
            vceencc: a(&self.vceencc),
            qsvencc: a(&self.qsvencc),
            qaac: a(&self.qaac),
            opusenc: a(&self.opusenc),
            dovi_tool: a(&self.dovi_tool),
            hdr10plus_tool: a(&self.hdr10plus_tool),
            avisynth: a(&self.avisynth),
            bestsource: a(&self.bestsource),
            root: a(&self.root),
            held: self.held.clone(),
        }
    }
}

/// What a program said without its colours: rigaya's encoders write them into a pipe too, off Windows.
pub(crate) fn without_colours(said: &str) -> std::borrow::Cow<'_, str> {
    if !said.contains("\x1b[") {
        return said.into();
    }
    let mut parts = said.split("\x1b[");
    let first = parts.next().unwrap_or_default().to_string();
    // "31mFailed": the numbers and the letter that ends them
    parts.fold(first, |all, p| all + p.trim_start_matches(|c: char| c.is_ascii_digit() || c == ';').get(1..).unwrap_or_default()).into()
}

/// A program every system has: Windows keeps its own in the system folder.
pub(crate) fn system_command(name: &str) -> Command {
    match cfg!(windows) {
        true => command(&crate::tools::engine::system_dir().join(format!("{name}.exe"))),
        false => command(Path::new(name)),
    }
}

/// Where the user puts Apple's DLLs for this qaac: one folder for all the versions the app installs, else beside
/// the exe.
pub fn apple_dir(exe: &Path) -> PathBuf {
    let version = exe.parent().filter(|bin| bin.file_name().is_some_and(|n| n == "bin")).and_then(Path::parent);
    let installed = version.filter(|v| v.file_name().and_then(|n| n.to_str()).is_some_and(is_id));
    match installed.and_then(Path::parent) {
        Some(tool) => tool.join("QTfiles64"),
        None => exe.with_file_name("QTfiles64"),
    }
}

/// Puts `dir` before the folders where `c` looks for its libraries off Windows; false when its path has a ':'.
pub(crate) fn library_path(c: &mut Command, dir: &Path) -> bool {
    let name = if cfg!(target_os = "macos") { "DYLD_LIBRARY_PATH" } else { "LD_LIBRARY_PATH" };
    let set = std::env::var_os(name).unwrap_or_default();
    let set = std::env::split_paths(&set).filter(|p| !p.as_os_str().is_empty());
    std::env::join_paths(std::iter::once(dir.to_path_buf()).chain(set)).map(|all| c.env(name, all)).is_ok()
}

/// The folder, in qaac's, of the Wine that Synmux fetches on Linux. A newer pin has to deal with the old one's folder:
/// nothing else looks for it.
pub(crate) const WINE_DIR: &str = "wine-11.23";

/// That Wine, when it is there for this qaac. Its folder is made whole or not at all, its prefix inside.
pub(crate) fn our_wine(qaac: &Path) -> Option<PathBuf> {
    let qaac = std::path::absolute(qaac).unwrap_or_else(|_| qaac.to_path_buf());
    let at = apple_dir(&qaac).with_file_name(WINE_DIR);
    (cfg!(target_os = "linux") && at.join("bin").join("wine").is_file()).then_some(at)
}

/// Whether there is a Wine to run this qaac in: ours or the system's. Windows needs none.
pub(crate) fn wine_ready(qaac: &Path) -> bool {
    cfg!(windows) || our_wine(qaac).is_some() || crate::tools::updates::need(&["wine"]).is_ok()
}

/// What Wine is run with, its folder for Windows being `prefix`.
#[cfg(not(windows))]
pub(crate) fn wine_env(c: &mut Command, prefix: &Path) {
    c.env("WINEPREFIX", prefix)
        .env("WINEDEBUG", "-all")
        // no offers to download Mono and Gecko, no entries in the menus
        .env("WINEDLLOVERRIDES", "mscoree,mshtml,winemenubuilder.exe=")
        .env_remove("DISPLAY")
        .env_remove("WAYLAND_DISPLAY")
        // another Wine's own programs and libraries
        .env_remove("WINELOADER")
        .env_remove("WINESERVER")
        .env_remove("WINEDLLPATH")
        // win32 would make a folder that cannot run qaac64
        .env_remove("WINEARCH")
        // Wine 9 does not start with it set
        .env_remove("TMPDIR");
}

/// qaac, a Windows program, in Wine; it finds Apple's DLLs through WINEPATH.
#[cfg(not(windows))]
fn in_wine(exe: &Path) -> Command {
    let exe = std::path::absolute(exe).unwrap_or_else(|_| exe.to_path_buf());
    let apple = apple_dir(&exe);
    let mut path = std::ffi::OsString::from("Z:");
    path.push(&apple);
    // the system's gets a folder of its own: the user's Wine is not touched
    let (program, prefix) = match our_wine(&exe) {
        Some(ours) => (ours.join("bin").join("wine"), ours.join("prefix")),
        None => (PathBuf::from("wine"), apple.with_file_name("wine")),
    };
    let mut c = Command::new(program);
    c.arg(&exe).env("WINEPATH", path);
    wine_env(&mut c, &prefix);
    c
}

/// A command that opens no console window.
pub fn command(exe: &Path) -> Command {
    #[cfg(not(windows))]
    let mut c = match exe.file_name().is_some_and(|n| n == "qaac64.exe") {
        true => in_wine(exe),
        false => Command::new(exe),
    };
    // MKVToolNix's own build brings its libraries, and nothing in it says where they are
    #[cfg(not(windows))]
    if exe.file_name().is_some_and(|n| n == "mkvmerge" || n == "mkvextract") {
        let lib = std::path::absolute(exe).unwrap_or_else(|_| exe.to_path_buf()).with_file_name(MKV_LIB);
        if lib.is_dir() {
            library_path(&mut c, &lib);
            // without it names with accents are not found on a system that has set no language
            c.env("LC_ALL", "C.UTF-8");
        }
        // on macOS the system's own too: a program started from the Finder has no language set
        if cfg!(target_os = "macos") {
            c.env("LC_ALL", "en_US.UTF-8");
        }
    }
    #[cfg(windows)]
    let mut c = Command::new(exe);
    // qaac looks for Apple's DLLs in the PATH
    #[cfg(windows)]
    if exe.file_stem().is_some_and(|n| n.eq_ignore_ascii_case("qaac64")) {
        let path = std::env::var_os("PATH").unwrap_or_default();
        if let Ok(path) = std::env::join_paths(std::iter::once(apple_dir(exe)).chain(std::env::split_paths(&path))) {
            c.env("PATH", path);
        }
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        c.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    // a child does not keep blocked the signals that Synmux blocks to wait for them
    #[cfg(not(windows))]
    // SAFETY: only system calls that are allowed between fork and exec, on a mask made there.
    unsafe {
        use std::os::unix::process::CommandExt;
        c.pre_exec(|| {
            let mut none: libc::sigset_t = std::mem::zeroed();
            libc::sigemptyset(&mut none);
            libc::sigprocmask(libc::SIG_SETMASK, &none, std::ptr::null_mut());
            Ok(())
        });
    }
    c
}

#[cfg(all(test, not(windows)))]
mod tests {
    use super::*;

    #[test]
    fn colours_are_taken_out() {
        assert_eq!(without_colours("\x1b[31mFailed\n\x1b[39;1mto load\x1b[0m"), "Failed\nto load");
        assert_eq!(without_colours("[31m] plain"), "[31m] plain");
        assert_eq!(without_colours("cut \x1b[é"), "cut ");
    }

    #[test]
    fn an_installed_program_keeps_its_tools_in_the_users_folder() {
        use std::os::unix::fs::PermissionsExt;
        let root = std::env::temp_dir().join(format!("synmux-own-place-{}", std::process::id()));
        let (exe, temp, data) = (root.join("app"), root.join("temp"), root.join("data"));
        for d in [&exe, &temp.join("mount")] {
            std::fs::create_dir_all(d).unwrap();
        }
        let place = |exe: &Path| own_place(exe, &temp, Some(data.clone()));
        let own = Some(data.join(if cfg!(target_os = "macos") { "Synmux/tools" } else { "synmux/tools" }));
        assert_eq!(place(&exe), None);
        assert_eq!(place(Path::new("/usr/bin")), own);
        assert_eq!(place(Path::new("/opt/synmux")), own);
        assert_eq!(place(&temp.join("mount")), own);
        assert_eq!(own_place(Path::new("/usr/bin"), &temp, None), None);
        std::fs::set_permissions(&exe, PermissionsExt::from_mode(0o555)).unwrap();
        // SAFETY: a plain call. root writes anywhere
        if unsafe { libc::geteuid() } != 0 {
            assert_eq!(place(&exe), own);
        }
        std::fs::set_permissions(&exe, PermissionsExt::from_mode(0o755)).unwrap();
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn what_is_not_in_the_tools_folder_comes_from_the_path() {
        let dir = std::env::temp_dir().join(format!("synmux-locate-{}", std::process::id()));
        let put = |f: &str| {
            let p = dir.join(f);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(&p, "").unwrap();
            std::fs::set_permissions(&p, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
            p
        };
        let (own, x264, vce) = (put("tools/ffmpeg/ffmpeg"), put("b/x264"), put("b/vceencc"));
        put("a/ffmpeg");
        put("a/SvtAv1EncApp");
        std::fs::create_dir_all(dir.join("a/x264")).unwrap(); // a folder is no program
        std::fs::write(dir.join("a/vceencc"), "").unwrap(); // nor is what cannot run
        let mut t = Tools::at(&dir.join("tools"));
        t.or_system(&std::env::join_paths([Path::new("relative"), &dir.join("a"), &dir.join("b")]).unwrap());
        assert_eq!((&t.ffmpeg, &t.x264, &t.vceencc), (&own, &x264, &vce));
        assert_eq!(t.x265, dir.join("tools/x265/x265"));
        assert_eq!(t.missing(), ["mkvmerge", "mkvextract", "x265", "opusenc", "dovi_tool", "hdr10plus_tool"]);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
