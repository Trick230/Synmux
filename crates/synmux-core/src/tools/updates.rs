// Updates of the command-line tools, in each tool's folder: each version is a new folder, used only after its
// sha256 matched and it passed its self-test. The files put in the tools folder by
// hand are never touched. `Tool::managed` says which are installed here.
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use serde_json::Value;

use crate::convert::encode;
use crate::tools::engine;
use crate::tools::engine::{
    busy, curl, delete_dir, free_space, hex64, hold, is_id, new_dir, now, real_dir, reparse, save_state, sha256_hex,
    tail, unpack_vcrt, value, write_synced, Done, Error, Real, Steps, DAY, MIN, PASSED, VCRT_DLLS,
    VCRT_FILE, VCRT_URL,
};
use crate::media::model::{Color, Content, Mastering, RateMode, VideoCodec};
use crate::media::probe;
use crate::convert::run::{self, Control};
use crate::media::script;
use crate::tools::{self, Tools};

mod apple;
mod checks;
mod list;
mod sites;
#[cfg(target_os = "linux")]
mod wine;

pub(crate) use checks::graphics;
pub use apple::apple_files;
#[cfg(target_os = "linux")]
pub(crate) use wine::SHA256 as WINE_SHA256;
pub use list::{cpu, Cpu, Tool};
use list::{DECODERS, ENCODERS, FILTERS};
use sites::{
    from_id, github, libopus, mkv_appimages, mkv_date, mkv_sha, mkv_versions, number, old_enough, version_in, zsync_sha1,
    Candidate,
};

const MARKER: &str = "synmux-tool.txt";
const ORIGINAL: &str = "original";
const AGE: u64 = 3 * DAY;
const LIST_MAX: u64 = 20_000_000;
const MKV_MAX: u64 = 100_000_000;
/// What installing one tool needs: its download, unpacked, beside the version in use.
const TOOLS_FREE_NEEDED: u64 = 1 << 30;
const VCRT_MAX: u64 = 8_000_000;
/// Far more than qaac's programs take unpacked.
#[cfg(not(windows))]
const QAAC_MAX: u64 = 100_000_000;
const MKV_URL: &str = "https://mkvtoolnix.download/windows/releases/";
const MKV_LINUX_URL: &str = "https://mkvtoolnix.download/appimage/";
const MKV_MAC_URL: &str = "https://mkvtoolnix.download/macos/releases/";
/// What MKVToolNix's programs load from the folder `libs` beside them on macOS.
const MAC_QT: &str = "libQt6Core.6.dylib";
#[cfg(any(target_os = "macos", all(test, unix)))]
const MOUNT_TIME: Duration = Duration::from_secs(2 * 60);
#[cfg(any(target_os = "macos", all(test, unix)))]
const DETACH_TIME: Duration = Duration::from_secs(10);
const DOWNLOAD_TIME: Duration = Duration::from_secs(30 * 60);
const UNPACK_TIME: Duration = Duration::from_secs(10 * 60);
/// Off Windows it may have to set up Wine first.
const CHECK_TIME: Duration = Duration::from_secs(if cfg!(windows) { 10 } else { 60 });
const WINE_TIME: Duration = Duration::from_secs(5 * 60);
const NO_GPU: &str = "NVEncC cannot be tested without an NVIDIA GPU";
const NO_DEMUXER: &str = "The FFmpeg in use cannot open AviSynth scripts: update it first";
const NO_AVISYNTH: &str = "AviSynth+ is needed to test BestSource: install it first";
const OLD_AVISYNTH: &str = "AviSynth+ has no Visual C++ files, which it needs to test BestSource: update it first";
const ACCENTS: &str = "AviSynth scripts need Synmux's tools in a folder without accents";
pub const NO_SVT: &str = "SVT-AV1 needs a processor with AVX2. Choose x265 instead.";
pub const NEWER_X265: &str = "x265 is for a newer processor: update it in Settings";
/// STATUS_ILLEGAL_INSTRUCTION
const BAD_INSTRUCTION: i32 = 0xC000_001D_u32 as i32;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// The daily check: only what is installed and due.
    Check,
    /// A click: what is installed, except what failed its self-test.
    All,
    /// A click that also installs the standard tools that are missing.
    Install,
    /// A click on one tool: that one even so.
    One(Tool),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Outcome {
    UpToDate,
    Updated { version: String },
    /// The newest version is one that failed its self-test.
    Skipped,
    NotInstalled,
    /// The user's own build, whose version cannot be read: only a click replaces it.
    Own,
    Failed(String),
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Report {
    /// Another window is updating the tools: nothing was done.
    pub busy: bool,
    pub tools: Vec<(Tool, Outcome)>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Item {
    pub tool: Tool,
    pub name: &'static str,
    pub present: bool,
    /// "" when it cannot be read.
    pub version: String,
    pub status: Status,
    /// When the source last answered; 0: never.
    pub asked: u64,
    /// qaac only: Apple's DLLs are not there for it.
    pub needs_files: bool,
    /// qaac on Linux only: there is no Wine for it, neither ours nor the system's.
    pub needs_wine: bool,
    /// The one in use is the system's own.
    pub system: bool,
    /// The PC has the graphics it is for.
    pub card: bool,
}

/// Whether the version in use is the newest, as far as the last check knows.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Status {
    Unknown,
    Current,
    Newer(String),
    /// The newest version is one that failed its self-test.
    Skipped(String),
    /// x265 built for a processor this one is not: it cannot run here.
    Misfit,
}

// ---------- what is installed ----------

fn updates_root(tools: &Tools) -> PathBuf {
    let d = tools.dir();
    std::path::absolute(&d).unwrap_or(d)
}

/// The folder of a tool's updates in `root`: <root>/<tool>, or an older install's <root>/updates/<tool> as long as
/// the first holds none.
fn tool_dir(root: &Path, tool: Tool) -> PathBuf {
    let name = tool.spec().dir;
    let (new, old) = (root.join(name), root.join("updates").join(name));
    let install = |e: std::fs::DirEntry| e.file_name().to_str().is_some_and(is_id) && e.path().join(MARKER).is_file();
    let used = || new.join("state.txt").is_file() || std::fs::read_dir(&new).into_iter().flatten().flatten().any(install);
    if old.is_dir() && !used() { old } else { new }
}

/// The tools the user put there.
fn originals(tools: &Tools) -> Tools {
    Tools::at(&tools.dir()).absolute()
}

/// Size and time of the user's own file; "" when a program of the tool is not there.
fn stamp(tool: Tool, originals: &Tools) -> String {
    let files = tool.files(originals);
    if tool.is_dll() || !files.iter().all(|p| p.is_file()) {
        return String::new();
    }
    let Ok(m) = std::fs::metadata(&files[0]) else { return String::new() };
    let time = m.modified().ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map_or(0, |d| d.as_nanos());
    format!("{}:{time}", m.len())
}

/// Whether two stamps are of the same file: exFAT and zip keep times to 2 s only.
fn same_stamp(a: &str, b: &str) -> bool {
    let parts = |s: &str| s.split_once(':').and_then(|(len, time)| Some((len.to_string(), time.parse::<u128>().ok()?)));
    a == b || matches!((parts(a), parts(b)), (Some(a), Some(b)) if a.0 == b.0 && a.1.abs_diff(b.1) <= 2_000_000_000)
}

/// How many failed hashes `State::skip` keeps.
const SKIP_MAX: usize = 8;

/// `skip` is the hashes that failed, comma separated, the newest last.
fn skips(skip: &str, sha: &str) -> bool {
    skip.split(',').any(|h| h == sha)
}

fn add_skip(skip: &mut String, sha: &str) {
    let mut all: Vec<&str> = skip.split(',').filter(|h| !h.is_empty() && *h != sha).collect();
    all.push(sha);
    *skip = all[all.len().saturating_sub(SKIP_MAX)..].join(",");
}

#[derive(Clone, Debug, Default, PartialEq)]
struct State {
    /// an id, "original" or ""
    current: String,
    checked: u64,
    retry_after: u64,
    skip: String,
    current_sha256: String,
    original_stamp: String,
    original_version: String,
    /// The last check the source answered, the newest usable version it found and that one's `Candidate::sha256`.
    asked: u64,
    latest: String,
    latest_sha256: String,
    /// x265 only: the processor of the last answered check.
    cpu: String,
}

impl State {
    fn parse(text: &str) -> State {
        let s = |k| value(text, k).unwrap_or_default().to_string();
        let id = |k| Some(s(k)).filter(|v| is_id(v) || v == ORIGINAL).unwrap_or_default();
        let n = |k| s(k).parse().unwrap_or(0);
        State {
            current: id("current"),
            checked: n("checked"),
            retry_after: n("retry_after"),
            skip: s("skip"),
            current_sha256: s("current_sha256"),
            original_stamp: s("original_stamp"),
            original_version: s("original_version"),
            asked: n("asked"),
            latest: s("latest"),
            latest_sha256: s("latest_sha256"),
            cpu: s("cpu"),
        }
    }

    fn text(&self) -> String {
        format!(
            "current={}\nchecked={}\nretry_after={}\nskip={}\ncurrent_sha256={}\noriginal_stamp={}\noriginal_version={}\nasked={}\nlatest={}\nlatest_sha256={}\ncpu={}\n",
            self.current,
            self.checked,
            self.retry_after,
            self.skip,
            self.current_sha256,
            self.original_stamp,
            self.original_version,
            self.asked,
            self.latest,
            self.latest_sha256,
            self.cpu
        )
    }
}

fn read_state(dir: &Path) -> std::io::Result<State> {
    match std::fs::read(dir.join("state.txt")) {
        Ok(b) => Ok(State::parse(&String::from_utf8_lossy(&b))),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(State::default()),
        Err(e) => Err(e),
    }
}

/// Whether `id` is a whole install of the tool.
fn has(dir: &Path, tool: Tool, id: &str) -> bool {
    let folder = dir.join(id);
    let mut tools = Tools::at(dir);
    tool.set(&mut tools, &folder.join("bin"));
    is_id(id)
        && real_dir(&folder)
        && folder.join(MARKER).is_file()
        && folder.join(PASSED).is_file()
        && real_dir(&folder.join("bin"))
        && tool.files(&tools).iter().all(|p| p.is_file())
        && (!cfg!(target_os = "macos") || tool != Tool::Mkvtoolnix || folder.join("bin").join("libs").join(MAC_QT).is_file())
}

fn passed(dir: &Path, id: &str, key: &str) -> String {
    let text = std::fs::read_to_string(dir.join(id).join(PASSED)).unwrap_or_default();
    value(&text, key).unwrap_or_default().to_string()
}

#[derive(Clone, Debug, PartialEq)]
enum Use {
    Update(String),
    Original,
    Nothing,
}

/// What is used: the current update, unless the user's own file changed since it was last looked at; else that
/// file; else the newest update there is.
fn choose(dir: &Path, tool: Tool, s: &State, stamp: &str) -> Use {
    if has(dir, tool, &s.current) && (stamp.is_empty() || same_stamp(stamp, &s.original_stamp)) {
        return Use::Update(s.current.clone());
    }
    if !stamp.is_empty() {
        return Use::Original;
    }
    let newest = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| e.file_name().into_string().ok())
        .filter(|n| has(dir, tool, n))
        .max();
    newest.map_or(Use::Nothing, Use::Update)
}

/// An x265 update built for another processor than this one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Misfit {
    CannotRun,
    Slower,
}

