// TensorRT, an optional faster way to run AI models on NVIDIA cards: NVIDIA's libraries and vs-mlrt's plugin, for
// the filter engine's Python, installed in <tools dir>/tensorrt. Each install is a new folder. Windows only.
use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::time::Duration;

use crate::convert::run::Control;
use crate::tools::engine::{
    busy, curl, delete_dir, engine_command, folders, has_passed, hold, is_id, new_dir, result_line, system_dir, Lock,
    tail, value, write_synced, Engine, Error, NewDir, Outcome, Real, Steps, MIN, PASSED,
};
use crate::tools::{self, Tools};

pub const VERSION: &str = "11.5.0.63";

struct Wheel {
    file: &'static str,
    url: &'static str,
    bytes: u64,
    sha256: &'static str,
}

/// The libraries, their Python bindings and the VapourSynth plugin. Raise them together with the app.
const WHEELS: [Wheel; 3] = [
    Wheel {
        file: "tensorrt_cu13_libs-11.5.0.63-py3-none-win_amd64.whl",
        url: "https://pypi.nvidia.com/tensorrt-cu13-libs/tensorrt_cu13_libs-11.5.0.63-py3-none-win_amd64.whl",
        bytes: 1_958_038_086,
        sha256: "d656f2e523e822993915ef8d7b70557afab69182f19315ddc8c326eacef2d645",
    },
    Wheel {
        file: "tensorrt_cu13_bindings-11.5.0.63-cp314-none-win_amd64.whl",
        url: "https://pypi.nvidia.com/tensorrt-cu13-bindings/tensorrt_cu13_bindings-11.5.0.63-cp314-none-win_amd64.whl",
        bytes: 901_374,
        sha256: "a0485052f56c0ffe1fab3784db3581e818fd5ad6ad5e1e41c1384cf95d31d8f6",
    },
    Wheel {
        file: "vapoursynth_mlrt_trt-17.1.1-py3-none-win_amd64.whl",
        url: "https://files.pythonhosted.org/packages/7a/7a/90962c02fddc8ebea64e8fa73cd1a6cabf1cf7e633efbd90740ace1aac06/vapoursynth_mlrt_trt-17.1.1-py3-none-win_amd64.whl",
        bytes: 208_493,
        sha256: "ede755d35a0e77c088e0a688dbaeec766e04c46e6ceab5142e8d68f2727c19eb",
    },
];

const PYTHON: &str = "cp314";
/// What cuDriverGetVersion() must say at least.
const CUDA_MIN: u32 = 13_000;
const MARKER: &str = "synmux-tensorrt.txt";
const FREE_NEEDED: u64 = 9 << 29; // 4.5 GB
const DOWNLOAD_TIME: Duration = Duration::from_secs(6 * 3600);
const UNPACK_TIME: Duration = Duration::from_secs(10 * 60);
const TEST_TIME: Duration = Duration::from_secs(5 * 60);
const SCRIPT: &str = include_str!("tensorrt.py");
const FILTER: &str = crate::filters::filter::FILTER_PY;

#[doc(hidden)]
pub fn pins() -> [(u64, String); 3] {
    WHEELS.map(|w| (w.bytes, w.sha256.to_string()))
}

/// The graphics card filter.py uses, as CUDA knows it, and the engine's Python.
struct Card {
    /// Compute capability, e.g. "8.9".
    cc: String,
    cuda: u32,
    device: u32,
    python: String,
}

impl Card {
    fn parse(line: &str) -> Option<Card> {
        let lines = line.replace(' ', "\n");
        Some(Card {
            cc: value(&lines, "cc")?.to_string(),
            cuda: value(&lines, "cuda")?.parse().ok()?,
            device: value(&lines, "device")?.parse().ok()?,
            python: value(&lines, "python")?.to_string(),
        })
    }

    /// The builder library for this card, or why TensorRT cannot be used.
    fn builder(&self) -> Result<String, Error> {
        if self.python != PYTHON {
            return Err(Error::Failed("TensorRT needs a filter engine with Python 3.14".into()));
        }
        let (major, minor) = self.cc.split_once('.').unwrap_or_default();
        let sm = match (major, minor) {
            ("7", "5") | ("8", "0") | ("8", "6") | ("8", "9") | ("9", "0") => format!("{major}{minor}"),
            ("10", _) => "100".into(),
            ("12", _) => "120".into(),
            _ => return Err(Error::Failed("This card is not supported by TensorRT".into())),
        };
        if self.cuda < CUDA_MIN {
            return Err(Error::Failed("Update the NVIDIA driver first".into()));
        }
        Ok(format!("nvinfer_builder_resource_sm{sm}_11.dll"))
    }

