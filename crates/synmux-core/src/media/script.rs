// A .vpy or .avs as a source. source.py reads a .vpy in the filter engine and hands ffmpeg its pictures. ffmpeg opens an
// .avs itself when AviSynth.dll is beside it, so a private folder gets a hard link to both and a wrapper around the
// user's script; on Linux only the wrapper, as ffmpeg is told where the library is. A script is a program: only reading
// a file the user named runs it.
use std::ffi::OsString;
use std::fs::File;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crate::tools::engine::{self, Engine};
use crate::media::files;
use crate::media::probe::{self, Captured};
use crate::convert::run::{self, Control};
use crate::tools::{self, Tools};
use crate::tools::updates;

const NO_ENGINE: &str = "This script needs the filter engine (Settings > Install)";
const OLD_FFMPEG: &str = "This script needs a newer FFmpeg (Settings > Update)";
const NO_AVISYNTH: &str = "This script needs AviSynth+ (Settings > Install)";
pub(crate) const SHARED: &str = "AviSynth scripts need an FFmpeg that is one file, without DLLs beside it";
pub(crate) const CHANGED: &str = "The script changed since it was added: add it again";

/// Held open by its Host: a folder whose marker can be locked belongs to nobody.
const MARKER: &str = "in-use";

/// The script file's size and time.
type Stamp = (u64, Option<SystemTime>);

/// What each script was when it was last listed.
static LISTED: Mutex<Vec<(PathBuf, Stamp)>> = Mutex::new(Vec::new());

/// One script, ready to be read.
pub struct Host {
    script: PathBuf,
    stamp: Stamp,
    by: By,
    /// A .vpy that names an AI plugin.
    ai: bool,
    /// Linux: `info` stopped for the memory of the script's AI model.
    short: AtomicBool,
}

enum By {
    /// A .vpy.
    Engine(Engine),
    /// An .avs.
    AviSynth(Folder),
}

/// Where an .avs is run from; dropping it removes the folder.
struct Folder {
    dir: PathBuf,
    /// The folder ffmpeg runs in.
    run: PathBuf,
    ffmpeg: PathBuf,
    wrapper: PathBuf,
    /// Off Windows, the library its ffmpeg loads.
    library: Option<PathBuf>,
    /// The filter engine whose BestSource is used there: its folder stays while this lives.
    _engine: Option<Engine>,
    marker: Option<File>,
    _held: Vec<Arc<File>>,
}

fn stamp(p: &Path) -> Option<Stamp> {
    let m = std::fs::metadata(p).ok()?;
    Some((m.len(), m.modified().ok()))
}

/// False when the script file is no longer what was listed.
pub(crate) fn as_listed(path: &Path) -> bool {
    let list = LISTED.lock().unwrap_or_else(|e| e.into_inner());
    list.iter().find(|x| x.0 == path).is_none_or(|x| stamp(path) == Some(x.1))
}

fn text(p: &Path) -> Result<&str, String> {
    p.to_str().ok_or_else(|| format!("The path is not valid Unicode: {}", p.display()))
}

fn prepare(e: std::io::Error) -> String {
    format!("Cannot prepare the script: {e}")
}

/// The demuxers are asked for once per ffmpeg.
fn has_demuxer(ffmpeg: &Path, name: &str) -> Result<bool, String> {
    static KNOWN: Mutex<Vec<(PathBuf, String)>> = Mutex::new(Vec::new());
    let mut known = KNOWN.lock().unwrap_or_else(|e| e.into_inner());
    if !known.iter().any(|x| x.0 == ffmpeg) {
        let c = probe::capture(ffmpeg, &["-hide_banner".as_ref(), "-demuxers".as_ref()])?;
        if c.code != 0 {
            return Err("Cannot run ffmpeg".into());
        }
        known.push((ffmpeg.to_path_buf(), c.stdout));
    }
    Ok(known.iter().any(|x| x.0 == ffmpeg && x.1.lines().any(|l| l.split_whitespace().nth(1) == Some(name))))
}

/// Whether this ffmpeg needs DLLs beside it: linked elsewhere it does not start.
pub(crate) fn shared(ffmpeg: &Path) -> bool {
    let files = ffmpeg.parent().and_then(|d| std::fs::read_dir(d).ok());
    files.into_iter().flatten().flatten().any(|e| {
        let n = e.file_name().to_string_lossy().to_lowercase();
        n.starts_with("avcodec-") && n.ends_with(".dll")
    })
}