fn misfit(dir: &Path, tool: Tool, used: &Use, cpu: Cpu) -> Option<Misfit> {
    let Use::Update(id) = used else { return None };
    // the Linux build is one for all processors
    if tool != Tool::X265 || !cfg!(windows) {
        return None;
    }
    match Cpu::named(&passed(dir, id, "build")) {
        Some(build) if build.rank() > cpu.rank() => Some(Misfit::CannotRun),
        Some(build) if build.rank() < cpu.rank() => Some(Misfit::Slower),
        Some(_) => None,
        // installed by an older Synmux: only AVX2 is sure to run what it fetched
        None => (cpu != Cpu::Avx2).then_some(Misfit::CannotRun),
    }
}

/// The folder of the update `exe` is in, when Synmux installed it.
fn install_of(exe: &Path) -> Option<&Path> {
    exe.parent()?.parent().filter(|d| d.join(MARKER).is_file())
}

/// Whether `exe` is an update with no build recorded, which Settings offers to replace on `cpu`.
#[doc(hidden)]
pub fn offers_update(exe: &Path, cpu: Cpu) -> bool {
    let build = |d: &Path| value(&std::fs::read_to_string(d.join(PASSED)).unwrap_or_default(), "build").and_then(Cpu::named);
    cfg!(windows) && cpu != Cpu::Avx2 && install_of(exe).is_some_and(|d| build(d).is_none())
}

/// Whether the x265 at `exe` is an update built for more than `cpu` has.
#[doc(hidden)]
pub fn needs_newer(exe: &Path, cpu: Cpu) -> bool {
    let text = install_of(exe).and_then(|d| std::fs::read_to_string(d.join(PASSED)).ok()).unwrap_or_default();
    value(&text, "build").and_then(Cpu::named).is_some_and(|build| build.rank() > cpu.rank())
}

fn due(s: &State, tool: Tool, used: &Use, cannot_run: bool, cpu: Cpu, now: u64) -> bool {
    // the folder came to this processor since the last answer: at once
    if cannot_run && s.cpu != cpu.name() {
        return true;
    }
    let installed = match used {
        Use::Update(id) if !cannot_run => from_id(id),
        _ => None,
    };
    // a time further ahead than any gap is from a clock that was wrong
    let ahead = now + 31 * DAY;
    *used != Use::Nothing
        && now.abs_diff(s.checked) > DAY
        && (now >= s.retry_after || s.retry_after > ahead)
        && installed.is_none_or(|t| now >= t + tool.spec().gap * DAY || t > ahead)
}

/// An installed update without the DLLs it needs, on a PC that has none of its own.
fn lacks_vcrt(dir: &Path, tool: Tool, used: &Use, cpu: Cpu, has_vcrt: bool) -> bool {
    let Use::Update(id) = used else { return false };
    !has_vcrt
        && tool.needs_vcrt()
        // SVT-AV1 cannot run without AVX2 either way
        && (tool != Tool::SvtAv1 || cpu == Cpu::Avx2)
        && VCRT_DLLS.iter().any(|d| !dir.join(id).join("bin").join(d).is_file())
}

/// Moves the unpacked DLLs into `bin`, each on disk first, so it is whole or absent; a file already there stays.
fn add_dlls(from: &Path, bin: &Path) -> std::io::Result<()> {
    for dll in VCRT_DLLS {
        let to = bin.join(dll);
        if !to.exists() {
            let from = from.join(dll);
            std::fs::OpenOptions::new().write(true).open(&from)?.sync_all()?;
            rename_held(&from, &to)?;
        }
    }
    Ok(())
}

/// Puts a program on disk. Windows syncs only what is open for writing; the others refuse that ("Text file busy") while
/// the program runs, and for some ms after it has ended.
fn sync_program(path: &Path) -> std::io::Result<()> {
    std::fs::OpenOptions::new().read(true).write(cfg!(windows)).open(path)?.sync_all()
}

/// Whether the system's programs stand in for the tools that are not in the folder: on macOS, and on Linux where there
/// is no room to install them.
fn uses_system(free: Option<u64>) -> bool {
    cfg!(target_os = "macos") || !cfg!(windows) && free.is_some_and(|n| n < TOOLS_FREE_NEEDED)
}

/// Points each tool at its current update and keeps that folder from being removed. What is in neither place may be the
/// system's (`uses_system`).
#[doc(hidden)]
pub fn overlay(tools: Tools) -> Tools {
    overlay_with(tools, &Real)
}

fn overlay_with(mut tools: Tools, steps: &dyn Steps) -> Tools {
    let root = updates_root(&tools);
    let own = originals(&tools);
    for tool in Tool::ALL.into_iter().filter(|t| t.managed()) {
        let dir = tool_dir(&root, tool);
        let stamp = stamp(tool, &own);
        // a second look: an update may have replaced the state and removed the folder in between
        for _ in 0..2 {
            let Use::Update(id) = choose(&dir, tool, &read_state(&dir).unwrap_or_default(), &stamp) else { break };
            if let Ok(marker) = hold(&dir.join(&id).join(MARKER)) {
                tool.set(&mut tools, &dir.join(&id).join("bin"));
                tools.held.push(Arc::new(marker));
                break;
            }
        }
    }
    // the folder may not be there yet
    let free = root.ancestors().find(|d| d.exists()).and_then(|d| steps.free_space(d));
    if uses_system(free) {
        tools.or_system(&tools::tool_path());
    }
    tools
}

/// Whether the daily check has something to do: a tool to look up, or old versions to remove.
pub fn check_due(tools: &Tools) -> bool {
    check_due_for(tools, cpu(), Real.has_vcrt())
}

#[doc(hidden)]
pub fn check_due_for(tools: &Tools, cpu: Cpu, has_vcrt: bool) -> bool {
    let root = updates_root(tools);
    let own = originals(tools);
    Tool::ALL.into_iter().filter(|t| t.managed()).any(|tool| {
        let dir = tool_dir(&root, tool);
        read_state(&dir).is_ok_and(|s| {
            let used = choose(&dir, tool, &s, &stamp(tool, &own));
            let cannot_run = misfit(&dir, tool, &used, cpu) == Some(Misfit::CannotRun);
            due(&s, tool, &used, cannot_run, cpu, now())
                || (lacks_vcrt(&dir, tool, &used, cpu, has_vcrt) && now().abs_diff(s.checked) > DAY)
                || !leftovers(&dir, tool, &s).is_empty()
        })
    })
}

/// Removes the old versions, once the caller no longer holds them.
pub fn clean(tools: &Tools) {
    let root = updates_root(tools);
    if !root.is_dir() {
        return;
    }
    let Ok(Some(_lock)) = busy(&root) else { return };
    let older = root.join("updates");
    let _older = match older.is_dir() {
        true => match busy(&older) {
            Ok(Some(lock)) => Some(lock),
            _ => return,
        },
        false => None,
    };
    // before the old versions go; a copy that fails leaves them, as `leftovers` keeps what is only there
    let _ = share_apple_files(&overlay(originals(tools)).qaac, &tool_dir(&root, Tool::Qaac));
    for tool in Tool::ALL.into_iter().filter(|t| t.managed()) {
        let dir = tool_dir(&root, tool);
        if let Ok(s) = read_state(&dir) {
            for p in leftovers(&dir, tool, &s) {
                delete_dir(&p);
            }
        }
    }
}

fn status(tool: Tool, s: &State, used: &Use, version: &str, cannot_run: bool) -> (Status, u64) {
    if *used == Use::Nothing {
        return (Status::Unknown, 0);
    }
    if cannot_run {
        return (Status::Misfit, s.asked);
    }
    if s.asked > 0 {
        let status = match (number(version), number(&s.latest)) {
            _ if s.latest.is_empty() => Status::Current,
            (used, latest) if used.is_none() || latest > used => {
                if !s.skip.is_empty() && skips(&s.skip, &s.latest_sha256) {
                    Status::Skipped(tool.label(&s.latest))
                } else {
                    Status::Newer(tool.label(&s.latest))
                }
            }
            _ => Status::Current,
        };
        return (status, s.asked);
    }
    // a state from an older Synmux: the update it installed was the newest then
    match used {
        Use::Update(id) if *id == s.current && s.skip.is_empty() => {
            from_id(id).map_or((Status::Unknown, 0), |t| (Status::Current, t))
        }
        _ => (Status::Unknown, 0),
    }
}

// ---------- running ----------

/// Why an install did not happen.
enum Why {
    Cancelled,
    /// the version's fault: not tried again by itself
    Bad(String),
    /// perhaps the version's fault (not all uploaded, or it hangs): a young one gives way, but it is not recorded as
    /// failed
    Unsure(String),
    /// the PC's
    Pc(String),
}

impl From<Error> for Why {
    fn from(e: Error) -> Why {
        match e {
            Error::Cancelled => Why::Cancelled,
            Error::Failed(m) => Why::Pc(m),
        }
    }
}

fn timed_out(e: &str) -> bool {
    e.contains(" took longer than ")
}

fn cannot(what: &str, e: std::io::Error) -> Error {
    Error::Failed(format!("Cannot {what}: {e}"))
}

/// No links or junctions anywhere below `dir`.
pub(crate) fn no_links(dir: &Path) -> bool {
    let Ok(entries) = std::fs::read_dir(dir) else { return false };
    entries.into_iter().all(|e| {
        let Ok(path) = e.map(|e| e.path()) else { return false };
        std::fs::symlink_metadata(&path)
            .is_ok_and(|m| !m.file_type().is_symlink() && !reparse(&m) && (!m.is_dir() || no_links(&path)))
    })
}

/// Whether the version's own QTfiles64 holds a file the shared one does not: it would be lost with the folder.
fn has_own_files(dir: &Path, version: &Path) -> bool {
    let entries = match std::fs::read_dir(version.join("bin").join("QTfiles64")) {
        Ok(entries) => entries,
        Err(e) => return e.kind() != std::io::ErrorKind::NotFound,
    };
    entries.into_iter().any(|e| {
        let Ok(e) = e else { return true };
        let Ok(own) = e.metadata() else { return true };
        let shared = std::fs::metadata(dir.join("QTfiles64").join(e.file_name()));
        !(own.is_file() && shared.is_ok_and(|m| m.is_file() && m.len() == own.len()))
    })
}

/// The folders to remove; none while the current one is not whole.
fn leftovers(dir: &Path, tool: Tool, s: &State) -> Vec<PathBuf> {
    if !(real_dir(dir) && (has(dir, tool, &s.current) || (s.current == ORIGINAL && !s.original_stamp.is_empty()))) {
        return Vec::new();
    }
    let Ok(entries) = std::fs::read_dir(dir) else { return Vec::new() };
    let mut old: Vec<PathBuf> = entries
        .flatten()
        .filter_map(|e| {
            let name = e.file_name().into_string().ok()?;
            let path = e.path();
            if !real_dir(&path) {
                return None;
            }
            if let Some(id) = name.strip_suffix(".del") {
                return is_id(id).then_some(path);
            }
            // with the user's own file in use, the whole updates stay: they are used again without it
            let kept = name == s.current || (s.current == ORIGINAL && has(dir, tool, &name));
            let only_here = tool == Tool::Qaac && has_own_files(dir, &path);
            (is_id(&name) && path.join(MARKER).is_file() && !kept && !only_here).then_some(path)
        })
        .collect();
    // old .del folders first: they would block the rename
    old.sort_by_key(|p| p.extension().is_none_or(|e| e != "del"));
    old
}

struct Op<'a> {
    steps: &'a dyn Steps,
    ctl: &'a Control,
    /// the tools folder
    root: PathBuf,
    originals: Tools,
}

