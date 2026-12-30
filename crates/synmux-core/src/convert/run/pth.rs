// PyTorch models as the AI model: the optional tool converts each once to ONNX, kept in <runtime>/models under
// the file's sha256 with a .check beside it (a picture and torch's answer, which the card must give too).
use super::*;
use std::borrow::Cow;
use std::fs::File;
use crate::media::model::Row;
use crate::tools::engine::{busy, free_space, hold, Lock};
use crate::tools::pytorch;
use crate::tools::tensorrt::sha256_file;

const STAGE: &str = "Converting the model";
/// Raise it when pytorch.py converts in another way.
const CONVERTER_REV: u32 = 2;
const MAX_SOURCE: u64 = 1 << 30;
const LIMIT: Duration = Duration::from_secs(10 * 60);

/// The files converted or found by this process: the source, its stamp and the recipe, and the model made of it.
type Made = ((PathBuf, String, String), PathBuf);
static MADE: Mutex<Vec<Made>> = Mutex::new(Vec::new());

fn is_pytorch(path: &Path) -> bool {
    path.extension().is_some_and(|x| ["pth", "pt", "safetensors"].iter().any(|e| x.eq_ignore_ascii_case(e)))
}

fn name(path: &Path) -> String {
    path.file_name().unwrap_or_default().to_string_lossy().into_owned()
}

fn not_installed(path: &Path) -> String {
    if !pytorch::AVAILABLE {
        return "PyTorch models can only be used on Windows and Linux for now".into();
    }
    format!("Install PyTorch models in Settings to use {}", name(path))
}

/// Whether what opens this kind of model file is there; an error says what to do.
pub fn pytorch_ready(tools: &Tools, path: &Path) -> Result<(), String> {
    if is_pytorch(path) && pytorch::find(tools).is_none() {
        return Err(not_installed(path));
    }
    Ok(())
}

/// Where the converted models are kept: beside the tools folder.
pub(super) fn models_dir(tools: &Tools) -> PathBuf {
    let d = tools.dir();
    let d = std::path::absolute(&d).unwrap_or(d);
    d.parent().unwrap_or(&d).join("models")
}

fn recipe() -> String {
    format!("{}-{CONVERTER_REV}", pytorch::VERSION)
}

fn kept_at(dir: &Path, sha256: &str) -> PathBuf {
    dir.join(format!("{sha256}-{}.onnx", recipe()))
}

fn there(onnx: &Path) -> bool {
    onnx.is_file() && onnx.with_extension("check").is_file()
}

/// The lock of the converted models' folder, waited for. A preview during a pause does not wait: the paused run may
/// be the one that holds it.
fn folder_lock(dir: &Path, ctl: &Control) -> R<Lock> {
    loop {
        if ctl.cancelled() {
            return Err(Fail::Cancelled);
        }
        match busy(dir).map_err(|e| Fail::Msg(e.to_string()))? {
            Some(lock) => return Ok(lock),
            None if ctl.is_aside() => return Err(Fail::msg("A model is being converted: resume the run first")),
            None => std::thread::sleep(Duration::from_millis(250)),
        }
    }
}

/// Half the physical memory, at least 4 GB and at most 8.
fn memory_limit(physical: u64) -> u64 {
    (physical / 2).clamp(4 << 30, 8 << 30)
}

#[cfg(windows)]
fn physical_memory() -> u64 {
    use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
    // SAFETY: a zeroed struct with its size set, as the API wants.
    unsafe {
        let mut m: MEMORYSTATUSEX = std::mem::zeroed();
        m.dwLength = std::mem::size_of::<MEMORYSTATUSEX>() as u32;
        if GlobalMemoryStatusEx(&mut m) == 0 { 0 } else { m.ullTotalPhys }
    }
}

#[cfg(not(windows))]
fn physical_memory() -> u64 {
    // 0 where /proc is not there
    let text = std::fs::read_to_string("/proc/meminfo").unwrap_or_default();
    text.lines().find_map(|l| l.strip_prefix("MemTotal:")?.split_whitespace().next()?.parse::<u64>().ok()).map_or(0, |kb| kb * 1024)
}

/// The message for pytorch.py's code word; None: it gave none.
fn refusal(word: Option<&str>, file: &str) -> String {
    match word {
        Some("code") => format!("{file} carries code or is damaged and was not opened"),
        Some("torchscript") => format!("{file} is a TorchScript file, which is not supported"),
        Some("unknown") => format!("{file} is not a model Synmux knows. If its author has an .onnx file of it, choose that one"),
        Some("sizes") => format!("{file} needs picture sizes Synmux does not give"),
        Some("memory") => format!("{file} needs too much memory to convert"),
        Some("large") => format!("{file} is over 1 GB once converted"),
        _ => format!("{file} could not be converted"),
    }
}