/// The Visual C++ DLLs beside the AviSynth.dll in use, to go with it on a PC without its own: all or none.
pub(crate) fn runtime_beside(avisynth: &Path, system_has: bool) -> Vec<PathBuf> {
    let files = engine::VCRT_DLLS.map(|d| avisynth.with_file_name(d));
    if system_has || !files.iter().all(|f| f.is_file()) {
        return Vec::new();
    }
    files.to_vec()
}

fn ours(name: &str) -> bool {
    name.split_once('-')
        .is_some_and(|(pid, r)| !pid.is_empty() && pid.bytes().all(|b| b.is_ascii_digit()) && r.len() == 16 && r.bytes().all(|b| b.is_ascii_hexdigit()))
}

/// Removes the folders of processes that are gone.
fn sweep(root: &Path) {
    let Ok(entries) = std::fs::read_dir(root) else { return };
    for e in entries.flatten() {
        let Ok(name) = e.file_name().into_string() else { continue };
        let base = name.strip_suffix(".del");
        let path = e.path();
        if !ours(base.unwrap_or(&name)) || !engine::real_dir(&path) {
            continue;
        }
        let marker = path.join(MARKER);
        if base.is_none() && !marker.is_file() {
            let _ = std::fs::remove_dir(&path); // only when empty
        } else if (base.is_some() || engine::hold(&marker).is_ok()) && updates::no_links(&path) {
            engine::delete_dir(&path);
        }
    }
}

/// A new folder under `root` with its marker held.
fn new_folder(root: &Path) -> std::io::Result<(PathBuf, File)> {
    static N: AtomicU32 = AtomicU32::new(0);
    std::fs::create_dir_all(root)?;
    let mut tries = 0;
    loop {
        let nanos = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_nanos() as u64);
        let random = nanos ^ (N.fetch_add(1, Ordering::Relaxed) as u64) << 48;
        let dir = root.join(format!("{}-{random:016x}", std::process::id()));
        let made = std::fs::create_dir(&dir).and_then(|()| {
            let mut o = std::fs::OpenOptions::new();
            o.write(true).create_new(true);
            #[cfg(windows)]
            std::os::windows::fs::OpenOptionsExt::share_mode(&mut o, 1); // FILE_SHARE_READ
            let marker = o.open(dir.join(MARKER))?;
            // the lock is a second step there, and fails when a sweep came in between
            #[cfg(not(windows))]
            let marker = engine::hold(&dir.join(MARKER)).inspect(|_| drop(marker))?;
            Ok(marker)
        });
        match made {
            Ok(marker) => return Ok((dir, marker)),
            // taken, or swept while still empty
            Err(_) if tries < 3 => tries += 1,
            Err(e) => return Err(e),
        }
    }
}

/// Tells an ffmpeg off Windows where `avisynth` is: it loads the library by its name alone.
pub(crate) fn find_avisynth(ffmpeg: &mut Command, avisynth: &Path) -> Result<(), String> {
    match tools::library_path(ffmpeg, avisynth.parent().unwrap_or(avisynth)) {
        true => Ok(()),
        false => Err("AviSynth scripts need Synmux's tools in a folder without ':'".into()),
    }
}

/// `p` as AviSynth's LoadPlugin can open it: on Windows it knows no letters outside ASCII, which a short name does not
/// have.
pub(crate) fn plain(p: &Path) -> Option<String> {
    if !cfg!(windows) {
        return p.to_str().map(str::to_string);
    }
    let ascii = |p: &Path| p.to_str().filter(|s| s.is_ascii()).map(str::to_string);
    #[cfg(windows)]
    if ascii(p).is_none() {
        use std::os::windows::ffi::{OsStrExt, OsStringExt};
        extern "system" {
            fn GetShortPathNameW(long: *const u16, short: *mut u16, len: u32) -> u32;
        }
        let long: Vec<u16> = p.as_os_str().encode_wide().chain([0]).collect();
        let mut short = [0u16; 1024];
        // SAFETY: `long` ends in a zero and `short` has the length given
        let n = unsafe { GetShortPathNameW(long.as_ptr(), short.as_mut_ptr(), short.len() as u32) } as usize;
        return short.get(..n).filter(|s| !s.is_empty()).and_then(|s| ascii(Path::new(&OsString::from_wide(s))));
    }
    ascii(p)
}

