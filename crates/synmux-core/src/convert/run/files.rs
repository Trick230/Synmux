// Moving files without overwriting, the work folder and the filter script.
use super::*;
use crate::batch::scripts;
use crate::media::files;
use crate::media::model::Row;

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
        #[cfg(not(target_os = "macos"))]
        let rc = unsafe { libc::renameat2(libc::AT_FDCWD, f.as_ptr(), libc::AT_FDCWD, t.as_ptr(), libc::RENAME_NOREPLACE) };
        // SAFETY: the same.
        #[cfg(target_os = "macos")]
        let rc = unsafe { libc::renamex_np(f.as_ptr(), t.as_ptr(), libc::RENAME_EXCL) };
        if rc == 0 {
            return Ok(());
        }
        let e = std::io::Error::last_os_error();
        // only an unsupported flag or filesystem falls back; a hard link fails when the target exists
        #[cfg(not(target_os = "macos"))]
        match e.raw_os_error() {
            Some(libc::EINVAL) | Some(libc::ENOSYS) | Some(libc::EXDEV) | Some(libc::ENOTSUP) => {
                std::fs::hard_link(from, to)?;
                std::fs::remove_file(from)
            }
            _ => Err(e),
        }
        // not EXDEV: between two volumes every way fails
        #[cfg(target_os = "macos")]
        match e.raw_os_error() {
            Some(libc::ENOTSUP | libc::EOPNOTSUPP | libc::EINVAL | libc::ENOSYS) => match std::fs::hard_link(from, to) {
                Ok(()) => std::fs::remove_file(from),
                // exFAT and SMB have no hard links
                Err(e) if matches!(e.raw_os_error(), Some(libc::ENOTSUP | libc::EOPNOTSUPP | libc::EINVAL | libc::ENOSYS | libc::EPERM)) => move_over_own(from, to),
                Err(e) => Err(e),
            },
            _ => Err(e),
        }
    }
}

