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
    /// AviSynth.dll and BestSource.dll, for script sources; they may not exist
    pub avisynth: PathBuf,
    pub bestsource: PathBuf,
    /// what `at` was given
    root: PathBuf,
    /// markers of the updates in use: their folders cannot be removed while a clone lives
    pub(crate) held: Vec<Arc<File>>,
}

/// English, as MKVToolNix names it: on Windows by the language alone, elsewhere by the locale.
pub const ENGLISH: &str = if cfg!(windows) { "en" } else { "en_US" };

fn exe(dir: &Path, sub: &str, name: &str) -> PathBuf {
    let file = if cfg!(windows) { format!("{name}.exe") } else { name.to_string() };
    dir.join(sub).join(file)
}

/// The folder of a tool's own files: `new`, or the older layout's `old` when only that one has all its programs.
fn own<'a>(dir: &Path, new: &'a str, old: &'a str, names: &[&str]) -> &'a str {
    let all = |sub: &str| names.iter().all(|n| exe(dir, sub, n).is_file());
    if !all(new) && all(old) { old } else { new }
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
            qaac: one("qaac", "Audio/qaac", "qaac64"),
            opusenc: one("opus", "Audio/opus", "opusenc"),
            dovi_tool: exe(dir, "dovi_tool", "dovi_tool"),
            hdr10plus_tool: exe(dir, "hdr10plus_tool", "hdr10plus_tool"),
            avisynth: dir.join("avisynth").join("AviSynth.dll"),
            bestsource: dir.join("bestsource").join("BestSource.dll"),
            root: dir.to_path_buf(),
            held: Vec::new(),
        }
    }

    /// The folder the tools are in (what `at` was given).
    pub fn dir(&self) -> PathBuf {
        self.root.clone()
    }

    /// First existing of $SYNMUX_TOOLS, <exe dir>/tools, then runtime/tools of any ancestor of the exe. Updated tools
    /// are used in place of the originals.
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
        for a in exe_dir.ancestors() {
            let d = a.join("runtime").join("tools");
            if d.is_dir() {
                return Tools::at(&d);
            }
        }
        Tools::at(&beside)
    }

    /// Names (file names) of the tools that are not there.
    pub fn missing(&self) -> Vec<String> {
        [&self.ffmpeg, &self.mkvmerge, &self.mkvextract, &self.x264, &self.x265, &self.svtav1, &self.nvencc, &self.qaac, &self.opusenc]
            .iter()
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

/// A command that opens no console window.
pub fn command(exe: &Path) -> Command {
    #[allow(unused_mut)]
    let mut c = Command::new(exe);
    // qaac looks for Apple's DLLs in the PATH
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
    // a child does not keep blocked the signals that synmux-cli blocks to wait for them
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