impl Folder {
    fn new(tools: &Tools, script: &Path, run: Option<&Path>) -> Result<Folder, String> {
        if !tools.avisynth.is_file() {
            return Err(NO_AVISYNTH.into());
        }
        if !has_demuxer(&tools.ffmpeg, "avisynth")? {
            return Err(OLD_FFMPEG.into());
        }
        if shared(&tools.ffmpeg) {
            return Err(SHARED.into());
        }
        let engine = if cfg!(windows) { None } else { Engine::find(tools) };
        let bestsource = engine.as_ref().map_or_else(|| tools.bestsource.clone(), Engine::bestsource);
        let plugin = match bestsource.is_file() {
            true => Some(plain(&bestsource).ok_or("AviSynth scripts need Synmux's tools in a folder without accents")?),
            false => None,
        };
        let root = tools.dir().join("scripts");
        sweep(&root);
        let (dir, marker) = new_folder(&root).map_err(prepare)?;
        // from here on a failure removes the folder
        let f = Folder {
            run: run.map_or_else(|| dir.clone(), Path::to_path_buf),
            ffmpeg: if cfg!(windows) { dir.join("ffmpeg.exe") } else { tools.ffmpeg.clone() },
            library: (!cfg!(windows)).then(|| tools.avisynth.clone()),
            _engine: engine,
            wrapper: dir.join("source.avs"),
            dir,
            marker: Some(marker),
            _held: tools.held.clone(),
        };
        if let Some(library) = &f.library {
            // said now, not when it runs
            find_avisynth(&mut Command::new(&f.ffmpeg), library)?;
        } else {
            // without an AviSynth.dll of ours, System32's would load
            let vcrt = runtime_beside(&tools.avisynth, engine::vcrt_in(&engine::system_dir()));
            let vcrt = vcrt.iter().zip(engine::VCRT_DLLS).map(|(from, name)| (from, f.dir.join(name)));
            for (from, to) in [(&tools.ffmpeg, f.ffmpeg.clone()), (&tools.avisynth, f.dir.join("AviSynth.dll"))].into_iter().chain(vcrt) {
                if std::fs::hard_link(from, &to).is_err() {
                    std::fs::copy(from, &to).map_err(prepare)?;
                }
            }
        }
        // no Windows path has one, and AviSynth cannot escape it
        if [script, &f.run, &f.wrapper].iter().any(|p| p.to_string_lossy().contains('"')) || plugin.as_ref().is_some_and(|p| p.contains('"')) {
            return Err("AviSynth scripts cannot be opened from a path with \" in it".into());
        }
        let mut s = plugin.map_or_else(String::new, |p| format!("LoadPlugin(\"{p}\")\n"));
        s += &format!("Import(\"{}\", utf8=true)\n", text(script)?);
        s += &format!("SetWorkingDir(\"{}\")\n", text(&f.run)?);
        // ffmpeg takes gray for full range
        s += "if (last.HasVideo && last.IsY) {\n";
        s += "last.BitsPerComponent == 32 ? ConvertBits(last, 16) : last\n";
        s += "last.Width % 2 == 0 && last.Height % 2 == 0 ? ConvertToYUV420(last) : ConvertToYUV444(last)\n}\nreturn last\n";
        std::fs::write(&f.wrapper, s).map_err(prepare)?;
        Ok(f)
    }
}

impl Host {
    /// `run`: the folder the ffmpeg of an .avs will run in (None: one of its own).
    pub fn open(tools: &Tools, script: &Path, run: Option<&Path>) -> Result<Host, String> {
        let tools = tools.absolute();
        let script = std::path::absolute(script).unwrap_or_else(|_| script.to_path_buf());
        if text(&script)?.chars().any(char::is_control) {
            return Err("The script's path holds control characters".into());
        }
        let stamp = stamp(&script).ok_or("File not found")?;
        let by = match files::script_format(&script).ok_or("Not a script")? {
            "avs" => By::AviSynth(Folder::new(&tools, &script, run)?),
            _ => By::Engine(Engine::find(&tools).ok_or(NO_ENGINE)?),
        };
        let ai = matches!(by, By::Engine(_)) && std::fs::read(&script).is_ok_and(|t| run::has_model(&[], Some(&t)));
        Ok(Host { script, stamp, by, ai, short: AtomicBool::new(false) })
    }

