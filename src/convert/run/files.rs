// Moving files without overwriting, the work folder and the filter script.
use super::*;
use crate::media::files;

pub(super) use crate::media::files::{attachment_names, clean_name, out_folder, output_path, script_format};

/// An absolute `\\?\` path (wide, NUL-terminated) so MoveFileExW is not held to 260 characters.
#[cfg(windows)]
fn verbatim(p: &Path) -> Vec<u16> {
    use std::os::windows::ffi::OsStrExt;
    let abs = std::path::absolute(p).unwrap_or_else(|_| p.to_path_buf());
    let mut w: Vec<u16> = abs.as_os_str().encode_wide().collect();
    let pre = |s: &str| s.encode_utf16().collect::<Vec<u16>>();
    if !w.starts_with(&pre(r"\\?\")) && !w.starts_with(&pre(r"\\.\")) {
        if w.starts_with(&pre(r"\\")) {
            w.splice(0..2, pre(r"\\?\UNC\"));
        } else {
            w.splice(0..0, pre(r"\\?\"));
        }
    }
    w.push(0);
    w
}

/// Renames `from` to `to`, failing with AlreadyExists when `to` exists (std::fs::rename would replace it).
pub fn move_noreplace(from: &Path, to: &Path) -> std::io::Result<()> {
    #[cfg(windows)]
    {
        use windows_sys::Win32::Storage::FileSystem::MoveFileExW;
        let (f, t) = (verbatim(from), verbatim(to));
        // SAFETY: both are NUL-terminated wide strings that live through the call; flags 0 = no replace.
        if unsafe { MoveFileExW(f.as_ptr(), t.as_ptr(), 0) } == 0 {
            return Err(std::io::Error::last_os_error());
        }
        Ok(())
    }
    #[cfg(not(windows))]
    {
        use std::os::unix::ffi::OsStrExt;
        let cstr = |p: &Path| std::ffi::CString::new(p.as_os_str().as_bytes()).map_err(std::io::Error::other);
        let (f, t) = (cstr(from)?, cstr(to)?);
        // SAFETY: both are NUL-terminated and live through the call.
        let rc = unsafe { libc::renameat2(libc::AT_FDCWD, f.as_ptr(), libc::AT_FDCWD, t.as_ptr(), libc::RENAME_NOREPLACE) };
        if rc == 0 {
            return Ok(());
        }
        let e = std::io::Error::last_os_error();
        // only an unsupported flag or filesystem falls back; a hard link fails when the target exists
        match e.raw_os_error() {
            Some(libc::EINVAL) | Some(libc::ENOSYS) | Some(libc::EXDEV) | Some(libc::ENOTSUP) => {
                std::fs::hard_link(from, to)?;
                std::fs::remove_file(from)
            }
            _ => Err(e),
        }
    }
}

/// Moves `from` to `desired`, or to "name (2).ext" ... when that is taken. Returns where it went.
pub fn place(from: &Path, desired: &Path) -> std::io::Result<PathBuf> {
    let dir = desired.parent().map(Path::to_path_buf).unwrap_or_default();
    let name = desired.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    for n in 1..10_000usize {
        let cand = if n == 1 { desired.to_path_buf() } else { dir.join(files::with_counter(&name, n)) };
        match move_noreplace(from, &cand) {
            Ok(()) => return Ok(cand),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        }
    }
    Err(std::io::Error::new(std::io::ErrorKind::AlreadyExists, "no free name"))
}

/// filter.py's name in the job's temp folder.
pub(super) const SCRIPT: &str = "filter.py";

/// The user's script's.
pub(super) const OWN_SCRIPT: &str = "script.vpy";

/// How long a probe may take (a GPU's models may have to be compiled).
pub(super) const PROBE_LIMIT: Duration = Duration::from_secs(120);

/// The last probe's answer and what it was for: the script's text and path, the engine and the arguments.
type Probed = ((Arc<[u8]>, PathBuf, PathBuf, Vec<String>), String);
static PROBED: Mutex<Option<Probed>> = Mutex::new(None);

pub(super) fn script_gone(path: &Path) -> String {
    format!("The script is gone: {}", path.file_name().unwrap_or_default().to_string_lossy())
}

/// The text of the user's script, to go with the options (`Filters::script_text`).
pub fn read_script(path: &Path) -> Result<Arc<[u8]>, String> {
    // what it imports may have changed as well: ask it again
    *lock(&PROBED) = None;
    std::fs::read(path).map(Arc::from).map_err(|_| script_gone(path))
}

static TMP_N: AtomicU32 = AtomicU32::new(0);

pub(super) fn make_tmp(dir: &Path) -> std::io::Result<PathBuf> {
    loop {
        let p = dir.join(format!(".synmux-{}-{}", std::process::id(), TMP_N.fetch_add(1, Ordering::Relaxed)));
        match std::fs::create_dir(&p) {
            Ok(()) => return Ok(p),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        }
    }
}

pub(super) fn remove_tmp(p: &Path) {
    for _ in 0..15 {
        if std::fs::remove_dir_all(p).is_ok() || !p.exists() {
            return;
        }
        std::thread::sleep(Duration::from_millis(200)); // antivirus may hold a file for a moment
    }
}

/// The last model check, and the file and engine it was for.
static CHECKED: Mutex<Option<((PathBuf, PathBuf), filter::Model)>> = Mutex::new(None);

/// What tells a model file from another one under the same name: its length and time. An error when it is not there.
pub fn model_stamp(path: &Path) -> Result<String, String> {
    let gone = || format!("The model is gone: {}", path.file_name().unwrap_or_default().to_string_lossy());
    let file = std::fs::metadata(path).ok().filter(|m| m.is_file()).ok_or_else(gone)?;
    let time = file.modified().ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).ok_or_else(gone)?;
    Ok(format!("{}:{}", file.len(), time.as_nanos()))
}

/// Tries the model in filter.py, which must be in `tmp`; the answer is kept until the file or the engine changes.
pub(super) fn check_model(e: &Engine, tmp: &Path, ctl: &Control, path: &Path) -> R<filter::Model> {
    if !e.ort {
        return Err(Fail::msg(NO_ORT));
    }
    let stamp = model_stamp(path)?;
    let key = (path.to_path_buf(), e.dir.clone());
    if let Some((_, m)) = lock(&CHECKED).as_ref().filter(|c| c.0 == key && c.1.stamp == stamp) {
        return Ok(m.clone());
    }
    let mut cmd = engine::engine_command(&e.dir, &e.python);
    cmd.arg(tmp.join(SCRIPT)).arg(format!("check={}", path.display()));
    let (code, out, said) = run_task(ctl, cmd, &tmp.join("check.txt"), PROBE_LIMIT).map_err(|e| match e {
        // run_task speaks of a script
        Fail::Msg(m) if m.contains("took longer than") => Fail::msg(format!("The model took longer than {} s to load", PROBE_LIMIT.as_secs())),
        e => e,
    })?;
    match (code, filter::parse_model(&out, &stamp), said) {
        (Some(0), Some(m), _) => {
            *lock(&CHECKED) = Some((key, m.clone()));
            Ok(m)
        }
        (Some(2), _, Some(line)) => Err(Fail::Msg(line)),
        _ => Err(Fail::msg(format!("Filters: crashed with exit code {}", code.unwrap_or(-1)))),
    }
}

impl<'a> Runner<'a> {
    /// What the filters make of a track. With a script, filter.py is asked first, without any picture.
    pub(super) fn plan(&mut self, e: &Engine, v: &VideoInfo, fps: (u32, u32), f: &Filters, crop: Option<[u32; 4]>, ten_bit: bool) -> R<filter::Plan> {
        let Some(path) = &f.script else {
            let model = match &f.model {
                Some(path) => {
                    self.check()?;
                    self.begin_hold("Analysing");
                    Some(check_model(e, &self.tmp, self.ctl, path)?)
                }
                None => None,
            };
            if model.is_some() && matches!(v.color.transfer, Some(16) | Some(18)) {
                self.notes.push("HDR source: most AI models are made for SDR video".into());
            }
            return Ok(filter::plan(v, fps, f, crop, e.gpu, model.as_ref(), None, &mut self.notes)?);
        };
        let mut args = filter::plan(v, fps, f, crop, e.gpu, None, None, &mut Vec::new())?.args;
        args.push(format!("probe={}x{}@{}:{}:{}", v.width & !1, v.height & !1, fps.0, fps.1, if ten_bit { 10 } else { 8 }));
        let answer = self.probe(e, f.script_text.clone().unwrap_or_default(), path, args)?;
        let mut plan = filter::plan(v, fps, f, crop, e.gpu, None, Some(&answer), &mut self.notes)?;
        plan.args.push(format!("script={}", self.tmp.join(OWN_SCRIPT).display()));
        plan.args.push(format!("script_name={}", path.display()));
        Ok(plan)
    }

    fn probe(&mut self, e: &Engine, text: Arc<[u8]>, path: &Path, args: Vec<String>) -> R<filter::Answer> {
        let key = (text, path.to_path_buf(), e.dir.clone(), args);
        if let Some(a) = lock(&PROBED).as_ref().filter(|p| p.0 == key).and_then(|p| filter::parse_answer(&p.1)) {
            return Ok(a);
        }
        self.check()?;
        self.begin_hold("Analysing");
        let mut cmd = engine::engine_command(&e.dir, &e.python);
        cmd.arg(self.tmp.join(SCRIPT)).args(&key.3);
        if !e.gpu && !e.vulkan.is_empty() {
            cmd.arg(format!("vulkan={}", e.vulkan));
        }
        cmd.arg(format!("script={}", self.tmp.join(OWN_SCRIPT).display())).arg(format!("script_name={}", path.display()));
        let (code, out, said) = run_task(self.ctl, cmd, &self.tmp.join("probe.txt"), PROBE_LIMIT)?;
        match (code, filter::parse_answer(&out), said) {
            (Some(0), Some(a), _) => {
                *lock(&PROBED) = Some((key, out));
                Ok(a)
            }
            (Some(0), None, _) => Err(Fail::msg("Filters: script: it ended without an answer")),
            (Some(2), _, Some(line)) => Err(Fail::Msg(line)),
            _ => Err(Fail::msg(format!("Filters: crashed with exit code {}", code.unwrap_or(-1)))),
        }
    }
}