/// Removes what an interrupted conversion left.
fn sweep(models: &Path) {
    let ours = |p: &PathBuf| {
        let n = name(p);
        n.ends_with(".tmp") && n.get(..64).is_some_and(engine::hex64)
    };
    for old in std::fs::read_dir(models).into_iter().flatten().flatten().map(|f| f.path()).filter(ours) {
        let _ = std::fs::remove_file(old);
    }
}

/// `f` with the .onnx made of each PyTorch file in its place. `stage` is told when a conversion starts.
pub(super) fn converted<'f>(tools: &Tools, e: &Engine, ctl: &Control, f: &'f Filters, stage: &mut dyn FnMut(&str)) -> R<Cow<'f, Filters>> {
    if !f.models().iter().any(|m| is_pytorch(m.1)) {
        return Ok(Cow::Borrowed(f));
    }
    if !e.ort {
        return Err(Fail::msg(NO_ORT));
    }
    let mut out = f.clone();
    for (row, path) in f.models() {
        if is_pytorch(path) {
            let onnx = Some(one(tools, e, ctl, path, stage)?);
            match row {
                Row::Model2 => out.model2 = onnx,
                _ => out.model = onnx,
            }
        }
    }
    Ok(Cow::Owned(out))
}

fn one(tools: &Tools, e: &Engine, ctl: &Control, path: &Path, stage: &mut dyn FnMut(&str)) -> R<PathBuf> {
    // its marker is held until the end
    let torch = pytorch::find(tools).ok_or_else(|| Fail::msg(not_installed(path)))?;
    let file = name(path);
    let key = (path.to_path_buf(), model_stamp(path)?, recipe());
    let dir = models_dir(tools);
    if let Some((_, onnx)) = lock(&MADE).iter().find(|m| m.0 == key && m.1.parent() == Some(&*dir) && there(&m.1)) {
        return Ok(onnx.clone());
    }
    let unread = |e: std::io::Error| Fail::msg(format!("Cannot read the model {file}: {e}"));
    // held until converted: on Windows it cannot change under the name its sha256 gives; elsewhere it is hashed again
    // after the conversion
    let source = hold(path).map_err(unread)?;
    let size = source.metadata().map_err(unread)?.len();
    if size > MAX_SOURCE {
        return Err(Fail::msg(format!("{file} is over 1 GB")));
    }
    let sha256 = sha256_of(path, ctl)?;
    let onnx = kept_at(&dir, &sha256);
    if !there(&onnx) {
        convert(&torch, e, ctl, path, size, &sha256, &onnx, stage)?;
    }
    let mut made = lock(&MADE);
    made.retain(|m| m.0 != key);
    made.push((key, onnx.clone()));
    Ok(onnx)
}

fn sha256_of(path: &Path, ctl: &Control) -> R<String> {
    sha256_file(path, ctl).map_err(|e| match e {
        engine::Error::Cancelled => Fail::Cancelled,
        e => Fail::Msg(e.to_string()),
    })
}