    /// source.py on a .vpy.
    fn reader(&self, engine: &Engine, what: &str) -> Command {
        let time = self.stamp.1.and_then(|t| t.duration_since(UNIX_EPOCH).ok()).map_or(0, |d| d.as_nanos());
        let mut c = engine::engine_command(&engine.dir, &engine.python);
        c.args(["-c", concat!(include_str!("../filters/guard.py"), "\n", include_str!("source.py"))]).arg(&self.script).arg(format!("{}:{time}", self.stamp.0)).arg(what);
        c
    }

    /// What a .vpy is, in source.py's JSON; None: an .avs.
    pub(crate) fn info(&self, ctl: &Control) -> Option<Result<serde_json::Value, String>> {
        let By::Engine(e) = &self.by else { return None };
        Some(run::capture_scoped(ctl, self.reader(e, "info")).and_then(|c| {
            let last = || c.stderr.lines().rfind(|l| !l.trim().is_empty()).unwrap_or("Script: failed").to_string();
            if let Some(m) = run::script_short(self.ai, Some(c.code), c.signal, last) {
                self.short.store(true, Ordering::Relaxed);
                return Err(m);
            }
            match c.code {
                0 => serde_json::from_str(&c.stdout).map_err(|_| "The script cannot be read".into()),
                2 => Err(last()),
                n => Err(format!("Script: crashed with exit code {n}")),
            }
        }))
    }

    pub(crate) fn ai(&self) -> bool {
        self.ai
    }

    pub(crate) fn short(&self) -> bool {
        self.short.load(Ordering::Relaxed)
    }

    /// For a .vpy: ffmpeg's `args` with `-i <the script>` read from stdin instead, and what writes to it.
    pub(crate) fn feed(&self, args: &[OsString]) -> Option<(Vec<OsString>, Command)> {
        let By::Engine(e) = &self.by else { return None };
        let (args, at) = piped(args, &self.script);
        Some((args, self.reader(e, &format!("at={at}"))))
    }

    pub(crate) fn reads(&self, args: &[OsString]) -> bool {
        args.windows(2).any(|w| w[0] == "-i" && w[1] == self.script.as_os_str())
    }

    /// The linked ffmpeg of an .avs, with `-i <the script>` made its wrapper.
    pub(crate) fn command(&self, args: &[OsString]) -> Command {
        let By::AviSynth(f) = &self.by else { unreachable!("a .vpy is fed") };
        let mut c = tools::command(&f.ffmpeg);
        if let Some(library) = &f.library {
            let _ = find_avisynth(&mut c, library); // it was possible in `new`
        }
        // or a script that fails part way only ends the pictures early
        c.arg("-xerror").args(swapped(args, &self.script, &["-f".into(), "avisynth".into(), "-i".into(), f.wrapper.clone().into()]));
        c
    }

    /// Runs the linked ffmpeg of an .avs to the end, or until `ctl` is cancelled.
    pub(crate) fn capture(&self, args: &[OsString], ctl: &Control) -> Result<Captured, String> {
        let mut c = self.command(args);
        if let By::AviSynth(f) = &self.by {
            c.current_dir(&f.run);
        }
        run::capture_scoped(ctl, c)
    }

    pub(crate) fn script(&self) -> &Path {
        &self.script
    }

    pub(crate) fn wrapper(&self) -> Option<&Path> {
        match &self.by {
            By::AviSynth(f) => Some(&f.wrapper),
            By::Engine(_) => None,
        }
    }

    /// False when the script file was written to after `open`.
    pub(crate) fn unchanged(&self) -> bool {
        stamp(&self.script) == Some(self.stamp)
    }

    /// Remembers the script as listed.
    pub(crate) fn listed(&self) {
        let mut list = LISTED.lock().unwrap_or_else(|e| e.into_inner());
        list.retain(|x| x.0 != self.script);
        list.push((self.script.clone(), self.stamp));
    }
}

/// `args` with every `-i <script>` made `input`.
fn swapped(args: &[OsString], script: &Path, input: &[OsString]) -> Vec<OsString> {
    let mut out = Vec::with_capacity(args.len() + 2);
    let mut i = 0;
    while i < args.len() {
        if args[i] == "-i" && args.get(i + 1).is_some_and(|p| p == script.as_os_str()) {
            out.extend_from_slice(input);
            i += 2;
        } else {
            out.push(args[i].clone());
            i += 1;
        }
    }
    out
}