impl Op<'_> {
    fn check_cancel(&self) -> Result<(), Error> {
        if self.ctl.cancelled() {
            return Err(Error::Cancelled);
        }
        Ok(())
    }

    fn prepare(mut cmd: Command, work: &Path) -> Command {
        cmd.current_dir(work).env("TEMP", work).env("TMP", work);
        cmd
    }

    fn run(&self, cmd: Command, work: &Path, name: &str, timeout: Duration) -> Result<Done, Error> {
        self.steps.run(Self::prepare(cmd, work), name, timeout, self.ctl)
    }

    fn ok(&self, cmd: Command, work: &Path, name: &str, timeout: Duration) -> Result<Done, Error> {
        let done = self.run(cmd, work, name, timeout)?;
        if done.code != Some(0) {
            // mkvtoolnix writes its errors to stdout
            let out = if done.stderr.trim().is_empty() { &done.stdout } else { &done.stderr };
            return Err(Error::Failed(format!("{name} failed: {}", tail(out))));
        }
        Ok(done)
    }

    /// A folder for temporary files, inside the tools folder.
    fn tmp(&self) -> Result<PathBuf, Error> {
        let tmp = self.root.join("tmp");
        std::fs::create_dir_all(&tmp).map_err(|e| cannot("create a temporary folder", e))?;
        Ok(tmp)
    }

    /// Where a program is asked for its version. The system's are listed where nothing can be written, too.
    fn probe_dir(&self) -> Result<PathBuf, Error> {
        self.tmp().or_else(|e| if cfg!(windows) { Err(e) } else { Ok(std::env::temp_dir()) })
    }

    /// The version `exe` prints.
    fn probe(&self, tool: Tool, exe: &Path) -> Result<Option<String>, Error> {
        Ok(self.probe_code(tool, exe)?.0)
    }

    /// What a program needs and this system does not have, by what the loader says.
    fn lacks(&self, tool: Tool, exe: &Path) -> Result<Option<String>, Error> {
        if cfg!(windows) {
            return Ok(None);
        }
        let mut c = tools::command(exe);
        c.arg(tool.spec().probe);
        let said = self.run(c, &self.tmp()?, tool.name(), MIN)?.stderr;
        let named = |before: &str, end: char| Some(said.split_once(before)?.1.split_once(end)?.0.to_string());
        let glibc = named("version `GLIBC_", '\'').map(|v| format!("it needs a newer Linux than this one (glibc {v})"));
        let needs = |l: String| format!("it needs {l}, which this system does not have");
        // the last is what macOS's loader says
        let library = || named("error while loading shared libraries: ", ':').or_else(|| named("Library not loaded: ", '\n'));
        Ok(glibc.or_else(|| library().map(needs)))
    }

    /// The version of the system's own, whose numbers are not those of the builds installed here.
    fn system_version(&self, tool: Tool, exe: &Path) -> Result<String, Error> {
        if let Some(v) = self.probe(tool, exe)? {
            return Ok(tool.label(&v));
        }
        if tool != Tool::Ffmpeg {
            return Ok(String::new());
        }
        let mut c = tools::command(exe);
        c.arg(tool.spec().probe);
        let done = self.run(c, &self.probe_dir()?, tool.name(), MIN)?;
        let text = format!("{}\n{}", done.stdout, done.stderr);
        Ok(["ffmpeg version ", "ffmpeg version n"].iter().find_map(|p| version_in(&text, p)).unwrap_or_default())
    }

    /// The same with the exit code.
    fn probe_code(&self, tool: Tool, exe: &Path) -> Result<(Option<String>, Option<i32>), Error> {
        let mut c = tools::command(exe);
        c.arg(tool.spec().probe);
        match self.run(c, &self.probe_dir()?, tool.name(), MIN) {
            Ok(d) => {
                let text = format!("{}\n{}", d.stdout, d.stderr);
                let version = match tool {
                    Tool::Opus => text.split_once("(using libopus ").and_then(|(_, r)| libopus(r.split_once(')')?.0)),
                    _ => version_in(&text, tool.prefix()),
                };
                Ok((version, d.code))
            }
            Err(Error::Cancelled) => Err(Error::Cancelled),
            Err(_) => Ok((None, None)),
        }
    }

    fn has_avisynth_demuxer(&self, ffmpeg: &Path) -> Result<bool, Error> {
        let mut c = tools::command(ffmpeg);
        c.args(["-hide_banner", "-h", "demuxer=avisynth"]);
        // its exit code is 0 either way
        Ok(self.ok(c, &self.tmp()?, "ffmpeg", MIN)?.stdout.starts_with("Demuxer "))
    }

    fn fetch(&self, url: &str, work: &Path, to: &Path, max: u64, timeout: Duration) -> Result<(), Error> {
        let mut c = curl(work, to, timeout);
        c.args(["--globoff", "--max-filesize", &max.to_string()]);
        c.arg(url);
        self.ok(c, work, "Download", timeout).map(drop).map_err(|e| e.download(url))
    }

    fn read(&self, url: &str) -> Result<String, Error> {
        let tmp = self.tmp()?;
        let to = tmp.join("listing");
        self.fetch(url, &tmp, &to, LIST_MAX, MIN)?;
        let text = std::fs::read(&to).map_err(|e| cannot("read the answer", e));
        let _ = std::fs::remove_file(&to);
        Ok(String::from_utf8_lossy(&text?).into_owned())
    }

    /// What `github` returns, for every tool.
    fn latest(&self, tool: Tool, clicked: bool) -> Result<(Vec<Candidate>, Option<Candidate>), Error> {
        if tool != Tool::Mkvtoolnix {
            let (repo, count) = tool.source();
            let url = format!("https://api.github.com/repos/{repo}/releases?per_page={count}");
            return Ok(github(tool, self.steps.cpu(), &self.read(&url)?, now(), clicked)?);
        }
        let mac = cfg!(target_os = "macos");
        if !cfg!(windows) && !mac {
            return Ok((self.latest_appimage(clicked)?, None));
        }
        let releases = if mac { MKV_MAC_URL } else { MKV_URL };
        let versions = mkv_versions(&self.read(releases)?);
        if versions.is_empty() {
            return Err(Error::Failed("No usable release found on mkvtoolnix.download".into()));
        }
        let mut found = Vec::new();
        for (number, version) in versions.into_iter().take(3) {
            let folder = format!("{releases}{version}/");
            let file = match mac {
                true => format!("MKVToolNix-{version}-1-arm64.dmg"),
                false => format!("mkvtoolnix-64-bit-{version}.7z"),
            };
            let listing = match self.read(&folder) {
                Ok(listing) => listing,
                Err(Error::Cancelled) => return Err(Error::Cancelled),
                Err(e) if found.is_empty() => return Err(e),
                Err(_) => break,
            };
            let Some(date) = mkv_date(&listing, &file) else { continue };
            // past a young one only one 3 days old is looked for
            let young = !old_enough(Some(date), now());
            if young && (!clicked || !found.is_empty()) {
                continue;
            }
            let sha256 = self.read(&format!("{folder}sha256sums.txt")).and_then(|sums| {
                mkv_sha(&sums, &file).ok_or_else(|| Error::Failed(format!("MKVToolNix lists no sha256 for {file}")))
            });
            match sha256 {
                Ok(sha256) => found.push(Candidate { url: format!("{folder}{file}"), version, number, sha256, max: MKV_MAX }),
                Err(Error::Cancelled) => return Err(Error::Cancelled),
                // its upload may not be complete
                Err(_) if young => continue,
                Err(e) if found.is_empty() => return Err(e),
                Err(_) => {}
            }
            if !young {
                break;
            }
        }
        Ok((found, None))
    }

    /// MKVToolNix's own Linux build.
    fn latest_appimage(&self, clicked: bool) -> Result<Vec<Candidate>, Error> {
        let page = self.read(MKV_LINUX_URL)?;
        let versions = mkv_appimages(&page);
        if versions.is_empty() {
            return Err(Error::Failed("No usable release found on mkvtoolnix.download".into()));
        }
        let file = |version: &str| format!("MKVToolNix_GUI-{version}-x86_64.AppImage");
        let mut found = Vec::new();
        for (number, version) in versions {
            let Some(date) = mkv_date(&page, &file(&version)) else { continue };
            let young = !old_enough(Some(date), now());
            if young && (!clicked || !found.is_empty()) {
                continue;
            }
            let url = format!("{MKV_LINUX_URL}{}", file(&version));
            let sha1 = self.read(&format!("{url}.zsync")).and_then(|z| {
                zsync_sha1(&z).ok_or_else(|| Error::Failed(format!("MKVToolNix lists no hash for {}", file(&version))))
            });
            match sha1 {
                Ok(sha1) => found.push(Candidate { url, version, number, sha256: format!("sha1 {sha1}"), max: MKV_MAX }),
                Err(Error::Cancelled) => return Err(Error::Cancelled),
                Err(_) if young => continue,
                Err(e) if found.is_empty() => return Err(e),
                Err(_) => {}
            }
            if !young {
                break;
            }
        }
        Ok(found)
    }

    /// Takes mkvmerge, mkvextract and their libraries out of `archive`, an AppImage: it unpacks itself.
    fn unpack_appimage(&self, archive: &Path, tmp: &Path, bin: &Path) -> Result<(), Why> {
        #[cfg(unix)]
        std::fs::set_permissions(archive, std::os::unix::fs::PermissionsExt::from_mode(0o755)).map_err(|e| cannot("unpack the download", e))?;
        for part in ["usr/bin/mkvmerge", "usr/bin/mkvextract", "usr/lib/*"] {
            let mut c = tools::command(archive);
            c.args(["--appimage-extract", part]);
            let done = self.run(c, tmp, "Unpacking", UNPACK_TIME)?;
            if done.code != Some(0) {
                return Err(Why::Pc(format!("unpacking: {}", tail(&done.stderr))));
            }
        }
        let from = tmp.join("squashfs-root").join("usr");
        for (part, to) in [("bin/mkvmerge", "mkvmerge"), ("bin/mkvextract", "mkvextract"), ("lib", tools::MKV_LIB)] {
            if std::fs::rename(from.join(part), bin.join(to)).is_err() {
                return Err(Why::Bad(format!("the archive holds no {part}")));
            }
        }
        Ok(())
    }

    /// Takes mkvmerge, mkvextract and Qt out of `archive`, a disk image, mounted on a folder of its own: nothing in it
    /// is run. `mounted` says whether the image is there.
    #[cfg(any(target_os = "macos", all(test, unix)))]
    fn unpack_dmg(&self, archive: &Path, tmp: &Path, bin: &Path, mounted: fn(&Path) -> bool) -> Result<(), Why> {
        use std::os::unix::fs::PermissionsExt;
        // not in the tools folder: what cleans that never meets a mount
        let at = mount_point().map_err(|e| cannot("create a folder for the disk image", e))?;
        // there before the attach: one that failed or was stopped may have mounted
        let disk = Disk { steps: self.steps, at, work: tmp.to_path_buf(), mounted };
        let mut c = hdiutil();
        c.args(["attach", "-readonly", "-nobrowse", "-noautoopen", "-noautofsck", "-mountpoint"]).arg(&disk.at).arg(archive);
        // a Control of its own, as for the detach: a cancelled one starts nothing
        let done = self.steps.run(Self::prepare(c, tmp), "hdiutil", MOUNT_TIME, &Control::new())?;
        if done.code != Some(0) {
            return Err(Why::Pc(format!("unpacking: {}", tail(&done.stderr))));
        }
        if !(disk.mounted)(&disk.at) {
            return Err(Why::Pc("the disk image was not mounted".into()));
        }
        self.check_cancel()?;
        let mut from = disk.at.clone();
        for part in ["MKVToolNix.app", "Contents", "MacOS"] {
            from.push(part);
            wanted(&from, std::fs::Metadata::is_dir)?;
        }
        let libs = from.join("libs");
        wanted(&libs, std::fs::Metadata::is_dir)?;
        std::fs::create_dir(bin.join("libs")).map_err(|e| cannot("create the tool folder", e))?;
        // the modes are ours, not the image's
        let copy = |from: &Path, to: PathBuf, mode: u32| -> Result<(), Why> {
            copy_bounded(from, &to, MKV_MAX)?;
            std::fs::set_permissions(&to, PermissionsExt::from_mode(mode)).map_err(|e| cannot("unpack the download", e))?;
            Ok(())
        };
        for name in ["mkvmerge", "mkvextract"] {
            copy(&from.join(name), bin.join(name), 0o755)?;
        }
        let mut qt = libs.join(MAC_QT);
        // in the image it may be a link to the library beside it
        if std::fs::symlink_metadata(&qt).is_ok_and(|m| m.file_type().is_symlink()) {
            let target = std::fs::read_link(&qt).map_err(|e| cannot("read the disk image", e))?;
            if !plain_name(&target) {
                return Err(Why::Bad(format!("the disk image holds no usable {MAC_QT}")));
            }
            qt = libs.join(target);
        }
        copy(&qt, bin.join("libs").join(MAC_QT), 0o644)
    }

    // ---------- one tool ----------

    fn save(&self, dir: &Path, s: &State) -> Result<(), Error> {
        std::fs::create_dir_all(dir).and_then(|()| save_state(dir, &s.text())).map_err(|e| cannot("save the tool state", e))
    }

    /// The state, brought up to date with what happened to the files since it was written.
    fn state(&self, tool: Tool, dir: &Path) -> Result<State, Error> {
        let mut s = read_state(dir).map_err(|e| cannot("read the tool state", e))?;
        let before = s.clone();
        // an installed program that vanished (an antivirus): that archive is not fetched again by itself
        if is_id(&s.current) && !has(dir, tool, &s.current) && !s.current_sha256.is_empty() {
            add_skip(&mut s.skip, &std::mem::take(&mut s.current_sha256));
            s.current.clear();
            s.retry_after = now() + tool.spec().gap * DAY;
        }
        let stamp = stamp(tool, &self.originals);
        if !same_stamp(&stamp, &s.original_stamp) {
            let (version, code) = match stamp.is_empty() {
                true => (None, None),
                false => self.probe_code(tool, &tool.exe(&self.originals))?,
            };
            s.original_version = version.unwrap_or_default();
            // an x265 this processor cannot run does not take over
            let cannot_run = tool == Tool::X265 && code == Some(BAD_INSTRUCTION);
            // the user put another file there: it takes over, unless it is older than the update
            if !stamp.is_empty() && !cannot_run && has(dir, tool, &s.current) {
                let update = number(&passed(dir, &s.current, "version"));
                if number(&s.original_version).is_none_or(|own| update.is_none_or(|u| own >= u)) {
                    s.current = ORIGINAL.into();
                    s.current_sha256.clear();
                }
            }
            s.original_stamp = stamp;
        }
        if s != before {
            self.save(dir, &s)?;
        }
        Ok(s)
    }

    fn version(&self, tool: Tool, dir: &Path, s: &State, used: &Use) -> Result<String, Error> {
        Ok(match used {
            Use::Update(id) => passed(dir, id, "version"),
            Use::Original if !s.original_version.is_empty() && same_stamp(&s.original_stamp, &stamp(tool, &self.originals)) => {
                s.original_version.clone()
            }
            Use::Original => self.probe(tool, &tool.exe(&self.originals))?.unwrap_or_default(),
            Use::Nothing => String::new(),
        })
    }

    fn update(&self, tool: Tool, kind: Kind, stage: &mut dyn FnMut(&str, f32)) -> Result<Outcome, Error> {
        let dir = tool_dir(&self.root, tool);
        let mut s = self.state(tool, &dir)?;
        let used = choose(&dir, tool, &s, &stamp(tool, &self.originals));
        let check = kind == Kind::Check;
        for p in leftovers(&dir, tool, &s) {
            delete_dir(&p);
        }
        let cpu = self.steps.cpu();
        let misfit = misfit(&dir, tool, &used, cpu);
        let cannot_run = misfit == Some(Misfit::CannotRun);
        if let Use::Update(id) = &used {
            if lacks_vcrt(&dir, tool, &used, cpu, self.steps.has_vcrt()) && (!check || now().abs_diff(s.checked) > DAY) {
                stage("Downloading", 0.0);
                if let Err(e) = self.complete(tool, &dir, id) {
                    // not tried again at each start
                    if e != Error::Cancelled {
                        s.checked = now();
                        self.save(&dir, &s)?;
                    }
                    return Err(e);
                }
            }
        }
        if check && !due(&s, tool, &used, cannot_run, cpu, now()) {
            return Ok(if used == Use::Nothing { Outcome::NotInstalled } else { Outcome::UpToDate });
        }
        // what the other processor's failures put off does not count here
        if cannot_run && s.cpu != cpu.name() {
            s.retry_after = 0;
        }
        // there is no SVT-AV1 build for this processor: nothing is asked or fetched
        if tool == Tool::SvtAv1 && self.steps.cpu() != Cpu::Avx2 {
            if used == Use::Nothing {
                return Ok(Outcome::NotInstalled);
            }
            s.checked = now();
            s.asked = s.checked;
            s.latest.clear();
            s.latest_sha256.clear();
            self.save(&dir, &s)?;
            return Ok(Outcome::UpToDate);
        }
        // "Update all" is for what is there
        if used == Use::Nothing && kind == Kind::All {
            return Ok(Outcome::NotInstalled);
        }
        // the libraries for scripts only by their own click
        if used == Use::Nothing && tool.is_dll() && !matches!(kind, Kind::One(_)) {
            return Ok(Outcome::NotInstalled);
        }
        // optional: it needs Apple's files, and off Windows Wine
        if used == Use::Nothing && tool == Tool::Qaac && kind == Kind::Install {
            return Ok(Outcome::NotInstalled);
        }
        // "Install tools" does not ask for a card's encoder program where there is no such card or driver
        if used == Use::Nothing && kind == Kind::Install && (tool == Tool::Nvencc && !self.steps.nvenc() || tool.is_rigaya() && !self.steps.graphics(tool)) {
            return Ok(Outcome::NotInstalled);
        }
        // nothing is asked of GitHub for a card that is not there
        if used == Use::Nothing && tool.is_rigaya() {
            self.has_card(tool)?;
        }
        // a click brings the Wine that an installed qaac lacks, also with nothing newer
        #[cfg(target_os = "linux")]
        if tool == Tool::Qaac && !check && used != Use::Nothing {
            self.ensure_wine(&dir, true, stage)?;
        }
        stage("Checking", 0.0);
        let installed = number(&self.version(tool, &dir, &s, &used)?);
        let checked = s.checked;
        s.checked = now();
        if check && installed.is_none() {
            self.save(&dir, &s)?;
            return Ok(Outcome::Own);
        }
        let (found, older) = match self.latest(tool, !check) {
            Ok(c) => c,
            Err(e) => {
                if e != Error::Cancelled {
                    // one that cannot run is asked for again at the next start
                    if cannot_run {
                        s.checked = checked;
                    }
                    self.save(&dir, &s)?;
                }
                return Err(e);
            }
        };
        s.asked = now();
        let asked_on = s.cpu.clone();
        if tool == Tool::X265 && cfg!(windows) {
            s.cpu = cpu.name().into();
        }
        (s.latest, s.latest_sha256) = found.first().map(|c| (c.version.clone(), c.sha256.clone())).unwrap_or_default();
        // one that cannot run is replaced by any version, a slower one by its own version too
        let newer = |c: &Candidate| match misfit {
            Some(Misfit::CannotRun) => true,
            Some(Misfit::Slower) => installed.as_ref().is_none_or(|i| c.number >= *i),
            None => installed.as_ref().is_none_or(|i| c.number > *i),
        };
        // "Install tools" tries again for one that is missing, but for SVT-AV1, which some systems cannot run
        let retry = kind == Kind::Install
            && used == Use::Nothing
            && tool != Tool::SvtAv1
            && !tool.files(&overlay_with(self.originals.clone(), self.steps)).iter().all(|p| p.is_file());
        let one = matches!(kind, Kind::One(_));
        // the one 3 days old behind a young one, and the previous series, which is not recorded when it fails
        let second = found.get(1).map(|c| c.sha256.clone());
        let spare = older.as_ref().map(|c| c.sha256.clone());
        // with none here yet, the previous series stands in for a newest one that fails
        let older = older.filter(|c| used == Use::Nothing && (!skips(&s.skip, &c.sha256) || one));
        let mut queue: Vec<Candidate> = found.into_iter().filter(newer).collect();
        let mut skipped = false;
        queue.retain(|c| {
            let out = skips(&s.skip, &c.sha256) && !one && !retry;
            skipped |= out;
            !out
        });
        queue.extend(older);
        let mut queue = queue.into_iter().peekable();
        let Some(mut c) = queue.next() else {
            self.save(&dir, &s)?;
            return match () {
                _ if skipped => Ok(Outcome::Skipped),
                _ if used == Use::Nothing && !check => {
                    let site = if tool == Tool::Mkvtoolnix { "mkvtoolnix.download" } else { "GitHub" };
                    Err(Error::Failed(format!("No usable release found on {site}")))
                }
                _ => Ok(Outcome::UpToDate),
            };
        };
        // after a cancel: still due, but what was found is known
        let mut cancelled = State { checked, cpu: asked_on, ..s.clone() };
        let mut failure = None;
        loop {
            match self.install(tool, &dir, &mut s, &used, &c, cannot_run, check, stage) {
                Ok(()) => {
                    // after an automatic update a conversion may still use the old one: a later pass removes it
                    if !check {
                        for p in leftovers(&dir, tool, &s) {
                            delete_dir(&p);
                        }
                    }
                    return Ok(Outcome::Updated { version: tool.label(&c.version) });
                }
                Err(Why::Cancelled) => {
                    let _ = self.save(&dir, &cancelled);
                    return Err(Error::Cancelled);
                }
                Err(Why::Pc(why)) => {
                    self.save(&dir, &s)?;
                    return Err(Error::Failed(why));
                }
                Err(Why::Unsure(why)) => {
                    // only a young one gives way, to the one 3 days old
                    let next = queue.next_if(|n| c.sha256 == s.latest_sha256 && second.as_ref() == Some(&n.sha256));
                    let Some(next) = next else {
                        self.save(&dir, &s)?;
                        return Err(Error::Failed(why));
                    };
                    failure = Some(why);
                    c = next;
                }
                Err(Why::Bad(why)) => {
                    if spare.as_ref() != Some(&c.sha256) {
                        add_skip(&mut s.skip, &c.sha256);
                        cancelled.skip = s.skip.clone();
                    }
                    s.retry_after = now() + 7 * DAY;
                    self.save(&dir, &s)?;
                    let why = format!("The new {} failed: {why}", tool.name());
                    let Some(next) = queue.next() else { return Err(Error::Failed(failure.unwrap_or(why))) };
                    failure.get_or_insert(why);
                    c = next;
                }
            }
        }
    }

    /// Microsoft's DLLs, unpacked and checked in `tmp`: from the wheel the engine keeps, else a new download.
    fn vcrt(&self, tmp: &Path) -> Result<PathBuf, Error> {
        let kept = self.root.join("filters").join(VCRT_FILE);
        let wheel = match std::fs::read(&kept).is_ok_and(|b| sha256_hex(&b) == self.steps.vcrt_sha256()) {
            true => kept,
            false => {
                let to = tmp.join(VCRT_FILE);
                self.fetch(VCRT_URL, tmp, &to, VCRT_MAX, DOWNLOAD_TIME)?;
                to
            }
        };
        unpack_vcrt(self.steps, &wheel, tmp, &|c, work| {
            self.ok(c, work, "Unpacking the Visual C++ files", UNPACK_TIME).map(drop)
        })
    }

    /// Adds the DLLs to an install from before Synmux brought them.
    fn complete(&self, tool: Tool, dir: &Path, id: &str) -> Result<(), Error> {
        if !real_dir(dir) {
            return Err(Error::Failed(format!("{} is a link: {} cannot be installed there", dir.display(), tool.name())));
        }
        let new = new_dir(dir, MARKER, "tool")?;
        let from = self.vcrt(&new.0.join("tmp"))?;
        add_dlls(&from, &dir.join(id).join("bin")).map_err(|e| cannot("add the Visual C++ files", e))
    }

    /// Downloads, unpacks and tests `c` in a new folder, then makes it the current one.
    #[allow(clippy::too_many_arguments)]
    fn install(
        &self,
        tool: Tool,
        dir: &Path,
        s: &mut State,
        used: &Use,
        c: &Candidate,
        cannot_run: bool,
        check: bool,
        stage: &mut dyn FnMut(&str, f32),
    ) -> Result<(), Why> {
        let in_use = overlay(self.originals.clone());
        if tool != Tool::Ffmpeg && !in_use.ffmpeg.is_file() {
            return Err(Why::Pc(format!("ffmpeg not found: it is needed to test {}", tool.name())));
        }
        // one this processor cannot run says nothing about whose fault a failure is
        let exists = *used != Use::Nothing && !cannot_run;
        if tool == Tool::Nvencc && exists {
            self.has_gpu(&in_use.nvencc)?;
        }
        if tool == Tool::Nvencc && !exists && !self.steps.nvenc() {
            return Err(Why::Pc(NO_GPU.into()));
        }
        if tool.is_rigaya() && exists {
            self.has_card(tool)?;
        }
        // on Linux a click brings its own, below; the daily check fetches none
        if tool == Tool::Qaac && (check || !cfg!(target_os = "linux")) && !tools::wine_ready(&in_use.qaac) {
            let why = |e: Error| if cfg!(target_os = "linux") { "qaac needs Wine: install it in Settings".into() } else { e.to_string() };
            need(&["wine"]).map_err(|e| Why::Pc(why(e)))?;
        }
        // Wine and the system's loader separate folders with them
        for (needs, mark) in [(Tool::Qaac, ';'), (Tool::Mkvtoolnix, ':')] {
            if !cfg!(windows) && tool == needs && dir.to_string_lossy().contains(mark) {
                return Err(Why::Pc(format!("{} needs Synmux's tools in a folder without '{mark}'", tool.name())));
            }
        }
        if tool.is_dll() && !self.has_avisynth_demuxer(&in_use.ffmpeg)? {
            return Err(Why::Pc(NO_DEMUXER.into()));
        }
        if tool.is_dll() && script::shared(&in_use.ffmpeg) {
            return Err(Why::Pc(script::SHARED.into()));
        }
        if tool == Tool::Bestsource && !in_use.avisynth.is_file() {
            return Err(Why::Pc(NO_AVISYNTH.into()));
        }
        // an AviSynth+ of ours from before it brought the DLLs would not load, which is not the fault of BestSource
        if tool == Tool::Bestsource
            && in_use.avisynth != self.originals.avisynth
            && !self.steps.has_vcrt()
            && script::runtime_beside(&in_use.avisynth, false).is_empty()
        {
            return Err(Why::Pc(OLD_AVISYNTH.into()));
        }
        if tool == Tool::Bestsource && script::plain(&self.root).is_none() {
            return Err(Why::Pc(ACCENTS.into()));
        }
        if free_space(&self.root).is_some_and(|n| n < TOOLS_FREE_NEEDED) {
            return Err(Why::Pc("Updating the tools needs 1 GB of free disk space".into()));
        }
        std::fs::create_dir_all(dir).map_err(|e| cannot("create the tool folder", e))?;
        if !real_dir(dir) {
            return Err(Why::Pc(format!("{} is a link: {} cannot be installed there", dir.display(), tool.name())));
        }
        #[cfg(target_os = "linux")]
        if tool == Tool::Qaac && !check {
            self.ensure_wine(dir, *used != Use::Nothing, stage)?;
        }
        let mut new = new_dir(dir, MARKER, "tool")?;
        let (folder, tmp) = (new.0.clone(), new.0.join("tmp"));
        // without Apple's files there is nothing to convert with, before the update or after it
        let bare = tool == Tool::Qaac && (!exists || needs_files(self.steps, &in_use.qaac, &tmp, self.ctl)?);
        // the automatic check downloads nothing on a PC where the test cannot pass
        if check && !bare && !cannot_run {
            self.test(tool, &in_use, &tmp.join("current"))?;
        }

        stage("Downloading", 0.1);
        // before the big download; a PC with its own runtime does without them
        let vcrt = match tool.needs_vcrt().then(|| self.vcrt(&tmp)) {
            None => None,
            Some(Ok(from)) => Some(from),
            Some(Err(Error::Cancelled)) => return Err(Why::Cancelled),
            Some(Err(_)) if self.steps.has_vcrt() => None,
            Some(Err(e)) => return Err(e.into()),
        };
        let archive = tmp.join("archive");
        self.fetch(&c.url, &tmp, &archive, c.max, DOWNLOAD_TIME).map_err(|e| match e {
            // curl's exit code for an HTTP error
            Error::Failed(m) if m.contains("curl: (22)") => Why::Unsure(m),
            e => e.into(),
        })?;
        let data = std::fs::read(&archive).map_err(|e| {
            // removed or blocked by an antivirus: not downloaded again every day
            s.retry_after = now() + 7 * DAY;
            cannot("read the download", e)
        })?;
        if let Some(sha1) = c.sha256.strip_prefix("sha1 ") {
            let mut sum = tools::system_command("sha1sum");
            sum.arg("archive");
            if self.ok(sum, &tmp, "sha1sum", MIN)?.stdout.split_whitespace().next() != Some(sha1) {
                return Err(Why::Unsure(format!("{}: the download does not match its sha1", tool.name())));
            }
        } else if sha256_hex(&data) != c.sha256 {
            return Err(Why::Unsure(format!("{}: the download does not match its sha256", tool.name())));
        }
        drop(data);
        // whatever fails from here on, the same download is not repeated every day
        s.retry_after = now() + 7 * DAY;

        stage("Unpacking", 0.6);
        let bin = folder.join("bin");
        std::fs::create_dir(&bin).map_err(|e| cannot("create the tool folder", e))?;
        // rigaya's Linux builds are in Debian packages, which tar does not open
        let inner = match cfg!(windows) {
            true => None,
            false => deb_data(&archive, &tmp).map_err(|e| cannot("unpack the download", e))?,
        };
        let appimage = !cfg!(windows) && !cfg!(target_os = "macos") && tool == Tool::Mkvtoolnix;
        if appimage {
            self.unpack_appimage(&archive, &tmp, &bin)?;
        }
        #[cfg(target_os = "macos")]
        if tool == Tool::Mkvtoolnix {
            self.unpack_dmg(&archive, &tmp, &bin, mounted)?;
        }
        #[cfg(not(windows))]
        if tool == Tool::Qaac {
            unzip_x64(&archive, &bin, QAAC_MAX)?;
        }
        // tar opens none of these
        let unpacked = appimage
            || cfg!(target_os = "macos") && tool == Tool::Mkvtoolnix
            || !cfg!(windows) && tool == Tool::Qaac;
        let from = Path::new("..").join("tmp").join(inner.unwrap_or("archive"));
        // on macOS the system's: a GNU tar earlier in the PATH opens no zip
        let mut tar = match cfg!(target_os = "macos") {
            true => tools::command(Path::new("/usr/bin/tar")),
            false => tools::system_command("tar"),
        };
        tar.arg("-xf").arg(from);
        // macOS's tar takes no options after the names
        if cfg!(target_os = "macos") {
            tar.arg("--no-same-owner");
        }
        tar.args(tool.tar());
        if !cfg!(windows) && !cfg!(target_os = "macos") {
            // root would give the files to whoever packed them
            tar.arg("--no-same-owner");
        }
        let done = if unpacked { None } else { Some(self.run(tar, &bin, "Unpacking", UNPACK_TIME)?) };
        if let Some(done) = done.filter(|d| d.code != Some(0)) {
            let why = format!("unpacking: {}", tail(&done.stderr));
            // a full disk, or a tar that cannot read xz: the PC's fault
            let mut tar = tools::system_command("tar");
            tar.arg("--version");
            // elsewhere xz is a program, looked for before anything is downloaded
            let pc = free_space(&self.root).is_some_and(|n| n < TOOLS_FREE_NEEDED)
                || cfg!(windows) && !self.run(tar, &bin, "Unpacking", MIN)?.stdout.contains("liblzma");
            return Err(if pc { Why::Pc(why) } else { Why::Bad(why) });
        }
        if tool == Tool::Bestsource {
            // if it is not there, the check below says so
            let _ = std::fs::rename(bin.join(format!("BestSource-R{}-win64-msvc.dll", c.version)), bin.join("BestSource.dll"));
        }
        let mut new_tools = in_use.clone();
        tool.set(&mut new_tools, &bin);
        let regular = |p: &PathBuf| std::fs::symlink_metadata(p).is_ok_and(|m| m.is_file() && !reparse(&m));
        if !no_links(&bin) || !tool.files(&new_tools).iter().all(regular) {
            return Err(Why::Bad("the archive does not hold the programs expected".into()));
        }
        if let Some(from) = &vcrt {
            add_dlls(from, &bin).map_err(|e| cannot("add the Visual C++ files", e))?;
        }
        if tool == Tool::Qaac {
            share_apple_files(&in_use.qaac, dir)
                .and_then(|()| std::fs::create_dir_all(dir.join("QTfiles64")))
                .map_err(|e| cannot("copy QTfiles64", e))?;
        }

        stage("Testing", 0.75);
        if cfg!(windows) && tool == Tool::Mkvtoolnix && !tool.files(&new_tools).iter().all(|p| self.steps.signed(p)) {
            return Err(Why::Bad("its signature is not valid".into()));
        }
        if tool == Tool::Nvencc && !exists {
            if let Some(why) = self.lacks(tool, &new_tools.nvencc)? {
                return Err(Why::Bad(why));
            }
            self.has_gpu(&new_tools.nvencc)?;
        }
        // ours came with its folder for Windows; the system's makes one
        if !cfg!(windows) && tool == Tool::Qaac && tools::our_wine(&new_tools.qaac).is_none() {
            self.set_up_wine(dir, &new_tools.qaac, &tmp)?;
        }
        if !tool.is_dll() {
            let started = Instant::now();
            let version = self.probe(tool, &tool.exe(&new_tools))?;
            if version.as_deref().and_then(number).as_ref() != Some(&c.number) {
                if let Some(why) = self.lacks(tool, &tool.exe(&new_tools))? {
                    return Err(Why::Bad(why));
                }
                // nothing read, and nothing from the current one either: the PC's fault
                let slow = version.is_none() && started.elapsed() >= MIN;
                let pc = version.is_none() && !slow && exists && self.probe(tool, &tool.exe(&in_use))?.is_none();
                let why = format!("its version reads {}, not {}", version.unwrap_or_else(|| "nothing".into()), c.version);
                return Err(match () {
                    _ if slow => Why::Unsure(why),
                    _ if pc => Why::Pc(why),
                    _ => Why::Bad(why),
                });
            }
        }
        // asked of a new one only: the one in use may be the user's own
        if (cfg!(windows) || cfg!(target_os = "macos")) && tool == Tool::Ffmpeg && !self.has_avisynth_demuxer(&new_tools.ffmpeg)? {
            return Err(Why::Bad("it cannot open AviSynth scripts".into()));
        }
        let tested = match bare && needs_files(self.steps, &new_tools.qaac, &tmp, self.ctl)? {
            true => Ok(()),
            false => self.test(tool, &new_tools, &tmp.join("new")),
        };
        match tested {
            Ok(()) => {}
            Err(Error::Cancelled) => return Err(Why::Cancelled),
            Err(Error::Failed(why)) if timed_out(&why) => return Err(Why::Unsure(why)),
            // the system's ffmpeg, too old or without what the test needs
            Err(Error::Failed(why)) if !cfg!(windows) && tool != Tool::Ffmpeg && why.starts_with("ffmpeg failed") => {
                return Err(Why::Pc(format!("{} cannot be tested with this ffmpeg: {why}", tool.name())));
            }
            Err(Error::Failed(why)) => {
                if exists {
                    match self.test(tool, &in_use, &tmp.join("again")) {
                        Ok(()) => {}
                        Err(Error::Cancelled) => return Err(Why::Cancelled),
                        Err(_) => {
                            let name = tool.name();
                            return Err(Why::Pc(format!("The test of {name} fails on this PC, with the current one too: {why}")));
                        }
                    }
                }
                return Err(Why::Bad(format!("self-test: {why}")));
            }
        }

        stage("Finishing", 0.95);
        // a scanner may hold a new file for a moment
        let mut tries = 0;
        while let Err(e) = std::fs::remove_dir_all(&tmp) {
            if tries == 20 {
                return Err(cannot("finish the update", e).into());
            }
            tries += 1;
            std::thread::sleep(Duration::from_millis(100));
        }
        // on disk before the old version can go
        let beside = if cfg!(target_os = "macos") { "libs" } else { tools::MKV_LIB };
        let libraries = std::fs::read_dir(bin.join(beside)).into_iter().flatten().flatten().map(|e| e.path()).filter(|p| p.is_file());
        for p in tool.files(&new_tools).into_iter().chain(libraries) {
            sync_program(&p).map_err(|e| cannot("finish the update", e))?;
        }
        let build = match tool {
            Tool::X265 if cfg!(windows) => format!("build={}\n", self.steps.cpu().name()),
            _ => String::new(),
        };
        write_synced(&folder.join(PASSED), &format!("version={}\nsha256={}\n{build}", c.version, c.sha256))
            .map_err(|e| cannot("finish the update", e))?;
        self.check_cancel()?;
        let mut next = s.clone();
        next.current = folder.file_name().and_then(|n| n.to_str()).unwrap_or_default().to_string();
        next.current_sha256 = c.sha256.clone();
        next.retry_after = 0;
        next.skip = next.skip.split(',').filter(|h| *h != c.sha256).collect::<Vec<_>>().join(",");
        self.save(dir, &next)?;
        *s = next;
        new.1 = true;
        Ok(())
    }

    /// The first start of `qaac` makes its Wine folder. One that was cut short would pass for whole: it is made again.
    fn set_up_wine(&self, dir: &Path, qaac: &Path, work: &Path) -> Result<(), Why> {
        let wine = dir.join("wine");
        let ready = wine.join("synmux-ready");
        if ready.is_file() {
            return Ok(());
        }
        if real_dir(&wine) {
            std::fs::remove_dir_all(&wine).map_err(|e| cannot("remove an unfinished Wine folder", e))?;
        }
        let mut c = tools::command(qaac);
        c.arg(Tool::Qaac.spec().probe);
        let done = self.run(c, work, "Wine", WINE_TIME)?;
        if version_in(&format!("{}\n{}", done.stdout, done.stderr), Tool::Qaac.prefix()).is_none() {
            return Err(Why::Pc(format!("qaac does not start in Wine: {}", tail(&done.stderr))));
        }
        std::fs::write(ready, "").map_err(|e| cannot("set up Wine", e).into())
    }

    fn item(&self, tool: Tool) -> Item {
        let dir = tool_dir(&self.root, tool);
        let s = read_state(&dir).unwrap_or_default();
        let stamp = stamp(tool, &self.originals);
        let used = choose(&dir, tool, &s, &stamp);
        let in_use = self.version(tool, &dir, &s, &used).unwrap_or_default();
        let cannot_run = misfit(&dir, tool, &used, self.steps.cpu()) == Some(Misfit::CannotRun);
        let (status, asked) = status(tool, &s, &used, &in_use, cannot_run);
        let needs_files = tool == Tool::Qaac && used != Use::Nothing && {
            let in_use = overlay(self.originals.clone());
            self.tmp().and_then(|tmp| needs_files(self.steps, &in_use.qaac, &tmp, self.ctl)).unwrap_or(false)
        };
        let needs_wine = cfg!(target_os = "linux") && tool == Tool::Qaac && used != Use::Nothing
            && !tools::wine_ready(&overlay(self.originals.clone()).qaac);
        // only looked for elsewhere when Synmux has none
        let system = match used {
            Use::Nothing if !cfg!(windows) && !tool.is_dll() => Some(tool.files(&overlay_with(self.originals.clone(), self.steps))).filter(|f| f.iter().all(|p| p.is_file())),
            _ => None,
        };
        let version = match &system {
            Some(files) => self.system_version(tool, &files[0]).unwrap_or_default(),
            None => tool.label(&in_use),
        };
        Item {
            tool,
            name: tool.name(),
            present: used != Use::Nothing || system.is_some(),
            version,
            status,
            asked,
            needs_files,
            needs_wine,
            system: system.is_some(),
            card: !(tool.is_rigaya() || tool == Tool::Nvencc) || self.steps.graphics(tool),
        }
    }
}