fn convert(torch: &pytorch::PyTorch, e: &Engine, ctl: &Control, path: &Path, size: u64, sha256: &str, onnx: &Path, stage: &mut dyn FnMut(&str)) -> R<()> {
    let file = name(path);
    let dir = onnx.parent().unwrap_or(onnx);
    let failed = |e: std::io::Error| Fail::msg(format!("Cannot write the converted model: {e}"));
    stage(STAGE);
    // another window may convert the same one: looked at again under the lock
    let _lock = folder_lock(dir, ctl)?;
    if there(onnx) {
        return Ok(());
    }
    sweep(dir);
    if free_space(dir).is_some_and(|n| n < 3 * size + (200 << 20)) {
        return Err(Fail::msg(format!("There is not enough free disk space to convert {file}")));
    }
    let check = onnx.with_extension("check");
    let tmp = |p: &Path| PathBuf::from(format!("{}.tmp", p.display()));
    let (model_tmp, check_tmp, answer) = (tmp(onnx), tmp(&check), tmp(&onnx.with_extension("out")));
    let done = (|| {
        let mut cmd = pytorch::converter(e, torch).map_err(|e| Fail::Msg(e.to_string()))?;
        cmd.arg(std::path::absolute(path).map_err(failed)?).arg(&model_tmp).arg(&check_tmp);
        let limit = memory_limit(physical_memory()) as usize;
        if cfg!(target_os = "linux") {
            // no job object holds it there: pytorch.py does
            cmd.arg(limit.to_string());
        }
        let (code, out, said, full) = match run_task_limited(ctl, cmd, &answer, LIMIT, limit, &mut || {}) {
            Ok(done) => done,
            Err(e @ (Fail::Cancelled | Fail::Memory(_))) => return Err(e),
            Err(Fail::Msg(why)) => {
                let _ = writeln!(std::io::stderr(), "{file}: {why}");
                return Err(Fail::Msg(refusal(None, &file)));
            }
        };
        let line = out.lines().rev().find_map(|l| l.strip_prefix("SYNMUX-RESULT "));
        if line != Some("ok") {
            let _ = writeln!(std::io::stderr(), "{file}: {code:?}: {}", line.map(str::to_string).or(said).unwrap_or_default().replace(char::is_control, " "));
            let word = line.and_then(|l| l.split(' ').nth(1));
            // a process that died at its limit says nothing, or only that it failed
            let word = if full && matches!(word, None | Some("failed")) { Some("memory") } else { word };
            return Err(Fail::Msg(refusal(word, &file)));
        }
        if !cfg!(windows) && sha256_of(path, ctl)? != sha256 {
            return Err(Fail::msg(format!("{file} changed during the conversion")));
        }
        // the check first: the model is what says both are there
        for (from, to) in [(&check_tmp, check.as_path()), (&model_tmp, onnx)] {
            File::options().write(true).open(from).and_then(|f| f.sync_all()).map_err(failed)?;
            match move_noreplace(from, to) {
                Err(e) if e.kind() != std::io::ErrorKind::AlreadyExists => return Err(failed(e)),
                _ => {}
            }
        }
        Ok(())
    })();
    for left in [&model_tmp, &check_tmp, &answer] {
        let _ = std::fs::remove_file(left);
    }
    done
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_preview_during_a_pause_does_not_wait_for_the_model_folder() {
        let dir = make_tmp(&std::env::temp_dir()).unwrap();
        let held = folder_lock(&dir, &Control::new()).unwrap();
        let preview = Control::new();
        preview.set_aside();
        assert!(matches!(folder_lock(&dir, &preview), Err(Fail::Msg(m)) if m.ends_with("resume the run first")));
        drop(held);
        assert!(folder_lock(&dir, &preview).is_ok());
        remove_tmp(&dir);
    }

    #[test]
    fn the_extension_says_what_is_converted() {
        for yes in ["a.pth", "a.PT", "b\\c.SafeTensors"] {
            assert!(is_pytorch(Path::new(yes)), "{yes}");
        }
        for no in ["a.onnx", "pth", "a.pth.onnx", "a.ckpt"] {
            assert!(!is_pytorch(Path::new(no)), "{no}");
        }
    }

    #[test]
    fn the_converted_model_is_named_by_the_source_and_the_recipe() {
        let app = Path::new(if cfg!(windows) { "C:\\app\\runtime" } else { "/app/runtime" });
        let dir = models_dir(&Tools::at(&app.join("tools")));
        assert_eq!(dir, app.join("models"));
        let onnx = kept_at(&dir, "ab");
        assert_eq!(onnx, dir.join(format!("ab-{}-{CONVERTER_REV}.onnx", pytorch::VERSION)));
        assert_eq!(onnx.with_extension("check"), dir.join(format!("ab-{}-{CONVERTER_REV}.check", pytorch::VERSION)));
    }

    #[test]
    fn the_memory_limit_is_half_within_bounds() {
        for (physical, limit) in [(0, 4), (6, 4), (8, 4), (12, 6), (16, 8), (64, 8)] {
            assert_eq!(memory_limit(physical << 30), limit << 30, "{physical} GB");
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_child_ended_by_a_signal_of_memory_says_full() {
        let dir = make_tmp(&std::env::temp_dir()).unwrap();
        let run = |script: &str, memory: usize, limit: u64, ctl: &Control| {
            let mut c = std::process::Command::new("sh");
            c.args(["-c", script]);
            run_task_limited(ctl, c, &dir.join("answer"), Duration::from_secs(limit), memory, &mut || {})
        };
        for (script, memory, full) in [
            ("kill -KILL $$", 1, true), ("kill -ABRT $$", 1, true), ("kill -SEGV $$", 1, true),
            ("kill -TERM $$", 1, false), ("exit 1", 1, false), ("kill -KILL $$", 0, false),
        ] {
            let done = run(script, memory, 60, &Control::new());
            assert!(matches!(done, Ok((.., f)) if f == full), "{script} {memory}");
        }
        assert!(matches!(run("sleep 30", 1, 0, &Control::new()), Err(Fail::Msg(m)) if m.contains("took longer than")));
        let ctl = Control::new();
        ctl.cancel();
        assert!(matches!(run("sleep 30", 1, 60, &ctl), Err(Fail::Cancelled)));
        remove_tmp(&dir);
    }

    #[test]
    fn each_code_word_has_its_message() {
        let of = |w| refusal(w, "x.pth");
        assert_eq!(of(Some("code")), "x.pth carries code or is damaged and was not opened");
        assert_eq!(of(Some("torchscript")), "x.pth is a TorchScript file, which is not supported");
        assert_eq!(of(Some("unknown")), "x.pth is not a model Synmux knows. If its author has an .onnx file of it, choose that one");
        assert_eq!(of(Some("sizes")), "x.pth needs picture sizes Synmux does not give");
        assert_eq!(of(Some("memory")), "x.pth needs too much memory to convert");
        assert_eq!(of(Some("large")), "x.pth is over 1 GB once converted");
        assert_eq!(of(Some("failed")), "x.pth could not be converted");
        assert_eq!(of(None), "x.pth could not be converted");
    }
}