    /// The lines of `passed`.
    fn passed(&self, builder: &str) -> String {
        format!("version={VERSION}\ncc={}\nbuilder={builder}\npython={}\n", self.cc, self.python)
    }
}

/// An install that can be used. While it (or a clone) lives, its folder cannot be removed.
#[derive(Clone, Debug)]
pub struct TensorRt {
    pub dir: PathBuf,
    /// The CUDA device number of filter.py's card.
    pub device: u32,
    pub(crate) cc: String,
    _marker: Arc<File>,
}

impl TensorRt {
    /// The lock of an operation on the installs; None when another one has it.
    pub(crate) fn busy(&self) -> Result<Option<Lock>, Error> {
        busy(self.dir.parent().unwrap_or(&self.dir))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    Absent,
    /// Installed for another card, version or Python.
    Outdated,
    /// The card would do; its driver is too old.
    OldDriver { installed: bool },
    /// Installed, but the card cannot use it, or could not be asked.
    Unusable,
    Installed,
}

fn root(tools: &Tools) -> PathBuf {
    let d = tools.dir();
    std::path::absolute(&d).unwrap_or(d).join("tensorrt")
}

/// The ids of the installs that passed their self-test, newest first.
pub(crate) fn installs(root: &Path, marker: &str) -> Vec<String> {
    let Ok(entries) = std::fs::read_dir(root) else { return Vec::new() };
    let mut ids: Vec<String> = entries
        .flatten()
        .filter_map(|e| e.file_name().into_string().ok())
        .filter(|n| has_passed(root, n) && root.join(n).join(marker).is_file())
        .collect();
    ids.sort_by(|a, b| b.cmp(a));
    ids
}

/// The newest install, if it was made for this card and Python.
fn open(root: &Path, card: &Card) -> Option<TensorRt> {
    let dir = root.join(installs(root, MARKER).into_iter().next()?);
    let marker = hold(&dir.join(MARKER)).ok()?;
    let passed = std::fs::read_to_string(dir.join(PASSED)).ok()?;
    (passed == card.passed(&card.builder().ok()?)).then(|| TensorRt { dir, device: card.device, cc: card.cc.clone(), _marker: Arc::new(marker) })
}

/// A process of the engine's Python in `dir`; no CUDA_ variable of the user's changes the device numbers.
fn python(engine: &Engine, dir: &Path) -> Command {
    let mut c = engine_command(dir, &engine.python);
    plain_devices(&mut c);
    c.arg("-B");
    c
}

/// Leaves out the CUDA_ variables, some of which change the device numbers.
pub(crate) fn plain_devices(c: &mut Command) {
    for (name, _) in std::env::vars_os() {
        if name.to_string_lossy().to_ascii_uppercase().starts_with("CUDA_") {
            c.env_remove(&name);
        }
    }
}

/// Puts the scripts (name, text) in <root>/scripts.
pub(crate) fn write_scripts(root: &Path, noun: &str, files: &[(&str, &str)]) -> Result<PathBuf, Error> {
    let dir = root.join("scripts");
    let failed = |e: std::io::Error| Error::Failed(format!("Cannot write the {noun} script: {e}"));
    std::fs::create_dir_all(&dir).map_err(failed)?;
    for &(name, text) in files {
        let path = dir.join(name);
        if std::fs::read_to_string(&path).ok().as_deref() != Some(text) {
            // renamed into place: another window's Python may be reading it
            let new = dir.join(format!("{name}.{}.{:?}.tmp", std::process::id(), std::thread::current().id()));
            let done = std::fs::write(&new, text).and_then(|()| std::fs::rename(&new, &path));
            if done.is_err() {
                let _ = std::fs::remove_file(&new);
            }
            done.map_err(failed)?;
        }
    }
    Ok(dir)
}

/// Puts the script, and the filter.py it asks about the card, in <root>/scripts.
fn scripts(root: &Path) -> Result<PathBuf, Error> {
    write_scripts(root, "TensorRT", &[("tensorrt.py", SCRIPT), ("filter.py", FILTER)])
}

/// The result line of a run of the script, or why there is none.
pub(crate) fn said(steps: &dyn Steps, cmd: Command, name: &str, timeout: Duration, ctl: &Control) -> Result<String, Error> {
    let done = steps.run(cmd, name, timeout, ctl)?;
    match result_line(&done.stdout) {
        Some(Ok(rest)) if done.code == Some(0) => Ok(rest),
        Some(Err(why)) => Err(Error::Failed(format!("{name} failed at {why}"))),
        _ => Err(Error::Failed(format!("{name} crashed: {}", tail(&done.stderr)))),
    }
}

fn query(steps: &dyn Steps, engine: &Engine, root: &Path, ctl: &Control) -> Result<Card, Error> {
    let dir = scripts(root)?;
    let mut c = python(engine, &dir);
    c.arg(dir.join("tensorrt.py")).arg("card");
    let line = said(steps, c, "Checking the card", MIN, ctl)?;
    Card::parse(&line).ok_or_else(|| Error::Failed(format!("Checking the card: unexpected answer {line}")))
}

/// None: nothing is installed and the card cannot use TensorRT, or there is no filter engine. Runs the engine's Python.
pub fn status(tools: &Tools) -> Option<State> {
    status_with(&Real, tools)
}

#[doc(hidden)]
pub fn status_with(steps: &dyn Steps, tools: &Tools) -> Option<State> {
    if !cfg!(windows) {
        return None;
    }
    let engine = Engine::find(tools)?;
    let root = root(tools);
    let unusable = (!installs(&root, MARKER).is_empty()).then_some(State::Unusable);
    if !steps.nvenc() {
        return unusable;
    }
    let Ok(card) = query(steps, &engine, &root, &Control::new()) else { return unusable };
    if card.builder().is_err() {
        // the same card with a new enough driver
        return if (Card { cuda: CUDA_MIN, ..card }).builder().is_ok() { Some(State::OldDriver { installed: unusable.is_some() }) } else { unusable };
    }
    Some(match open(&root, &card) {
        Some(_) => State::Installed,
        None if installs(&root, MARKER).is_empty() => State::Absent,
        None => State::Outdated,
    })
}

/// The install to use with the engine, if there is one. Runs the engine's Python.
pub fn find(tools: &Tools, control: &Control) -> Option<TensorRt> {
    find_with(&Real, tools, control)
}

#[doc(hidden)]
pub fn find_with(steps: &dyn Steps, tools: &Tools, control: &Control) -> Option<TensorRt> {
    let root = root(tools);
    if !cfg!(windows) || !steps.nvenc() || installs(&root, MARKER).is_empty() {
        return None;
    }
    let card = query(steps, &Engine::find(tools)?, &root, control).ok()?;
    open(&root, &card)
}

/// All but the newest install: what an abandoned install or removal left, and one that was in use when replaced.
/// Only under the lock.
pub(crate) fn sweep(root: &Path, marker: &str) {
    let newest = installs(root, marker).into_iter().next();
    for old in folders(root, marker, &|id| newest.as_deref() == Some(id)) {
        delete_dir(&old);
    }
}

/// Removes the abandoned folders, unless an operation is running.
pub fn clean(tools: &Tools) {
    clean_root(&root(tools), MARKER);
}

pub(crate) fn clean_root(root: &Path, marker: &str) {
    if !cfg!(windows) || !root.is_dir() {
        return;
    }
    if let Ok(Some(_lock)) = busy(root) {
        sweep(root, marker);
    }
}

/// Removes every install. One in use stays.
pub fn remove(tools: &Tools) -> Result<Outcome, Error> {
    remove_root(&root(tools), MARKER, "TensorRT")
}

pub(crate) fn remove_root(root: &Path, marker: &str, noun: &str) -> Result<Outcome, Error> {
    let Some(_lock) = busy(root)? else { return Ok(Outcome::Busy) };
    let mut left = false;
    for dir in folders(root, marker, &|_| false) {
        left |= !delete_dir(&dir) && dir.exists();
    }
    if left {
        return Err(Error::Failed(format!("{noun} could not be removed: it is in use")));
    }
    Ok(Outcome::UpToDate)
}

/// Downloads, unpacks and tests TensorRT. `progress` gets the stage and a fraction 0..1.
pub fn install(tools: &Tools, control: &Control, progress: &mut dyn FnMut(String, f32)) -> Result<Outcome, Error> {
    install_with(&Real, tools, control, progress)
}

#[doc(hidden)]
pub fn install_with(steps: &dyn Steps, tools: &Tools, ctl: &Control, progress: &mut dyn FnMut(String, f32)) -> Result<Outcome, Error> {
    if !cfg!(windows) {
        return Err(Error::Failed("TensorRT is not available on this system".into()));
    }
    let mut stage = |name: &str, fraction: f32| {
        if ctl.cancelled() {
            return Err(Error::Cancelled);
        }
        progress(name.to_string(), fraction);
        Ok(())
    };
    let engine = Engine::find(tools).ok_or_else(|| Error::Failed("The filter engine is not installed".into()))?;
    if !steps.nvenc() {
        return Err(Error::Failed("TensorRT needs an NVIDIA graphics card".into()));
    }
    let root = root(tools);
    let Some(_lock) = busy(&root)? else { return Ok(Outcome::Busy) };
    stage("Checking the card", 0.0)?;
    let card = query(steps, &engine, &root, ctl)?;
    let builder = card.builder()?;
    sweep(&root, MARKER);
    if steps.free_space(&root).is_some_and(|n| n < FREE_NEEDED) {
        return Err(Error::Failed("TensorRT needs 4.5 GB of free disk space".into()));
    }

    let mut new = new_dir(&root, MARKER, "TensorRT")?;
    let dir = new.0.clone();
    let tmp = dir.join("tmp");
    let run = |mut cmd: Command, name: &str, timeout: Duration| {
        cmd.env("TEMP", &tmp).env("TMP", &tmp);
        let done = steps.run(cmd, name, timeout, ctl)?;
        if done.code != Some(0) {
            return Err(Error::Failed(format!("{name} failed: {}", tail(&done.stderr))));
        }
        Ok(())
    };

    let pins = steps.tensorrt_pins();
    let files: Vec<_> = WHEELS.iter().zip(&pins).map(|(w, (bytes, sha256))| (w.file, w.url, *bytes, sha256.as_str())).collect();
    download(steps, ctl, &tmp, "TensorRT", &files, &mut stage)?;

    stage("Unpacking TensorRT", 0.88)?;
    let libs = ["nvinfer_11.dll", "nvinfer_plugin_11.dll", "nvonnxparser_11.dll", &builder].map(|d| format!("tensorrt_libs/{d}"));
    let mut members = [
        libs.to_vec(),
        vec!["tensorrt_bindings/tensorrt.cp314-win_amd64.pyd".into(), "tensorrt_bindings/__init__.py".into()],
        vec!["vapoursynth/plugins/trt/vstrt.dll".into()],
    ];
    members[0].push("tensorrt_libs/__init__.py".into());
    members[0].push(format!("tensorrt_cu13_libs-{VERSION}.dist-info/LICENSE.txt"));
    members[1].push(format!("tensorrt_cu13_bindings-{VERSION}.dist-info/LICENSE.txt"));
    members[2].push("vapoursynth_mlrt_trt-17.1.1.dist-info/licenses/vs-mlrt/LICENSE".into());
    for (wheel, wanted) in WHEELS.iter().zip(&members) {
        let mut c = tools::command(&system_dir().join("tar.exe"));
        c.current_dir(&dir).arg("-xf").arg(format!("tmp\\{}", wheel.file)).args(wanted);
        run(c, "Unpacking TensorRT", UNPACK_TIME)?;
        // held by a scanner: it goes with tmp
        let _ = std::fs::remove_file(tmp.join(wheel.file));
    }
    if let Some(dll) = libs.iter().find(|d| !steps.nvidia(&dir.join(d))) {
        return Err(Error::Failed(format!("TensorRT: {dll} is not signed by NVIDIA")));
    }

    stage("Testing TensorRT", 0.92)?;
    let mut c = python(&engine, &dir);
    c.arg(scripts(&root)?.join("tensorrt.py")).arg("test").arg(card.device.to_string());
    c.env("TEMP", &tmp).env("TMP", &tmp);
    said(steps, c, "The TensorRT self-test", TEST_TIME, ctl)?;

    stage("Finishing", 0.99)?;
    finish(&root, &mut new, MARKER, "TensorRT", &card.passed(&builder))?;
    progress("Done".to_string(), 1.0);
    Ok(Outcome::Installed { version: VERSION.into() })
}

/// Downloads each (file, url, size, sha256) into `tmp` and checks it; the first 0.85 of the progress.
pub(crate) fn download(
    steps: &dyn Steps,
    ctl: &Control,
    tmp: &Path,
    noun: &str,
    files: &[(&str, &str, u64, &str)],
    stage: &mut dyn FnMut(&str, f32) -> Result<(), Error>,
) -> Result<(), Error> {
    let total = files.iter().map(|f| f.2).sum::<u64>().max(1);
    let name = format!("Downloading {noun}");
    let mut before = 0;
    for &(file, url, bytes, sha256) in files {
        let to = tmp.join(file);
        let fraction = |n: u64| 0.85 * (before + n.min(bytes)) as f32 / total as f32;
        stage(&name, fraction(0))?;
        let mut c = curl(tmp, &to, DOWNLOAD_TIME);
        c.arg("--max-filesize").arg(bytes.to_string()).arg(url);
        c.env("TEMP", tmp).env("TMP", tmp);
        let done = steps.run_watched(c, "Download", DOWNLOAD_TIME, ctl, &mut || {
            let n = std::fs::metadata(&to).map_or(0, |m| m.len());
            let _ = stage(&name, fraction(n));
        })?;
        if done.code != Some(0) {
            return Err(Error::Failed(format!("Download failed: {}", tail(&done.stderr))).download(url));
        }
        stage("Checking the download", fraction(bytes))?;
        if std::fs::metadata(&to).map_or(true, |m| m.len() != bytes) {
            return Err(Error::Failed(format!("{file}: the download does not have the expected size")));
        }
        if sha256_file(&to, ctl)? != sha256 {
            return Err(Error::Failed(format!("{file}: the download does not match its sha256")));
        }
        before += bytes;
    }
    Ok(())
}

/// The new install passed: it is marked so and the others are removed.
pub(crate) fn finish(root: &Path, new: &mut NewDir, marker: &str, noun: &str, passed: &str) -> Result<(), Error> {
    let dir = new.0.clone();
    let tmp = dir.join("tmp");
    let failed = |e: std::io::Error| Error::Failed(format!("Cannot finish {noun}: {e}"));
    // a scanner may hold a new file for a moment
    let mut tries = 0;
    while let Err(e) = std::fs::remove_dir_all(&tmp) {
        if tries == 20 {
            return Err(failed(e));
        }
        tries += 1;
        std::thread::sleep(Duration::from_millis(100));
    }
    write_synced(&dir.join(PASSED), passed).map_err(failed)?;
    new.1 = true;
    let id = dir.file_name().and_then(|n| n.to_str()).filter(|n| is_id(n)).unwrap_or_default();
    for old in folders(root, marker, &|n| n == id) {
        delete_dir(&old);
    }
    Ok(())
}

/// Lowercase hex, read in pieces: for files too big to hold.
#[doc(hidden)]
#[cfg(windows)]
pub fn sha256_file(path: &Path, ctl: &Control) -> Result<String, Error> {
    use windows_sys::Win32::Security::Cryptography::{
        BCryptCreateHash, BCryptDestroyHash, BCryptFinishHash, BCryptHashData, BCRYPT_SHA256_ALG_HANDLE,
    };
    let failed = |e: std::io::Error| Error::Failed(format!("Cannot read {}: {e}", path.display()));
    let mut file = File::open(path).map_err(failed)?;
    let mut hash = std::ptr::null_mut();
    // SAFETY: the pseudo handle of SHA-256; the system allocates the hash object.
    if unsafe { BCryptCreateHash(BCRYPT_SHA256_ALG_HANDLE, &mut hash, std::ptr::null_mut(), 0, std::ptr::null(), 0, 0) } != 0 {
        return Err(Error::Failed("Cannot compute a sha256".into()));
    }
    let mut out = [0u8; 32];
    let mut buf = vec![0u8; 1 << 20];
    let done = (|| loop {
        if ctl.cancelled() {
            return Err(Error::Cancelled);
        }
        let n = file.read(&mut buf).map_err(failed)?;
        // SAFETY: a live hash, and buffers with their own lengths.
        let status = unsafe {
            if n == 0 {
                BCryptFinishHash(hash, out.as_mut_ptr(), 32, 0)
            } else {
                BCryptHashData(hash, buf.as_ptr(), n as u32, 0)
            }
        };
        if status != 0 {
            return Err(Error::Failed("Cannot compute a sha256".into()));
        }
        if n == 0 {
            return Ok(());
        }
    })();
    // SAFETY: created above, destroyed once.
    unsafe { BCryptDestroyHash(hash) };
    done?;
    Ok(out.iter().map(|b| format!("{b:02x}")).collect())
}

#[cfg(not(windows))]
pub fn sha256_file(path: &Path, ctl: &Control) -> Result<String, Error> {
    use sha2::{Digest, Sha256};
    let failed = |e: std::io::Error| Error::Failed(format!("Cannot read {}: {e}", path.display()));
    let mut file = File::open(path).map_err(failed)?;
    let (mut hash, mut buf) = (Sha256::new(), vec![0u8; 1 << 20]);
    loop {
        if ctl.cancelled() {
            return Err(Error::Cancelled);
        }
        match file.read(&mut buf).map_err(failed)? {
            0 => return Ok(hash.finalize().iter().map(|b| format!("{b:02x}")).collect()),
            n => hash.update(&buf[..n]),
        }
    }
}