/// A disk image's mount folder, detached and removed when this is dropped.
#[cfg(any(target_os = "macos", all(test, unix)))]
struct Disk<'a> {
    steps: &'a dyn Steps,
    at: PathBuf,
    work: PathBuf,
    mounted: fn(&Path) -> bool,
}

#[cfg(any(target_os = "macos", all(test, unix)))]
impl Drop for Disk<'_> {
    fn drop(&mut self) {
        for force in [false, true] {
            // never asked of a folder that holds no mount
            if !(self.mounted)(&self.at) {
                break;
            }
            let mut c = hdiutil();
            c.arg("detach").args(force.then_some("-force")).arg(&self.at);
            // one that fails is not the install's failure
            let _ = self.steps.run(Op::prepare(c, &self.work), "hdiutil", DETACH_TIME, &Control::new());
        }
        // never recursive: the image may still be there
        let _ = std::fs::remove_dir(&self.at);
    }
}

#[cfg(any(target_os = "macos", all(test, unix)))]
fn hdiutil() -> Command {
    tools::command(Path::new("/usr/bin/hdiutil"))
}

/// A new empty folder for this user only.
#[cfg(any(target_os = "macos", all(test, unix)))]
fn mount_point() -> std::io::Result<PathBuf> {
    use std::os::unix::fs::DirBuilderExt;
    let mut n = 0;
    loop {
        let at = std::env::temp_dir().join(format!("synmux-mkv-{}-{n}", std::process::id()));
        match std::fs::DirBuilder::new().mode(0o700).create(&at) {
            Ok(()) => return Ok(at),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists && n < 100 => n += 1,
            Err(e) => return Err(e),
        }
    }
}