/// Takes `to` with an empty file of our own, which alone the rename then replaces. A crash right between the two
/// leaves that empty file.
#[cfg(any(target_os = "macos", all(test, unix)))]
fn move_over_own(from: &Path, to: &Path) -> std::io::Result<()> {
    // nothing to move: nothing is made
    std::fs::symlink_metadata(from)?;
    drop(std::fs::OpenOptions::new().write(true).create_new(true).open(to)?);
    std::fs::rename(from, to).inspect_err(|_| {
        // a network share may report an error after the move was made: then `to` is the file itself
        if from.exists() && std::fs::metadata(to).is_ok_and(|m| m.len() == 0) {
            let _ = std::fs::remove_file(to);
        }
    })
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

/// Whether filter.py guards the PC's memory: a model takes one try, and one that does not fit stops the job.
pub(super) const LINUX: bool = cfg!(target_os = "linux");

/// What filter.py says when a model does not fit the PC's memory.
pub(super) const NO_ROOM: &str = "Filters: AI model: Not enough free memory for this model";

/// Linux: what is said when a signal not sent from here ended a process with a model. SIGKILL (9) is the kernel's,
/// for want of memory.
pub(super) fn signalled(signal: i32) -> String {
    if signal == 9 {
        NO_ROOM.into()
    } else {
        format!("Filters: AI model: The model's engine crashed (signal {signal})")
    }
}

/// How source.py's line about its AI model starts.
pub(super) const SOURCE_AI: &str = "Script: AI model: ";

/// Linux: why the reader of a script source stopped, when its own AI model is why: the script names a plugin (`ai`),
/// and a signal ended the reader, or it ended with 4 and its last line says so.
pub(super) fn source_short(code: Option<i32>, signal: Option<i32>, ai: bool, last: impl FnOnce() -> String) -> Option<String> {
    match signal {
        _ if !ai => None,
        Some(s) => Some(signalled(s).replacen("Filters: ", "Script: ", 1)),
        None => (code == Some(4)).then(last).filter(|l| l.starts_with(SOURCE_AI)),
    }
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
    let file = scripts::script_file(path);
    let bytes = std::fs::read(&file).map_err(|_| script_gone(path))?;
    // a copy's last line is for the app, not for the script
    let keep = std::str::from_utf8(&bytes).map_or(bytes.len(), |t| scripts::split(&file, t).0.len());
    Ok(Arc::from(&bytes[..keep]))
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

/// The file in a job's temporary folder that says whose it is.
pub const MARKER: &str = "synmux-owner";

/// Puts the marker in `tmp`: the open file, locked while it lives, and the token written in it.
pub(super) fn mark_tmp(tmp: &Path) -> std::io::Result<(std::fs::File, String)> {
    use std::hash::{BuildHasher, Hasher};
    let random = || std::collections::hash_map::RandomState::new().build_hasher().finish();
    let token = format!("{:016x}{:016x}", random(), random());
    let mut f = std::fs::File::create_new(tmp.join(MARKER))?;
    std::io::Write::write_all(&mut f, token.as_bytes())?;
    f.try_lock()?;
    Ok((f, token))
}

pub(super) fn remove_tmp(p: &Path) {
    for _ in 0..15 {
        if std::fs::remove_dir_all(p).is_ok() || !p.exists() {
            return;
        }
        std::thread::sleep(Duration::from_millis(200)); // antivirus may hold a file for a moment
    }
}

/// The last model checks, and the file and engine each was for.
static CHECKED: Mutex<Vec<((PathBuf, PathBuf), filter::Model)>> = Mutex::new(Vec::new());

/// A model file, its stamp, the engine and the size of the picture it is given; with a model held while it is tried,
/// that one's file, stamp, size and tile; for each whether it runs on the card, and whether with OpenVINO.
type FitFor = (PathBuf, String, PathBuf, (u32, u32), filter::Place, Option<(PathBuf, String, (u32, u32), u32, filter::Place)>);
/// The tiles the last fits chose, and what each was for.
static FITTED: Mutex<Vec<(FitFor, (u32, bool))>> = Mutex::new(Vec::new());

/// Keeps the last 4 answers: two models, over two kinds of picture.
fn remember<K: PartialEq, V>(kept: &mut Vec<(K, V)>, key: K, value: V) {
    kept.retain(|k| k.0 != key);
    if kept.len() == 4 {
        kept.remove(0);
    }
    kept.push((key, value));
}

/// What tells a model file from another one under the same name: its length and time. An error when it is not there.
pub fn model_stamp(path: &Path) -> Result<String, String> {
    let gone = || format!("The model is gone: {}", path.file_name().unwrap_or_default().to_string_lossy());
    let file = std::fs::metadata(path).ok().filter(|m| m.is_file()).ok_or_else(gone)?;
    let time = file.modified().ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).ok_or_else(gone)?;
    Ok(format!("{}:{}", file.len(), time.as_nanos()))
}

/// Why a Start cannot run.
#[derive(Debug, PartialEq)]
pub enum NotReady {
    Engine,
    Model(String),
    Script(String),
}

impl NotReady {
    pub fn message(self) -> String {
        match self {
            NotReady::Engine => NO_ENGINE.into(),
            NotReady::Model(m) | NotReady::Script(m) => m,
        }
    }
}

/// The checks before a Start; the user's script is read once, into `o`, for the whole batch.
/// `engine`: None when it is not installed, else whether it runs AI models.
pub fn make_ready(tools: &Tools, o: &mut Options, engine: Option<bool>) -> Result<(), NotReady> {
    if o.mode != Mode::Convert || o.video == VideoCodec::Copy {
        return Ok(());
    }
    if o.filters.needs_engine() && engine.is_none() {
        return Err(NotReady::Engine);
    }
    for (_, path) in o.filters.models() {
        let ort = engine == Some(true);
        let usable = model_stamp(path).and_then(|_| ort.then_some(()).ok_or_else(|| NO_ORT.into()));
        usable.and_then(|()| pytorch_ready(tools, path)).map_err(NotReady::Model)?;
    }
    if let Some(path) = &o.filters.script {
        o.filters.script_text = Some(read_script(path).map_err(NotReady::Script)?);
    }
    Ok(())
}

/// Tries the model in filter.py, which must be in `tmp`; the answer is kept until the file or the engine changes.
/// `converted`: the folder of the converted PyTorch models, whose picture the card must draw as PyTorch did.
pub(super) fn check_model(e: &Engine, tmp: &Path, ctl: &Control, path: &Path, converted: &Path) -> R<filter::Model> {
    if !e.ort {
        return Err(Fail::msg(NO_ORT));
    }
    let stamp = model_stamp(path)?;
    let key = (path.to_path_buf(), e.dir.clone());
    if let Some((_, m)) = lock(&CHECKED).iter().find(|c| c.0 == key && c.1.stamp == stamp) {
        return Ok(m.clone());
    }
    let want = path.with_extension("check");
    let card = LINUX && e.ncnn;
    let check = |on: Option<&str>| {
        let mut cmd = engine::engine_command(&e.dir, &e.python);
        cmd.arg(tmp.join(SCRIPT)).arg(format!("check={}", path.display()));
        if path.parent() == Some(converted) && want.is_file() {
            cmd.arg(format!("want={}", want.display()));
        }
        if let Some(on) = on {
            cmd.arg(format!("on={on}"));
        }
        let answer = tmp.join("check.txt");
        run_task(ctl, cmd, &answer, PROBE_LIMIT).map_err(|e| match e {
            // run_task speaks of a script
            Fail::Msg(m) if m.contains("took longer than") => too_slow(&std::fs::read_to_string(&answer).unwrap_or_default()),
            e => e,
        })
    };
    let mut done = None;
    if card {
        done = Some(check(Some("card"))?).filter(|d| !again_without_card(d.0, &d.1));
    }
    // Windows without a DirectX 12 card, which only the plain check says: the processor
    let mut without = false;
    if cfg!(windows) {
        let plain = check(None)?;
        without = no_card(plain.0, plain.2.as_deref());
        done = (!without).then_some(plain);
    }
    let mut passing = false;
    // OpenVINO when the model is not on the card; whatever stops its check, ONNX Runtime's answer is what counts
    let on_processor = |d: &(Option<i32>, String, Option<String>)| d.0 == Some(0) && filter::parse_model(&d.1, &stamp).is_some_and(|m| m.place != filter::Place::Card);
    if (LINUX || without) && e.ov && done.as_ref().is_none_or(on_processor) {
        let tried = check(Some("ov"));
        passing = matches!(tried, Ok((Some(4), ..)));
        match tried {
            Ok(d) if d.0 == Some(0) && filter::parse_model(&d.1, &stamp).is_some() => done = Some(d),
            Err(Fail::Cancelled) => return Err(Fail::Cancelled),
            _ => {}
        }
    }
    let (code, out, said) = match done {
        Some(d) => d,
        None => check(without.then_some("cpu"))?,
    };
    match (code, filter::parse_model(&out, &stamp), said) {
        (Some(0), Some(m), _) => {
            // OpenVINO may have the memory it lacked the next time
            if !passing {
                remember(&mut lock(&CHECKED), key, m.clone());
            }
            Ok(m)
        }
        (Some(2), _, Some(line)) => Err(Fail::Msg(line)),
        (Some(4), _, Some(line)) if LINUX || without => Err(Fail::Memory(line)),
        (Some(c @ ..0), ..) if LINUX => Err(Fail::Memory(signalled(-c))),
        _ => Err(Fail::msg(format!("Filters: crashed with exit code {}", code.unwrap_or(-1)))),
    }
}

/// Whether a check in Windows (exit `code`, its last line) found no DirectX 12 card for the model.
fn no_card(code: Option<i32>, said: Option<&str>) -> bool {
    code == Some(2) && said.is_some_and(|l| l.ends_with("No DirectX 12 graphics card"))
}

/// Whether the check with the card (exit `code`, what it wrote) is run again without it: the card could not load the
/// model (`card-refused`) or drew it wrong, or the process crashed after it began with the card (`to-card`) and before
/// its first picture there (`on-card`).
fn again_without_card(code: Option<i32>, out: &str) -> bool {
    let wrote = |mark: &str| out.lines().any(|l| l == mark);
    match code {
        Some(2) => wrote("on-card") || wrote("card-refused"),
        Some(-6 | -11) => wrote("to-card") && !wrote("on-card"),
        _ => false,
    }
}

/// Why a check that wrote `wrote` was stopped. On the card too little memory may only make it crawl.
fn too_slow(wrote: &str) -> Fail {
    let slow = format!("The model took longer than {} s to load", PROBE_LIMIT.as_secs());
    if wrote.lines().any(|l| l == "to-card") {
        Fail::Memory(format!("Filters: AI model: {slow}"))
    } else {
        Fail::msg(slow)
    }
}

/// Whether pieces of at most `tile` are no smaller than a `size` picture.
fn saves_nothing(tile: u32, size: (u32, u32)) -> bool {
    tile != 0 && tile >= size.0.div_ceil(64) * 64 && tile >= size.1.div_ceil(64) * 64
}

/// The tile for a model on a `size` picture and whether it fits: its `own` when it has one, else the first that fits of the
/// whole picture, pieces of at most 1024, 768, 512 and 256, else the last one tried. `held`: another model is loaded with it,
/// so its `own` is tried too. `run` tries one and gives the exit code (4: does not fit) and the last line.
/// `linux`: one try, of its `own` or of pieces of at most 256.
fn fitting_tile(own: u32, held: bool, size: (u32, u32), linux: bool, mut run: impl FnMut(u32) -> R<(Option<i32>, Option<String>)>) -> R<(u32, bool)> {
    if own != 0 && !held && !linux {
        return Ok((own, true));
    }
    let tiles = if own != 0 {
        vec![own]
    } else if linux {
        vec![if saves_nothing(256, size) { 0 } else { 256 }]
    } else {
        vec![0, 1024, 768, 512, 256]
    };
    let mut last = 0;
    for tile in tiles {
        // pieces that are no smaller than the picture save nothing
        if own == 0 && saves_nothing(tile, size) {
            continue;
        }
        last = tile;
        match run(tile)? {
            (Some(0), _) => return Ok((tile, true)),
            (Some(4), _) => {}
            (Some(2), Some(line)) => return Err(Fail::Msg(line)),
            (Some(c @ ..0), _) if linux => return Err(Fail::Memory(signalled(-c))),
            (code, _) => return Err(Fail::msg(format!("Filters: crashed with exit code {}", code.unwrap_or(-1)))),
        }
    }
    // a real lack of memory is for the encode to say
    Ok((last, false))
}

/// The tiles for two models, the first's and the second's, and whether they fit together. `own`: the first's own tile; `alone`:
/// the one it got by itself, on its `size` picture. `run` gives the second's tile with the first cut at the given one.
fn fitting_pair(own: u32, alone: u32, size: (u32, u32), mut run: impl FnMut(u32) -> R<(u32, bool)>) -> R<((u32, u32), bool)> {
    let mut first = alone;
    let (mut second, mut fits) = run(first)?;
    for tile in [512, 256] {
        if fits || own != 0 {
            break;
        }
        if (first != 0 && tile >= first) || saves_nothing(tile, size) {
            continue;
        }
        first = tile;
        (second, fits) = run(first)?;
    }
    Ok(((first, second), fits))
}

/// Whether a model's picture would be over 16384 pixels on a side. `sizes`: what each is given.
fn too_big(sizes: &[(u32, u32)], models: &[filter::Model]) -> bool {
    sizes.iter().zip(models).any(|(s, m)| s.0.max(s.1).saturating_mul(m.factor) > 16384)
}

/// filter.py calls either model "AI model".
fn named<T>(row: Row, done: R<T>) -> R<T> {
    let second = |m: String| match m.strip_prefix("Filters: AI model: ") {
        Some(said) => format!("Filters: AI model 2: {said}"),
        None => m,
    };
    done.map_err(|e| match e {
        Fail::Msg(m) if row == Row::Model2 => Fail::Msg(second(m)),
        Fail::Memory(m) if row == Row::Model2 => Fail::Memory(second(m)),
        e => e,
    })
}

/// Every model is tried again the next time: there was too little memory for one, or it crashed. With ONNX Runtime where
/// OpenVINO was chosen: it takes less memory, and which model failed is not known here.
pub(super) fn forget_fitted() {
    lock(&FITTED).clear();
    lock(&CHECKED).iter_mut().for_each(|c| c.1.place = c.1.place.without_openvino());
}

/// The tile `find` chooses, kept for the same model, engine and size when `keep`.
fn fitted(key: FitFor, keep: bool, find: impl FnOnce() -> R<(u32, bool)>) -> R<(u32, bool)> {
    if let Some((_, tile)) = lock(&FITTED).iter().find(|f| f.0 == key) {
        return Ok(*tile);
    }
    let tile = find()?;
    // on Linux, and on the processor, it is the free memory that did not do, which changes
    if keep && (tile.1 || !LINUX && !key.4.on_processor()) {
        remember(&mut lock(&FITTED), key, tile);
    }
    Ok(tile)
}

/// The size of the picture each model is given.
fn fit_sizes(v: &VideoInfo, fps: (u32, u32), f: &Filters, crop: Option<[u32; 4]>, gpu: bool, models: &[filter::Model]) -> Result<Vec<(u32, u32)>, String> {
    Ok(filter::plan(v, fps, f, crop, gpu, models, None, &mut Vec::new())?.model_inputs)
}

/// Tries the checked model in filter.py, which must be in `tmp`, on a picture of `size`: the tile to run it with.
/// `held`: the model that runs before it (file, model, size), loaded while this one is tried.
/// `kept`: the preview's process, ended before a try: the model it holds takes from the card's memory.
#[allow(clippy::too_many_arguments)]
fn fit_model(e: &Engine, tmp: &Path, ctl: &Control, path: &Path, m: &filter::Model, size: (u32, u32), held: Option<(&Path, &filter::Model, (u32, u32))>, kept: Option<&Kept>) -> R<(u32, bool)> {
    let with = held.map(|(p, h, s)| (p.to_path_buf(), h.stamp.clone(), s, h.tile, h.place));
    let shared = LINUX || m.place.on_processor();
    fitted((path.to_path_buf(), m.stamp.clone(), e.dir.clone(), size, m.place, with), !ctl.is_aside(), || {
        if let Some(k) = kept.filter(|_| m.tile == 0 || held.is_some() || cfg!(windows) && m.place.on_processor()) {
            k.end();
        }
        fitting_tile(m.tile, held.is_some(), size, shared, |tile| {
            if ctl.cancelled() {
                return Err(Fail::Cancelled);
            }
            let mut cmd = engine::engine_command(&e.dir, &e.python);
            cmd.arg(tmp.join(SCRIPT)).arg(format!("check={}", path.display()));
            cmd.arg(format!("fit={}x{}", size.0, size.1)).arg(format!("model_run={}", filter::run_text(m, tile)));
            if let Some((p, h, s)) = held {
                cmd.arg(format!("held={}", p.display())).arg(format!("held_fit={}x{}", s.0, s.1));
                cmd.arg(format!("held_run={}", filter::run_text(h, h.tile)));
            }
            match run_task(ctl, cmd, &tmp.join("fit.txt"), PROBE_LIMIT) {
                // slow is not an error, but on Linux it stops the job: a PC short of memory crawls
                Err(Fail::Msg(m)) if m.contains("took longer than") => match shared {
                    true => Err(Fail::Memory(format!("Filters: AI model: The model took longer than {} s for one piece", PROBE_LIMIT.as_secs()))),
                    false => Ok((Some(0), None)),
                },
                // not a lack of memory: its own line, not the one for a model that does not fit
                Ok((Some(4), _, Some(line))) if LINUX && line.ends_with("The graphics card cannot be used") => Err(Fail::Memory(line)),
                // Windows has no signals: an exit code under 0 is a crash's own
                Ok((Some(c @ ..0), ..)) if cfg!(windows) => Err(Fail::msg(format!("Filters: crashed with exit code {c}"))),
                done => done.map(|(code, _, said)| (code, said)),
            }
        })
    })
}

impl<'a> Runner<'a> {
    /// What the filters make of a track. With a script, filter.py is asked first, without any picture.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn plan(&mut self, e: &Engine, v: &VideoInfo, fps: (u32, u32), f: &Filters, crop: Option<[u32; 4]>, ten_bit: bool, kept: Option<&Kept>) -> R<filter::Plan> {
        // the rest sees the .onnx made of a PyTorch file
        let f = if f.script.is_none() {
            let (tools, ctl) = (self.tools.clone(), self.ctl);
            torch(&tools, e, ctl, f, &mut |stage| self.begin_hold(stage))?
        } else {
            std::borrow::Cow::Borrowed(f)
        };
        let Some(path) = &f.script else {
            let run = f.models();
            let kept_models = models_dir(&self.tools);
            let mut models = Vec::new();
            if !run.is_empty() {
                self.check()?;
                self.begin_hold("Analysing");
                for &(row, path) in &run {
                    models.push(named(row, check_model(e, &self.tmp, self.ctl, path, &kept_models))?);
                }
                for (m, (row, _)) in models.iter().zip(&run).filter(|(m, _)| m.pictures > 1) {
                    self.notes.push(format!("{}: reads {} pictures for each one", row.label(), m.pictures));
                }
                for (_, (row, _)) in models.iter().zip(&run).filter(|(m, _)| m.place.on_processor()) {
                    self.notes.push(format!("{}: runs on the processor, slowly", row.label()));
                }
                let sizes = fit_sizes(v, fps, &f, crop, e.gpu, &models)?;
                if too_big(&sizes, &models) {
                    return Err(Fail::msg("The picture after the AI model would be over 16384 pixels a side. Put Resize before the model or choose one that enlarges less."));
                }
                let shared = LINUX || models.iter().any(|m| m.place.on_processor());
                // whether the last try had a model on OpenVINO
                let with_ov = std::cell::Cell::new(false);
                let fit = |models: &[filter::Model]| -> R<(Vec<u32>, bool)> {
                    let (row, path) = run[0];
                    with_ov.set(models[0].place == filter::Place::OpenVino);
                    let (alone, alone_fits) = named(row, fit_model(e, &self.tmp, self.ctl, path, &models[0], sizes[0], None, kept))?;
                    let no_room = || Err(Fail::Memory(NO_ROOM.into()));
                    if shared && !alone_fits {
                        return named(row, no_room());
                    }
                    let (mut tiles, mut fits) = (vec![alone], true);
                    if let Some(&(row, second)) = run.get(1) {
                        with_ov.set(models.iter().any(|m| m.place == filter::Place::OpenVino));
                        let pair = fitting_pair(models[0].tile, alone, sizes[0], |tile| {
                            let held = filter::Model { tile, ..models[0].clone() };
                            named(row, fit_model(e, &self.tmp, self.ctl, second, &models[1], sizes[1], Some((path, &held, sizes[0])), kept))
                        })?;
                        (tiles, fits) = (vec![pair.0 .0, pair.0 .1], pair.1);
                    }
                    if shared && !fits {
                        return named(Row::Model2, no_room());
                    }
                    Ok((tiles, fits))
                };
                let done = match fit(&models) {
                    // OpenVINO takes more memory: what ONNX Runtime can still do is not stopped by it
                    Err(e) if !matches!(e, Fail::Cancelled) && with_ov.get() => {
                        models.iter_mut().for_each(|m| m.place = m.place.without_openvino());
                        fit(&models)
                    }
                    done => done,
                };
                let (tiles, fits) = done?;
                for (i, tile) in tiles.into_iter().enumerate() {
                    if fits && tile != models[i].tile {
                        let why = if shared { "to limit the memory used" } else { "to fit the graphics card's memory" };
                        self.notes.push(format!("{}: cut into pieces of at most {tile} pixels a side {why}", run[i].0.label()));
                    }
                    models[i].tile = tile;
                }
                if !fits {
                    self.notes.push("The two AI models do not fit in the graphics card's memory together: the conversion may be very slow or fail".into());
                }
            }
            if !models.is_empty() && matches!(v.color.transfer, Some(16) | Some(18)) {
                self.notes.push("HDR source: most AI models are made for SDR video".into());
            }
            return Ok(filter::plan(v, fps, &f, crop, e.gpu, &models, None, &mut self.notes)?);
        };
        let mut args = filter::plan(v, fps, &f, crop, e.gpu, &[], None, &mut Vec::new())?.args;
        args.push(format!("probe={}x{}@{}:{}:{}", v.width & !1, v.height & !1, fps.0, fps.1, if ten_bit { 10 } else { 8 }));
        let name = scripts::script_name(path);
        let answer = self.probe(e, f.script_text.clone().unwrap_or_default(), &name, args)?;
        let mut plan = filter::plan(v, fps, &f, crop, e.gpu, &[], Some(&answer), &mut self.notes)?;
        plan.args.push(format!("script={}", self.tmp.join(OWN_SCRIPT).display()));
        plan.args.push(format!("script_name={}", name.display()));
        Ok(plan)
    }

    fn probe(&mut self, e: &Engine, text: Arc<[u8]>, path: &Path, args: Vec<String>) -> R<filter::Answer> {
        loop {
            let key = (text.clone(), path.to_path_buf(), e.dir.clone(), final_args(e, &args, self.processor));
            if let Some(a) = lock(&PROBED).as_ref().filter(|p| p.0 == key).and_then(|p| filter::parse_answer(&p.1)) {
                self.note_processor();
                return Ok(a);
            }
            self.check()?;
            self.begin_hold("Analysing");
            let mut cmd = engine::engine_command(&e.dir, &e.python);
            cmd.arg(self.tmp.join(SCRIPT)).args(&key.3);
            cmd.arg(format!("script={}", self.tmp.join(OWN_SCRIPT).display())).arg(format!("script_name={}", path.display()));
            let (code, out, said) = run_task(self.ctl, cmd, &self.tmp.join("probe.txt"), PROBE_LIMIT)?;
            // too little memory for a model the script loads, or a crash with one: not run again on the processor
            let died = code.filter(|c| LINUX && *c < 0 && has_model(&key.3, Some(&text)));
            if !cfg!(target_os = "macos") && code == Some(4) || died.is_some() {
                return Err(Fail::Memory(died.map_or_else(|| said.unwrap_or_else(|| NO_ROOM.into()), |c| signalled(-c))));
            }
            if prepared::own_failure(code) && !self.processor && on_card(&key.3, Some(&text)) {
                self.check()?;
                // an error in the script's card branch is not lost with the card's
                if let Some(line) = said.filter(|l| code == Some(2) && !self.notes.contains(l)) {
                    self.notes.push(line);
                }
                self.processor = true;
                continue;
            }
            return match (code, filter::parse_answer(&out), said) {
                (Some(0), Some(a), _) => {
                    *lock(&PROBED) = Some((key, out));
                    self.note_processor();
                    Ok(a)
                }
                (Some(0), None, _) => Err(Fail::msg("Filters: script: it ended without an answer")),
                (Some(2), _, Some(line)) => Err(Fail::Msg(line)),
                _ => Err(Fail::msg(format!("Filters: crashed with exit code {}", code.unwrap_or(-1)))),
            };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_script_readers_exit_says_when_its_model_is_why() {
        let short = |code, signal, ai| source_short(code, signal, ai, || "Script: AI model: last".into());
        assert_eq!(short(Some(4), None, true).as_deref(), Some("Script: AI model: last"));
        assert_eq!(short(Some(4), None, false), None);
        assert_eq!(source_short(Some(4), None, true, || "Script: sent".into()), None);
        for code in [0, 1, 2, 3] {
            assert_eq!(short(Some(code), None, true), None);
        }
        assert_eq!(short(None, Some(9), true).as_deref(), Some("Script: AI model: Not enough free memory for this model"));
        assert_eq!(short(None, Some(6), true).as_deref(), Some("Script: AI model: The model's engine crashed (signal 6)"));
        assert_eq!(short(None, Some(9), false), None);
    }

    #[cfg(unix)]
    #[test]
    fn a_move_over_an_own_empty_file_never_takes_another() {
        let dir = make_tmp(&std::env::temp_dir()).unwrap();
        let (a, b, c) = (dir.join("a"), dir.join("b"), dir.join("c"));
        std::fs::write(&a, "old").unwrap();
        move_over_own(&a, &b).unwrap();
        assert!(!a.exists());
        assert_eq!(std::fs::read(&b).unwrap(), b"old");
        std::fs::write(&a, "new").unwrap();
        assert_eq!(move_over_own(&a, &b).unwrap_err().kind(), std::io::ErrorKind::AlreadyExists);
        assert_eq!((std::fs::read(&a).unwrap(), std::fs::read(&b).unwrap()), (b"new".to_vec(), b"old".to_vec()));
        assert!(move_over_own(&dir.join("missing"), &c).is_err());
        assert!(!c.exists());
        remove_tmp(&dir);
    }

    #[test]
    fn a_lack_of_memory_stays_one() {
        // the kernel ended the try
        let killed = fitting_tile(0, false, (1920, 1080), true, |_| Ok((Some(-9), None)));
        assert!(matches!(killed, Err(Fail::Memory(m)) if m == NO_ROOM));
        let crashed = fitting_tile(0, false, (1920, 1080), true, |_| Ok((Some(-6), None)));
        assert!(matches!(crashed, Err(Fail::Memory(m)) if m == "Filters: AI model: The model's engine crashed (signal 6)"));
        let second = named::<()>(Row::Model2, Err(Fail::Memory(NO_ROOM.into())));
        assert!(matches!(second, Err(Fail::Memory(m)) if m.starts_with("Filters: AI model 2: ")));
    }

    #[test]
    fn the_check_leaves_the_card_only_for_a_wrong_picture_or_a_crash_before_it() {
        let (none, before, after) = ("", "to-card\n", "to-card\non-card\n");
        for (code, wrote, again) in [
            (Some(0), after, false), (Some(1), after, false), (Some(2), after, true), (Some(2), before, false),
            (Some(2), none, false), (Some(2), "to-card\ncard-refused\n", true), (Some(3), after, false),
            (Some(4), before, false), (Some(4), after, false), (Some(-6), before, true), (Some(-11), before, true),
            (Some(-6), none, false), (Some(-11), none, false), (Some(-6), after, false), (Some(-11), after, false),
            (Some(-9), before, false), (Some(-7), before, false), (None, before, false),
        ] {
            assert_eq!(again_without_card(code, wrote), again, "{code:?} {wrote:?}");
        }
        assert!(matches!(too_slow(none), Fail::Msg(m) if m == "The model took longer than 120 s to load"));
        assert!(matches!(too_slow(before), Fail::Memory(m) if m.starts_with("Filters: AI model: The model took longer")));
    }

    #[test]
    fn a_script_that_loads_a_model_has_one() {
        let args = |a: &str| [a.to_string()];
        assert!(has_model(&args("model=m.onnx"), None));
        assert!(has_model(&args("model2=m.onnx"), None));
        assert!(has_model(&args("script=a.vpy"), Some(b"clip = core.ort.Model([clip], 'm')")));
        assert!(has_model(&args("script=a.vpy"), Some(b"core.ncnn.Model([clip], 'm')")));
        assert!(!has_model(&args("model_stamp=1:1"), Some(b"import sort_of")));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_task_the_kernel_killed_says_so() {
        let dir = make_tmp(&std::env::temp_dir()).unwrap();
        let mut cmd = Command::new("sh");
        cmd.args(["-c", "kill -9 $$"]);
        let (code, ..) = run_task(&Control::new(), cmd, &dir.join("answer.txt"), Duration::from_secs(10)).unwrap();
        assert_eq!(code, Some(-9));
        remove_tmp(&dir);
    }

    #[test]
    fn the_model_is_tried_on_what_an_early_resize_gives_it() {
        let v = VideoInfo { width: 1920, height: 1080, ..Default::default() };
        let m = filter::parse_model("2 1 0", "1:1").unwrap();
        let mut f = Filters { model: Some("m.onnx".into()), height: 540, ..Default::default() };
        let m = std::slice::from_ref(&m);
        assert_eq!(fit_sizes(&v, (24, 1), &f, None, false, m), Ok(vec![(1920, 1080)]));
        f.move_row(Row::Resize, Row::Model);
        assert_eq!(fit_sizes(&v, (24, 1), &f, None, false, m), Ok(vec![(960, 540)]));
    }

    /// The tiles tried and what came of them, when each try ends with the next of `codes`.
    fn tried(own: u32, size: (u32, u32), codes: &[i32]) -> (Vec<u32>, Result<u32, String>) {
        let mut tiles = Vec::new();
        let chosen = fitting_tile(own, false, size, false, |tile| {
            let code = codes[tiles.len()];
            tiles.push(tile);
            Ok((Some(code), Some("why".into())))
        });
        let chosen = chosen.map(|c| c.0).map_err(|e| match e {
            Fail::Msg(m) | Fail::Memory(m) => m,
            Fail::Cancelled => "cancelled".into(),
        });
        (tiles, chosen)
    }

    #[test]
    fn smaller_tiles_are_tried_only_while_the_picture_does_not_fit() {
        let hd = (1920, 1080);
        assert_eq!(tried(0, hd, &[0]), (vec![0], Ok(0)));
        assert_eq!(tried(0, hd, &[4, 0]), (vec![0, 1024], Ok(1024)));
        assert_eq!(tried(0, hd, &[4, 4, 4, 0]), (vec![0, 1024, 768, 512], Ok(512)));
        // nothing fits: the smallest, and the encode says what is wrong
        assert_eq!(tried(0, hd, &[4; 5]), (vec![0, 1024, 768, 512, 256], Ok(256)));
        assert_eq!(tried(0, hd, &[4, 2]), (vec![0, 1024], Err("why".into())));
        assert_eq!(tried(0, hd, &[1]), (vec![0], Err("Filters: crashed with exit code 1".into())));
        // one side over the tile is enough; neither: skipped
        assert_eq!(tried(0, (1920, 320), &[4, 0]), (vec![0, 1024], Ok(1024)));
        assert_eq!(tried(0, (500, 480), &[4, 0]), (vec![0, 256], Ok(256)));
        assert_eq!(tried(0, (256, 200), &[4]), (vec![0], Ok(0)));
        // a model with its own tile
        assert_eq!(tried(64, hd, &[]), (vec![], Ok(64)));
    }

    #[test]
    fn on_linux_one_tile_is_tried() {
        let tried = |own, held, size, code| {
            let mut tiles = Vec::new();
            let chosen = fitting_tile(own, held, size, true, |tile| {
                tiles.push(tile);
                Ok((Some(code), Some("why".into())))
            });
            (tiles, chosen.ok())
        };
        let hd = (1920, 1080);
        assert_eq!(tried(0, false, hd, 0), (vec![256], Some((256, true))));
        assert_eq!(tried(0, false, (256, 200), 0), (vec![0], Some((0, true))));
        // a model's own tile is tried, held or not
        assert_eq!(tried(512, false, hd, 0), (vec![512], Some((512, true))));
        assert_eq!(tried(64, true, hd, 0), (vec![64], Some((64, true))));
        // a refusal
        assert_eq!(tried(0, false, hd, 4), (vec![256], Some((256, false))));
        assert_eq!(tried(512, false, hd, 4), (vec![512], Some((512, false))));
        assert_eq!(tried(0, false, hd, 2), (vec![256], None));
    }

    /// The first's tiles the second was tried with, and the pair chosen, when the first fits it at `room` or less.
    fn paired(own: u32, alone: u32, room: Option<u32>) -> (Vec<u32>, Option<((u32, u32), bool)>) {
        let mut tiles = Vec::new();
        let chosen = fitting_pair(own, alone, (1920, 1080), |tile| {
            tiles.push(tile);
            let fits = room.is_some_and(|r| r == 0 || (tile != 0 && tile <= r));
            Ok((if fits { 0 } else { 256 }, fits))
        });
        (tiles, chosen.ok())
    }

    #[test]
    fn the_first_model_is_cut_smaller_until_both_fit() {
        assert_eq!(paired(0, 0, Some(0)), (vec![0], Some(((0, 0), true))));
        assert_eq!(paired(0, 0, Some(512)), (vec![0, 512], Some(((512, 0), true))));
        assert_eq!(paired(0, 1024, Some(256)), (vec![1024, 512, 256], Some(((256, 0), true))));
        assert_eq!(paired(0, 512, None), (vec![512, 256], Some(((256, 256), false))));
        // a first model with its own tile
        assert_eq!(paired(64, 64, None), (vec![64], Some(((64, 256), false))));
        // a second one with its own tile
        let chosen = fitting_pair(0, 0, (1920, 1080), |first| fitting_tile(128, true, (1920, 1080), false, |tile| {
            assert_eq!((tile, [0, 512, 256].contains(&first)), (128, true));
            Ok((Some(4), None))
        }));
        assert_eq!(chosen.ok(), Some(((256, 128), false)));
    }

    #[test]
    fn a_model_picture_over_16384_a_side_is_too_big() {
        let x4 = filter::parse_model("4 1 0", "1:1").unwrap();
        let two = [x4.clone(), x4];
        assert!(!too_big(&[(4096, 2160)], &two[..1]));
        assert!(too_big(&[(4098, 2160)], &two[..1]));
        assert!(too_big(&[(1920, 4098)], &two[..1]));
        assert!(too_big(&[(1920, 1080), (7680, 4320)], &two));
    }

    #[test]
    fn only_a_missing_card_sends_a_model_to_the_processor() {
        let said = Some("Filters: AI model: No DirectX 12 graphics card");
        assert!(no_card(Some(2), said));
        assert!(!no_card(Some(4), said) && !no_card(Some(2), None));
        assert!(!no_card(Some(2), Some("Filters: AI model: ONNX Runtime cannot run this model")));
    }

    #[test]
    fn a_cancel_stops_the_tries() {
        let mut runs = 0;
        let chosen = fitting_tile(0, false, (1920, 1080), false, |_| {
            runs += 1;
            Err(Fail::Cancelled)
        });
        assert!(matches!(chosen, Err(Fail::Cancelled)) && runs == 1);
    }

    #[test]
    fn a_fit_is_kept_for_its_size_only() {
        let key = |w| (PathBuf::from("m.onnx"), "1:1".to_string(), PathBuf::from("engine"), (w, 1080), filter::Place::Plain, None);
        let asked = |w, tile| fitted(key(w), true, || Ok((tile, true))).ok().map(|f| f.0);
        assert_eq!(asked(1920, 512), Some(512));
        assert_eq!(asked(1920, 0), Some(512));
        assert_eq!(asked(1280, 0), Some(0));
        // a failure is not kept
        assert!(fitted(key(640), true, || Err(Fail::Cancelled)).is_err());
        assert_eq!(asked(640, 256), Some(256));
        // the last four are kept, whichever is asked for in turn
        for w in [100, 200, 300, 400] {
            assert_eq!(asked(w, w / 100), Some(w / 100));
        }
        for w in [100, 300, 200, 400, 100] {
            assert_eq!(asked(w, 9), Some(w / 100));
        }
        assert_eq!(asked(500, 5), Some(5));
        assert_eq!(asked(100, 9), Some(9));
        // the same model on the card is fitted again
        let mut card = key(100);
        card.4 = filter::Place::Card;
        assert_eq!(fitted(card, true, || Ok((64, true))).ok().map(|f| f.0), Some(64));
        // and with OpenVINO
        let mut ov = key(100);
        ov.4 = filter::Place::OpenVino;
        assert_eq!(fitted(ov, true, || Ok((32, true))).ok().map(|f| f.0), Some(32));
    }
}

#[cfg(test)]
mod ready_tests {
    use super::*;

    #[test]
    fn make_ready_checks_what_a_start_needs() {
        let tools = Tools::at(Path::new("tools"));
        let script = std::env::temp_dir().join(format!("synmux-ready-{}.vpy", std::process::id()));
        let filters = Filters { script: Some(script.clone()), ..Filters::default() };
        let mut o = Options { video: VideoCodec::Copy, filters, ..Options::default() };
        assert_eq!(make_ready(&tools, &mut o, None), Ok(()));
        assert_eq!(o.filters.script_text, None);
        o.video = VideoCodec::X264;
        assert_eq!(make_ready(&tools, &mut o, None), Err(NotReady::Engine));
        assert_eq!(make_ready(&tools, &mut o, Some(true)), Err(NotReady::Script(script_gone(&script))));
        std::fs::write(&script, b"clip").unwrap();
        let ready = make_ready(&tools, &mut o, Some(true));
        std::fs::remove_file(&script).unwrap();
        assert_eq!(ready, Ok(()));
        assert_eq!(o.filters.script_text.as_deref(), Some(&b"clip"[..]));
    }
}