/// `args` with `-i <script>` made y4m on stdin, and the `-ss` before it taken out: stdin starts there.
fn piped(args: &[OsString], script: &Path) -> (Vec<OsString>, String) {
    let mut args = args.to_vec();
    let mut at = "0".to_string();
    if let Some(i) = args.windows(4).position(|w| w[0] == "-ss" && w[2] == "-i" && w[3] == script.as_os_str()) {
        at = args[i + 1].to_string_lossy().into_owned();
        args.drain(i..i + 2);
    }
    (swapped(&args, script, &["-f", "yuv4mpegpipe", "-i", "pipe:0"].map(Into::into)), at)
}

impl Drop for Folder {
    fn drop(&mut self) {
        drop(self.marker.take());
        let mut del = self.dir.clone().into_os_string();
        del.push(".del");
        let del = PathBuf::from(del);
        // a few tries, then the next sweep's
        for _ in 0..5 {
            if engine::delete_dir(&self.dir) || engine::delete_dir(&del) || (!self.dir.exists() && !del.exists()) {
                break;
            }
            std::thread::sleep(Duration::from_millis(200));
        }
    }
}

/// AviSynth's own lines in what ffmpeg said about `wrapper`.
pub(crate) fn error_of(said: &str, wrapper: &Path) -> Option<String> {
    let lines: Vec<&str> = said.lines().map(str::trim).filter(|l| !l.is_empty()).collect();
    let (start, end) = match lines.iter().position(|l| l.contains("Error opening input:")) {
        Some(end) => (lines[..end].iter().rposition(|l| l.starts_with('[')).unwrap_or(0), end),
        None => {
            let start = lines.iter().position(|l| l.starts_with("[in#0"))?;
            (start, lines[start + 1..].iter().position(|l| l.starts_with('[')).map_or(lines.len(), |n| start + 1 + n))
        }
    };
    let block = lines.get(start..end).filter(|b| !b.is_empty())?;
    let first = block[0].split_once("] ").filter(|_| block[0].starts_with('[')).map_or(block[0], |x| x.1);
    let wrapper = wrapper.to_string_lossy();
    let message = std::iter::once(first).chain(block[1..].iter().copied()).filter(|l| !(l.starts_with('(') && l.contains(&*wrapper)));
    Some(message.collect::<Vec<_>>().join(" ").chars().take(400).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn script_messages() {
        let avs = "[in#0 @ 1] Script error: There is no function named 'Nope'.\n(D:/a/b.avs, line 2)\n(C:\\h\\source.avs, line 1)\n[in#0 @ 2] Error opening input: Unknown error\n";
        assert_eq!(error_of(avs, Path::new("C:\\h\\source.avs")).unwrap(), "Script error: There is no function named 'Nope'. (D:/a/b.avs, line 2)");
        assert_eq!(error_of("x.mkv: No such file or directory\n", Path::new("C:\\h\\source.avs")), None);
    }

    #[test]
    fn the_runtime_goes_with_avisynth_only_whole_and_only_without_windows_own() {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).ancestors().nth(2).unwrap().join("build").join("test").join(format!("vcrt-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let avisynth = dir.join("AviSynth.dll");
        for name in engine::VCRT_DLLS {
            assert!(runtime_beside(&avisynth, false).is_empty());
            std::fs::write(dir.join(name), "x").unwrap();
        }
        assert_eq!(runtime_beside(&avisynth, false), engine::VCRT_DLLS.map(|d| dir.join(d)));
        assert!(runtime_beside(&avisynth, true).is_empty());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn only_the_scripts_own_input_is_replaced() {
        let args = |a: &[&str]| a.iter().map(OsString::from).collect::<Vec<_>>();
        let given = args(&["-nostdin", "-ss", "1.5", "-i", "one.vpy", "-i", "other.mkv", "one.vpy"]);
        let (out, at) = piped(&given, Path::new("one.vpy"));
        assert_eq!((out, at.as_str()), (args(&["-nostdin", "-f", "yuv4mpegpipe", "-i", "pipe:0", "-i", "other.mkv", "one.vpy"]), "1.5"));
        let (out, at) = piped(&args(&["-ss", "2", "-i", "other.mkv", "-i", "one.vpy"]), Path::new("one.vpy"));
        assert_eq!((out, at.as_str()), (args(&["-ss", "2", "-i", "other.mkv", "-f", "yuv4mpegpipe", "-i", "pipe:0"]), "0"));
    }
}