/// Whether a file system is mounted on `dir`: it is then on another device than its parent.
#[cfg(any(target_os = "macos", all(test, unix)))]
fn mounted(dir: &Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    let parent = dir.parent().and_then(|p| std::fs::metadata(p).ok());
    real_dir(dir) && std::fs::symlink_metadata(dir).is_ok_and(|m| parent.is_some_and(|p| m.dev() != p.dev()))
}

/// A link's target that is a file name alone: it cannot lead out of the link's folder.
#[cfg(any(target_os = "macos", test))]
fn plain_name(target: &Path) -> bool {
    target.file_name() == Some(target.as_os_str())
}

/// That `path` of a disk image, links not followed, is what `is` asks for.
#[cfg(any(target_os = "macos", test))]
fn wanted(path: &Path, is: fn(&std::fs::Metadata) -> bool) -> Result<(), Why> {
    match std::fs::symlink_metadata(path) {
        Ok(m) if is(&m) => Ok(()),
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(cannot("read the disk image", e).into()),
        _ => Err(Why::Bad(format!("the disk image holds no usable {}", path.file_name().unwrap_or_default().to_string_lossy()))),
    }
}

/// Copies the regular file `from` of a disk image to the new file `to`: 1 to `max` bytes.
#[cfg(any(target_os = "macos", test))]
fn copy_bounded(from: &Path, to: &Path, max: u64) -> Result<(), Why> {
    use std::io::Read;
    wanted(from, std::fs::Metadata::is_file)?;
    let pc = |e| Why::from(cannot("copy from the disk image", e));
    let source = std::fs::File::open(from).map_err(pc)?;
    let mut target = std::fs::OpenOptions::new().write(true).create_new(true).open(to).map_err(pc)?;
    let n = std::io::copy(&mut source.take(max + 1), &mut target).map_err(pc)?;
    if n == 0 || n > max {
        return Err(Why::Bad(format!("{} of the disk image has a wrong size", from.file_name().unwrap_or_default().to_string_lossy())));
    }
    Ok(())
}

/// qaac's programs out of its zip, into `bin`: the regular entries directly in an x64 folder, by their names alone,
/// `max` bytes of them at most.
#[cfg(not(windows))]
fn unzip_x64(archive: &Path, bin: &Path, max: u64) -> Result<(), Why> {
    use std::io::Read;
    let bad = |e: &dyn std::fmt::Display| Why::Bad(format!("unpacking: {e}"));
    let file = std::fs::File::open(archive).map_err(|e| cannot("unpack the download", e))?;
    let mut zip = zip::ZipArchive::new(file).map_err(|e| bad(&e))?;
    let mut left = max;
    for i in 0..zip.len() {
        let entry = zip.by_index(i).map_err(|e| bad(&e))?;
        let path = entry.name().map_err(|e| bad(&e))?.into_owned();
        let parts: Vec<&str> = path.split('/').collect();
        // no empty part (an absolute name), no "." or "..", no other separator
        let plain = parts.iter().all(|p| !p.is_empty() && *p != "." && *p != ".." && !p.contains('\\'));
        let [.., "x64", name] = parts[..] else { continue };
        if !plain || !entry.is_file() {
            continue;
        }
        let to = bin.join(name);
        let mut to = std::fs::OpenOptions::new().write(true).create_new(true).open(to).map_err(|e| cannot("unpack the download", e))?;
        let copied = std::io::copy(&mut entry.take(left + 1), &mut to).map_err(|e| match e.kind() {
            std::io::ErrorKind::StorageFull => Why::from(cannot("unpack the download", e)),
            _ => bad(&e),
        })?;
        left = left.checked_sub(copied).ok_or_else(|| Why::Bad("the archive is too big".into()))?;
    }
    Ok(())
}

/// Takes the files out of a Debian package, which is an `ar` archive, to `dir`: their archive's name there. None: it is
/// not such a package.
fn deb_data(archive: &Path, dir: &Path) -> std::io::Result<Option<&'static str>> {
    use std::io::{Read, Seek, SeekFrom};
    const NAME: &str = "data";
    let bad = || std::io::Error::other("the Debian package is damaged");
    let mut file = std::fs::File::open(archive)?;
    let mut magic = [0; 8];
    if file.read(&mut magic)? < magic.len() || &magic != b"!<arch>\n" {
        return Ok(None);
    }
    // name (16), time, owner, group and mode (32), size (10), two bytes; what follows is padded to an even size
    let mut head = [0; 60];
    loop {
        file.read_exact(&mut head).map_err(|_| bad())?;
        let text = |r: std::ops::Range<usize>| std::str::from_utf8(&head[r]).map(str::trim).map_err(|_| bad());
        let size: u64 = text(48..58)?.parse().map_err(|_| bad())?;
        if text(0..16)?.starts_with("data.tar") {
            let copied = std::io::copy(&mut file.take(size), &mut std::fs::File::create(dir.join(NAME))?)?;
            return if copied == size { Ok(Some(NAME)) } else { Err(bad()) };
        }
        file.seek(SeekFrom::Current(i64::try_from(size + size % 2).map_err(|_| bad())?))?;
    }
}

/// Whether qaac stops for want of Apple's DLLs. Whatever else goes wrong is not that.
pub(crate) fn needs_files(steps: &dyn Steps, exe: &Path, work: &Path, ctl: &Control) -> Result<bool, Error> {
    let mut c = tools::command(exe);
    c.arg("--check");
    match steps.run(Op::prepare(c, work), "qaac", CHECK_TIME, ctl) {
        Ok(d) => Ok(d.code == Some(2) && d.stderr.lines().any(|l| l.starts_with("ERROR:") && l.contains("CoreAudioToolbox.dll"))),
        Err(Error::Cancelled) => Err(Error::Cancelled),
        Err(_) => Ok(false),
    }
}

/// Apple's DLLs beside the qaac in use, copied to the folder all versions share, while that one holds nothing.
/// Whole or not at all: copied aside, then renamed into place.
fn share_apple_files(qaac: &Path, dir: &Path) -> std::io::Result<()> {
    let (from, to) = (qaac.with_file_name("QTfiles64"), dir.join("QTfiles64"));
    match std::fs::read_dir(&to) {
        Ok(entries) => {
            for e in entries {
                let path = e?.path();
                if path.is_file() && path.extension().is_some_and(|x| x.eq_ignore_ascii_case("dll")) {
                    return Ok(());
                }
            }
        }
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e),
        Err(_) => {}
    }
    if !from.is_dir() {
        return Ok(());
    }
    let mut files = Vec::new();
    for e in std::fs::read_dir(from)? {
        let path = e?.path();
        // a name the folder already has stays as it is there
        if path.is_file() && !path.file_name().is_some_and(|n| to.join(n).exists()) {
            files.push(path);
        }
    }
    if files.is_empty() {
        return Ok(());
    }
    let aside = dir.join("QTfiles64.new");
    // from a copy that was cut short
    let _ = std::fs::remove_dir_all(&aside);
    let copied = std::fs::create_dir_all(&aside)
        .and_then(|()| {
            files.iter().try_for_each(|f| {
                // on disk before the old version can go; not fs::copy, which copies a read-only mark too
                let mut copy = std::fs::File::create(aside.join(f.file_name().unwrap_or_default()))?;
                std::io::copy(&mut std::fs::File::open(f)?, &mut copy)?;
                copy.sync_all()
            })
        })
        .and_then(|()| put_in_place(&aside, &to));
    if copied.is_err() {
        let _ = std::fs::remove_dir_all(&aside);
    }
    copied
}

/// Renames `aside` to `to`. What `to` holds, none of it a DLL, is set beside it and then moved back, over nothing.
fn put_in_place(aside: &Path, to: &Path) -> std::io::Result<()> {
    // only an empty folder can be removed like this
    let _ = std::fs::remove_dir(to);
    let old = to.exists().then(|| (0..).map(|n| to.with_extension(format!("old{n}"))).find(|p| !p.exists())).flatten();
    if let Some(old) = &old {
        rename_held(to, old)?;
    }
    if let Err(e) = rename_held(aside, to) {
        if let Some(old) = &old {
            let _ = std::fs::rename(old, to);
        }
        return Err(e);
    }
    if let Some(old) = old {
        for e in std::fs::read_dir(&old).into_iter().flatten().flatten() {
            let back = to.join(e.file_name());
            if !back.exists() {
                let _ = std::fs::rename(e.path(), back);
            }
        }
        let _ = std::fs::remove_dir(old);
    }
    Ok(())
}

/// A rename that waits while a scanner holds a new file.
fn rename_held(from: &Path, to: &Path) -> std::io::Result<()> {
    let mut tries = 0;
    while let Err(e) = std::fs::rename(from, to) {
        if tries == 20 {
            return Err(e);
        }
        tries += 1;
        std::thread::sleep(Duration::from_millis(100));
    }
    Ok(())
}

fn op<'a>(steps: &'a dyn Steps, tools: &Tools, ctl: &'a Control) -> Op<'a> {
    Op { steps, ctl, root: updates_root(tools), originals: originals(tools) }
}

/// What there is of each tool. Runs programs for their versions: not for the UI thread.
pub fn list(tools: &Tools, control: &Control) -> Vec<Item> {
    list_with(&Real, tools, control)
}

/// The same for `which` alone.
pub fn list_of(tools: &Tools, which: &[Tool], control: &Control) -> Vec<Item> {
    let op = op(&Real, tools, control);
    which.iter().map(|t| op.item(*t)).collect()
}

#[doc(hidden)]
pub fn list_with(steps: &dyn Steps, tools: &Tools, control: &Control) -> Vec<Item> {
    let op = op(steps, tools, control);
    Tool::here().map(|t| op.item(t)).collect()
}

/// Updates the tools. `progress` gets the stage and a fraction 0..1. One tool failing does not stop the others.
/// A cancelled `control` stays cancelled: give each call a new one.
pub fn update(tools: &Tools, kind: Kind, control: &Control, progress: &mut dyn FnMut(String, f32)) -> Result<Report, Error> {
    update_with(&Real, tools, kind, control, progress)
}

/// An error that names the programs of the system that are not there. Windows has its own curl and tar.
pub(crate) fn need(programs: &[&str]) -> Result<(), Error> {
    if cfg!(windows) {
        return Ok(());
    }
    let there = |name: &str| std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default()).any(|d| d.join(name).is_file());
    let lacking: Vec<&str> = programs.iter().copied().filter(|p| !there(p)).collect();
    if !lacking.is_empty() {
        return Err(Error::Failed(format!("Install {} with the system's package manager first", lacking.join(", "))));
    }
    Ok(())
}

#[doc(hidden)]
pub fn update_with(
    steps: &dyn Steps,
    tools: &Tools,
    kind: Kind,
    control: &Control,
    progress: &mut dyn FnMut(String, f32),
) -> Result<Report, Error> {
    // macOS has no xz, and its tar reads it by itself
    need(if cfg!(target_os = "macos") { &["curl", "tar"] } else { &["curl", "tar", "xz"] })?;
    let op = op(steps, tools, control);
    let Some(_lock) = busy(&op.root)? else { return Ok(Report { busy: true, tools: Vec::new() }) };
    // an older Synmux, which may be running too, locks only the one in updates
    let older = op.root.join("updates");
    let _older = match older.is_dir() {
        true => match busy(&older)? {
            Some(lock) => Some(lock),
            None => return Ok(Report { busy: true, tools: Vec::new() }),
        },
        false => None,
    };
    let wanted = match kind {
        Kind::One(tool) if !tool.managed() => return Err(Error::Failed(format!("{} comes with the filter engine", tool.name()))),
        Kind::One(tool) => vec![tool],
        _ => Tool::ALL.into_iter().filter(|t| t.managed()).collect(),
    };
    let mut report = Report::default();
    for (i, &tool) in wanted.iter().enumerate() {
        op.check_cancel()?;
        let mut stage = |what: &str, f: f32| progress(format!("{what} {}", tool.name()), (i as f32 + f) / wanted.len() as f32);
        let outcome = match op.update(tool, kind, &mut stage) {
            Ok(o) => o,
            Err(Error::Cancelled) => return Err(Error::Cancelled),
            Err(Error::Failed(why)) => Outcome::Failed(why),
        };
        report.tools.push((tool, outcome));
    }
    progress("Done".to_string(), 1.0);
    Ok(report)
}

/// Whether the file carries a valid Authenticode signature; revocation is not looked up.
#[cfg(windows)]
pub(crate) fn signed(exe: &Path) -> bool {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Security::WinTrust::{
        WinVerifyTrust, WINTRUST_ACTION_GENERIC_VERIFY_V2, WINTRUST_DATA, WINTRUST_FILE_INFO, WTD_CACHE_ONLY_URL_RETRIEVAL,
        WTD_CHOICE_FILE, WTD_REVOKE_NONE, WTD_STATEACTION_CLOSE, WTD_STATEACTION_VERIFY, WTD_UI_NONE,
    };
    let path: Vec<u16> = exe.as_os_str().encode_wide().chain(Some(0)).collect();
    // SAFETY: zeroed structures are valid; they and the path outlive both calls, the second frees the state.
    unsafe {
        let mut file: WINTRUST_FILE_INFO = std::mem::zeroed();
        file.cbStruct = size_of::<WINTRUST_FILE_INFO>() as u32;
        file.pcwszFilePath = path.as_ptr();
        let mut data: WINTRUST_DATA = std::mem::zeroed();
        data.cbStruct = size_of::<WINTRUST_DATA>() as u32;
        data.dwUIChoice = WTD_UI_NONE;
        data.fdwRevocationChecks = WTD_REVOKE_NONE;
        data.dwUnionChoice = WTD_CHOICE_FILE;
        data.Anonymous.pFile = &mut file;
        data.dwStateAction = WTD_STATEACTION_VERIFY;
        data.dwProvFlags = WTD_CACHE_ONLY_URL_RETRIEVAL;
        let mut action = WINTRUST_ACTION_GENERIC_VERIFY_V2;
        let ok = WinVerifyTrust(std::ptr::null_mut(), &mut action, (&mut data as *mut WINTRUST_DATA).cast()) == 0;
        data.dwStateAction = WTD_STATEACTION_CLOSE;
        WinVerifyTrust(std::ptr::null_mut(), &mut action, (&mut data as *mut WINTRUST_DATA).cast());
        ok
    }
}

#[cfg(not(windows))]
pub(crate) fn signed(_: &Path) -> bool {
    false
}

#[cfg(all(test, windows))]
mod tests {
    #[test]
    fn an_unsigned_file_is_not_signed() {
        assert!(!super::signed(&std::env::current_exe().unwrap()));
    }
}

#[cfg(all(test, not(windows)))]
mod zip_tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn only_plain_files_of_x64_come_out_of_the_zip() {
        let dir = std::env::temp_dir().join(format!("synmux-zip-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let zip = |n: &str, names: &[&str]| {
            let (at, bin) = (dir.join(format!("{n}.zip")), dir.join(n));
            std::fs::create_dir_all(&bin).unwrap();
            let mut w = zip::ZipWriter::new(std::fs::File::create(&at).unwrap());
            let stored = zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
            let deflated = stored.compression_method(zip::CompressionMethod::Deflated);
            for (i, name) in names.iter().enumerate() {
                w.start_file(*name, if i == 0 { deflated } else { stored }).unwrap();
                w.write_all(b"12345").unwrap();
            }
            w.add_symlink("q/x64/link", "/etc/passwd", stored).unwrap();
            w.finish().unwrap();
            (at, bin)
        };
        let (at, bin) = zip("good", &["q/x64/qaac64.exe", "q/x86/qaac.exe", "q/readme", "q/x64/more/deep", "q/x64/../up", "/x64/absolute"]);
        assert!(unzip_x64(&at, &bin, 5).is_ok());
        let found: Vec<_> = std::fs::read_dir(&bin).unwrap().map(|e| e.unwrap().file_name()).collect();
        assert_eq!(found, ["qaac64.exe"]);
        assert!(!dir.join("up").exists());
        let (at, bin) = zip("big", &["q/x64/a", "q/x64/b"]);
        assert!(matches!(unzip_x64(&at, &bin, 9), Err(Why::Bad(_))));
        std::fs::remove_dir_all(&dir).unwrap();
    }
}

#[cfg(test)]
mod room_tests {
    use super::*;

    #[test]
    fn the_systems_programs_stand_in_only_without_room() {
        let mac = cfg!(target_os = "macos");
        assert_eq!(uses_system(Some(0)), !cfg!(windows));
        assert_eq!(uses_system(Some(TOOLS_FREE_NEEDED - 1)), !cfg!(windows));
        assert_eq!(uses_system(Some(TOOLS_FREE_NEEDED)), mac);
        assert_eq!(uses_system(None), mac);
    }
}

#[cfg(test)]
mod dmg_copy_tests {
    use super::*;

    #[test]
    fn a_link_in_a_disk_image_names_a_file_beside_it() {
        assert!(plain_name(Path::new("libQt6Core.6.10.1.dylib")));
        for target in ["", ".", "..", "./a", "a/", "a/b", "../a", "/a"] {
            assert!(!plain_name(Path::new(target)), "{target}");
        }
    }

    #[cfg(not(windows))]
    #[test]
    fn a_program_is_synced_while_it_runs() {
        let dir = std::env::temp_dir().join(format!("synmux-sync-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let exe = dir.join("sleep");
        // cp, not a write of this process, which another test's child could still hold open
        assert!(Command::new("cp").arg("/bin/sleep").arg(&exe).status().unwrap().success());
        let mut child = Command::new(&exe).arg("30").spawn().unwrap();
        let synced = sync_program(&exe);
        child.kill().unwrap();
        child.wait().unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
        synced.unwrap();
    }

    #[test]
    fn a_copy_from_a_disk_image_is_bounded() {
        let dir = std::env::temp_dir().join(format!("synmux-bounded-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("folder")).unwrap();
        std::fs::write(dir.join("four"), "1234").unwrap();
        std::fs::write(dir.join("empty"), "").unwrap();
        let copy = |from: &str, to: &str, max| copy_bounded(&dir.join(from), &dir.join(to), max);
        assert!(copy("four", "a", 4).is_ok());
        assert_eq!(std::fs::read(dir.join("a")).unwrap(), b"1234");
        for (from, to) in [("four", "b"), ("empty", "c"), ("folder", "d"), ("absent", "e")] {
            assert!(matches!(copy(from, to, 3), Err(Why::Bad(_))), "{from}");
        }
        // what is there already is not written over
        assert!(matches!(copy("four", "a", 4), Err(Why::Pc(_))));
        std::fs::remove_dir_all(&dir).unwrap();
    }
}

#[cfg(all(test, not(windows)))]
mod tests {
    use super::*;
    use std::cell::RefCell;

    /// hdiutil, whose attach leaves the programs of `holds` in the mount folder; a cancel arrives during it.
    /// Only the detach that forces works if it is `stuck`.
    struct Hdiutil {
        holds: &'static [&'static str],
        code: i32,
        stuck: bool,
        cancel: Option<Control>,
        calls: RefCell<Vec<String>>,
        at: RefCell<PathBuf>,
    }

    impl Steps for Hdiutil {
        fn run(&self, cmd: Command, _: &str, _: Duration, _: &Control) -> Result<Done, Error> {
            let args: Vec<_> = cmd.get_args().collect();
            let force = args.iter().any(|a| *a == "-force");
            self.calls.borrow_mut().push(if force { "force".into() } else { args[0].to_string_lossy().into_owned() });
            if args[0] == "attach" {
                let at = PathBuf::from(args[args.len() - 2]);
                let programs = at.join("MKVToolNix.app/Contents/MacOS");
                if !self.holds.is_empty() {
                    std::fs::create_dir_all(programs.join("libs")).unwrap();
                }
                for name in self.holds {
                    std::fs::write(programs.join(name), "x").unwrap();
                }
                // as in the real image
                if self.holds.contains(&REAL_QT) {
                    std::os::unix::fs::symlink("libQt6Core.6.11.dylib", programs.join("libs").join(MAC_QT)).unwrap();
                }
                *self.at.borrow_mut() = at;
                if let Some(c) = &self.cancel {
                    c.cancel();
                }
            } else if force || !self.stuck {
                std::fs::remove_dir_all(self.at.borrow().join("MKVToolNix.app")).unwrap();
            }
            Ok(Done { code: Some(self.code), ..Done::default() })
        }
    }

    /// Unpacks an image that `holds` these: the result, hdiutil's commands, and whether the mount folder is gone.
    fn dmg(holds: &'static [&'static str], code: i32, stuck: bool, cancel: bool, mounted: fn(&Path) -> bool) -> (Result<(), Why>, Vec<String>, bool) {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("synmux-dmg-{}", std::process::id()));
        let (tmp, bin) = (dir.join("tmp"), dir.join("bin"));
        std::fs::create_dir_all(&tmp).unwrap();
        std::fs::create_dir_all(&bin).unwrap();
        let ctl = Control::new();
        let steps = Hdiutil { holds, code, stuck, cancel: cancel.then(|| ctl.clone()), calls: Default::default(), at: Default::default() };
        let result = op(&steps, &Tools::at(&dir), &ctl).unpack_dmg(&dir.join("archive"), &tmp, &bin, mounted);
        let at = steps.at.borrow().clone();
        if result.is_ok() {
            for (name, mode) in [("mkvmerge", 0o755), ("mkvextract", 0o755), ("libs/libQt6Core.6.dylib", 0o644)] {
                let m = std::fs::symlink_metadata(bin.join(name)).unwrap();
                assert!(m.is_file() && m.permissions().mode() & 0o777 == mode, "{name}");
            }
        }
        std::fs::remove_dir_all(&dir).unwrap();
        (result, steps.calls.into_inner(), !at.exists())
    }

    fn there(at: &Path) -> bool {
        at.join("MKVToolNix.app").exists()
    }

    const REAL_QT: &str = "libs/libQt6Core.6.11.dylib";
    const ALL: &[&str] = &["mkvmerge", "mkvextract", REAL_QT];

    // one test: they would take each other's mount folder
    #[test]
    fn a_disk_image_is_detached_however_it_ends() {
        let (result, calls, gone) = dmg(ALL, 0, false, false, there);
        assert!(result.is_ok() && gone);
        assert_eq!(calls, ["attach", "detach"]);
        let (result, calls, gone) = dmg(ALL, 0, true, false, there);
        assert!(result.is_ok() && gone);
        assert_eq!(calls, ["attach", "detach", "force"]);
        let (result, calls, gone) = dmg(ALL, 0, false, true, there);
        assert!(matches!(result, Err(Why::Cancelled)) && gone);
        assert_eq!(calls, ["attach", "detach"]);
        let (result, calls, gone) = dmg(&["mkvmerge", REAL_QT], 0, false, false, there);
        assert!(matches!(result, Err(Why::Bad(_))) && gone);
        assert_eq!(calls, ["attach", "detach"]);
        // what is no mount is not detached, whatever attach said
        for code in [0, 1] {
            let (result, calls, gone) = dmg(&[], code, false, false, mounted);
            assert!(matches!(result, Err(Why::Pc(_))) && gone);
            assert_eq!(calls, ["attach"]);
        }
        assert!(mounted(Path::new("/dev")));
    }

    /// The real one, which signs in to GitHub's API with GH_TOKEN: a CI's address is out of anonymous requests.
    #[cfg(target_os = "macos")]
    struct SignedIn;

    #[cfg(target_os = "macos")]
    impl Steps for SignedIn {
        fn run(&self, mut cmd: Command, what: &str, limit: Duration, ctl: &Control) -> Result<Done, Error> {
            let api = cmd.get_args().any(|a| a.to_string_lossy().starts_with("https://api.github.com/"));
            if let Some(token) = std::env::var("GH_TOKEN").ok().filter(|t| api && !t.is_empty()) {
                cmd.arg("-H").arg(format!("Authorization: Bearer {token}"));
            }
            Real.run(cmd, what, limit, ctl)
        }
    }

    /// The real sites and programs, with the ffmpeg of the PATH for the self-tests. What is installed stays in
    /// SYNMUX_TEST_TOOLS, if that is set.
    #[cfg(target_os = "macos")]
    #[test]
    #[ignore = "downloads from the network"]
    fn installs_from_the_network() {
        let kept = std::env::var_os("SYNMUX_TEST_TOOLS").map(PathBuf::from);
        let dir = kept.clone().unwrap_or_else(|| std::env::temp_dir().join(format!("synmux-mac-install-{}", std::process::id())));
        std::fs::create_dir_all(&dir).unwrap();
        let tools = Tools::at(&dir);
        for tool in [Tool::Mkvtoolnix, Tool::SvtAv1, Tool::DoviTool, Tool::Hdr10plusTool] {
            let report = update_with(&SignedIn, &tools, Kind::One(tool), &Control::new(), &mut |_, _| {}).unwrap();
            assert!(matches!(report.tools[..], [(_, Outcome::Updated { .. })]), "{report:?}");
            let item = list(&tools, &Control::new()).into_iter().find(|i| i.tool == tool).unwrap();
            assert!(item.present && !item.system && !item.version.is_empty(), "{item:?}");
        }
        if kept.is_none() {
            std::fs::remove_dir_all(&dir).unwrap();
        }
    }

    #[test]
    fn the_files_of_a_debian_package() {
        let dir = std::env::temp_dir().join(format!("synmux-deb-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let part = |name: &str, data: &str| format!("{name:<16}{:<32}{:<10}`\n{data}{}", "0", data.len(), if data.len() % 2 == 1 { "\n" } else { "" });
        let read = |text: &str| {
            std::fs::write(dir.join("archive"), text).unwrap();
            deb_data(&dir.join("archive"), &dir).map(|n| n.map(|n| std::fs::read_to_string(dir.join(n)).unwrap()))
        };
        let head = format!("!<arch>\n{}{}", part("debian-binary", "2.0"), part("control.tar.xz", "odd"));
        assert_eq!(read(&(head.clone() + &part("data.tar.zst", "files"))).unwrap().as_deref(), Some("files"));
        // no files, cut short, a size that is none
        assert!(read(&head).is_err());
        assert!(read(&(head.clone() + &part("data.tar.xz", "files")[..62])).is_err());
        assert!(read(&(head + &part("x", "files").replace("5  ", "-5 "))).is_err());
        // not a package
        assert!(read("\u{1}7z").unwrap().is_none() && read("").unwrap().is_none());
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
