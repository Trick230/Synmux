// Running a job: the children (all in one Windows Job Object), the pipes between them, progress, the checks
// that a result is complete, and the final non-overwriting move. No GUI code in here.
use std::collections::VecDeque;
use std::ffi::OsString;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use crate::encode::{self, EncodedVideo, MuxInput, MuxTrack};
use crate::files;
use crate::model::{AudioCodec, Container, Job, Kind, Mode, Options, State, Track, VideoCodec};
use crate::probe::{self, MkAttachment};
use crate::tools::{self, Tools};

/// A Windows Job Object that kills what is in it when its handle is closed.
#[cfg(windows)]
mod winjob {
    use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
    use windows_sys::Win32::System::JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, JobObjectExtendedLimitInformation, SetInformationJobObject, TerminateJobObject,
        JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    };

    /// The handle is not inheritable (no security attributes): a child never holds the job open.
    pub struct Job(OwnedHandle);

    impl Job {
        pub fn new() -> Result<Job, std::io::Error> {
            // SAFETY: plain Win32 calls on a handle made here; the struct is zeroed, as the API wants.
            unsafe {
                let h = CreateJobObjectW(std::ptr::null(), std::ptr::null());
                if h.is_null() {
                    return Err(std::io::Error::last_os_error());
                }
                let job = Job(OwnedHandle::from_raw_handle(h as _));
                let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = std::mem::zeroed();
                info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
                let ok = SetInformationJobObject(
                    h,
                    JobObjectExtendedLimitInformation,
                    &info as *const _ as *const _,
                    std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
                );
                if ok == 0 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(job)
            }
        }

        pub fn assign(&self, child: &std::process::Child) -> Result<(), std::io::Error> {
            // SAFETY: both handles are live: the job is ours, the child is not yet waited for.
            let ok = unsafe { AssignProcessToJobObject(self.0.as_raw_handle() as _, child.as_raw_handle() as _) };
            if ok == 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        }

        pub fn terminate(&self) {
            // SAFETY: the job's own handle.
            unsafe {
                TerminateJobObject(self.0.as_raw_handle() as _, 1);
            }
        }
    }
}

struct Guard {
    cancelled: bool,
    #[cfg(windows)]
    job: Option<winjob::Job>,
    #[cfg(not(windows))]
    pids: Vec<u32>,
}

/// Cancels a running job from another thread. One per queue run; clones share it.
#[derive(Clone)]
pub struct Control(Arc<Mutex<Guard>>);

impl Default for Control {
    fn default() -> Self {
        Self::new()
    }
}

impl Control {
    pub fn new() -> Control {
        Control(Arc::new(Mutex::new(Guard {
            cancelled: false,
            #[cfg(windows)]
            job: winjob::Job::new().ok(),
            #[cfg(not(windows))]
            pids: Vec::new(),
        })))
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Guard> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Sets the flag and kills every child, under the lock that also guards spawning: a child cannot slip
    /// in between the two.
    pub fn cancel(&self) {
        let mut g = self.lock();
        g.cancelled = true;
        #[cfg(windows)]
        if let Some(j) = &g.job {
            j.terminate();
        }
        #[cfg(not(windows))]
        for p in g.pids.drain(..) {
            let _ = Command::new("kill").arg("-9").arg(p.to_string()).status();
        }
    }

    /// try_wait under the lock, so a pid leaves the list before cancel() could see it reused.
    fn try_wait(&self, child: &mut Child) -> std::io::Result<Option<ExitStatus>> {
        #[allow(unused_mut, unused_variables)]
        let mut g = self.lock();
        let r = child.try_wait();
        #[cfg(not(windows))]
        if let Ok(Some(_)) = r {
            g.pids.retain(|p| *p != child.id());
        }
        r
    }

    /// Kills and reaps a child under the lock, for the same reason.
    fn kill_wait(&self, child: &mut Child) {
        #[allow(unused_mut, unused_variables)]
        let mut g = self.lock();
        let _ = child.kill();
        let _ = child.wait();
        #[cfg(not(windows))]
        g.pids.retain(|p| *p != child.id());
    }

    pub fn cancelled(&self) -> bool {
        self.lock().cancelled
    }

    /// Checks the flag, starts the child and puts it in the job, all under the lock. `cmd` is dropped here, so
    /// the parent's copies of the pipe ends are closed and EOF can come.
    fn spawn(&self, mut cmd: Command, name: &str) -> Result<Child, Fail> {
        #[allow(unused_mut)]
        let mut g = self.lock();
        if g.cancelled {
            return Err(Fail::Cancelled);
        }
        let spawned = cmd.spawn();
        drop(cmd);
        #[allow(unused_mut)]
        let mut child = spawned.map_err(|e| Fail::msg(format!("Cannot start {name}: {e}")))?;
        #[cfg(windows)]
        {
            let ok = match &g.job {
                Some(j) => j.assign(&child).map_err(|e| e.to_string()),
                None => Err("no job object".to_string()),
            };
            if let Err(e) = ok {
                let _ = child.kill();
                let _ = child.wait();
                return Err(Fail::msg(format!("Cannot supervise {name}: {e}")));
            }
        }
        #[cfg(not(windows))]
        g.pids.push(child.id());
        Ok(child)
    }
}

#[derive(Debug)]
enum Fail {
    Cancelled,
    Msg(String),
}

impl Fail {
    fn msg(s: impl Into<String>) -> Fail {
        Fail::Msg(s.into())
    }
}

impl From<String> for Fail {
    fn from(s: String) -> Fail {
        Fail::Msg(s)
    }
}

type R<T> = Result<T, Fail>;

// ---------- moving files without overwriting ----------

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

// ---------- the pipe between decoder and encoder ----------

/// A pipe with a 4 MB buffer (std's own relay for ChildStdout is small on Windows). (read end, write end)
#[cfg(windows)]
fn make_pipe() -> std::io::Result<(Stdio, Stdio)> {
    use std::os::windows::io::{FromRawHandle, OwnedHandle};
    use windows_sys::Win32::System::Pipes::CreatePipe;
    let (mut r, mut w) = (std::ptr::null_mut(), std::ptr::null_mut());
    // SAFETY: both out pointers are valid; null security attributes: the handles are not inheritable and std
    // makes its own inheritable copies for the child.
    if unsafe { CreatePipe(&mut r, &mut w, std::ptr::null(), 4 << 20) } == 0 {
        return Err(std::io::Error::last_os_error());
    }
    // SAFETY: freshly created handles that nothing else owns.
    let (r, w) = unsafe { (OwnedHandle::from_raw_handle(r as _), OwnedHandle::from_raw_handle(w as _)) };
    Ok((Stdio::from(r), Stdio::from(w)))
}

#[cfg(not(windows))]
fn make_pipe() -> std::io::Result<(Stdio, Stdio)> {
    let (r, w) = std::io::pipe()?;
    Ok((Stdio::from(r), Stdio::from(w)))
}

// ---------- one child ----------

#[derive(Clone, Copy, PartialEq)]
enum Flavor {
    Ffmpeg,
    Mkv,
    Plain,
}

#[derive(Default)]
struct Prog {
    out_us: i64,
    fps: f32,
    frames: u64,
    dup: u64,
    drop: u64,
    pct: f32,
    warnings: Vec<String>,
}

const TAIL: usize = 40;

struct Proc {
    name: String,
    flavor: Flavor,
    child: Child,
    ctl: Control,
    tail: Arc<Mutex<VecDeque<String>>>,
    prog: Arc<Mutex<Prog>>,
    readers: Vec<JoinHandle<()>>,
    status: Option<ExitStatus>,
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

fn is_progress_key(k: &str) -> bool {
    matches!(
        k,
        "frame" | "fps" | "bitrate" | "total_size" | "out_time_us" | "out_time_ms" | "out_time" | "dup_frames" | "drop_frames" | "speed" | "progress"
    ) || k.starts_with("stream_")
}

fn handle_line(flavor: Flavor, line: &str, tail: &Mutex<VecDeque<String>>, prog: &Mutex<Prog>) {
    let line = line.trim();
    if line.is_empty() {
        return;
    }
    match flavor {
        Flavor::Ffmpeg => {
            if let Some((k, v)) = line.split_once('=') {
                if is_progress_key(k) {
                    let mut p = lock(prog);
                    match k {
                        "frame" => p.frames = v.trim().parse().unwrap_or(p.frames),
                        "fps" => p.fps = v.trim().parse().unwrap_or(p.fps),
                        "out_time_us" => {
                            if let Ok(n) = v.trim().parse::<i64>() {
                                p.out_us = p.out_us.max(n);
                            }
                        }
                        "dup_frames" => p.dup = v.trim().parse().unwrap_or(p.dup),
                        "drop_frames" => p.drop = v.trim().parse().unwrap_or(p.drop),
                        _ => {}
                    }
                    return;
                }
            }
        }
        Flavor::Mkv => {
            if let Some(r) = line.strip_prefix("#GUI#progress ") {
                if let Ok(n) = r.trim().trim_end_matches('%').parse::<f32>() {
                    lock(prog).pct = n;
                }
                return;
            }
            if let Some(r) = line.strip_prefix("#GUI#warning") {
                lock(prog).warnings.push(r.trim().to_string());
            }
            if line.starts_with("#GUI#begin_scanning") || line.starts_with("#GUI#end_scanning") {
                return;
            }
        }
        Flavor::Plain => {}
    }
    let mut t = lock(tail);
    if t.len() >= TAIL {
        t.pop_front();
    }
    t.push_back(line.to_string());
}

fn reader<S: Read + Send + 'static>(mut s: S, flavor: Flavor, tail: Arc<Mutex<VecDeque<String>>>, prog: Arc<Mutex<Prog>>) -> JoinHandle<()> {
    std::thread::spawn(move || {
        let (mut buf, mut cur) = ([0u8; 8192], Vec::<u8>::new());
        loop {
            let n = match s.read(&mut buf) {
                Ok(0) | Err(_) => break,
                Ok(n) => n,
            };
            for &b in &buf[..n] {
                if b == b'\r' || b == b'\n' {
                    if !cur.is_empty() {
                        handle_line(flavor, &String::from_utf8_lossy(&cur), &tail, &prog);
                        cur.clear();
                    }
                } else {
                    cur.push(b);
                }
            }
        }
        if !cur.is_empty() {
            handle_line(flavor, &String::from_utf8_lossy(&cur), &tail, &prog);
        }
    })
}

impl Proc {
    /// The one line worth showing when this child failed.
    fn error_line(&self) -> String {
        let t = lock(&self.tail);
        let key = ["error", "fail", "invalid", "cannot", "unable", "not found", "no such", "denied"];
        let pick = t.iter().rev().find(|l| {
            let s = l.to_lowercase();
            key.iter().any(|k| s.contains(k))
        });
        let line = pick.or_else(|| t.back()).cloned().unwrap_or_else(|| match self.status.and_then(|s| s.code()) {
            Some(c) => format!("exit code {c}"),
            None => "stopped".into(),
        });
        let line: String = line.chars().take(240).collect();
        format!("{}: {}", self.name, line)
    }

    fn ok(&self) -> bool {
        self.status.is_some_and(|s| s.success())
    }

    fn code(&self) -> Option<i32> {
        self.status.and_then(|s| s.code())
    }

    fn kill(&mut self) {
        self.ctl.kill_wait(&mut self.child);
        for h in self.readers.drain(..) {
            let _ = h.join();
        }
    }
}

// ---------- stages and progress ----------

struct Stages {
    weights: Vec<f32>,
    total: f32,
    idx: isize,
    name: String,
    last: f32,
    /// A side step (a remux): shown, but it moves no progress.
    hold: bool,
}

impl Stages {
    fn new(weights: Vec<f32>) -> Stages {
        let total = weights.iter().sum::<f32>().max(0.001);
        Stages { weights, total, idx: -1, name: String::new(), last: 0.0, hold: false }
    }

    fn overall(&mut self, frac: f32) -> f32 {
        let i = self.idx.max(0) as usize;
        let before: f32 = self.weights.iter().take(i).sum();
        let w = self.weights.get(i).copied().unwrap_or(0.0);
        let frac = if self.hold { 0.0 } else { frac };
        let v = ((before + w * frac.clamp(0.0, 1.0)) / self.total).clamp(0.0, 0.995);
        self.last = self.last.max(v);
        self.last
    }
}

pub struct Outcome {
    output: PathBuf,
    note: String,
}

struct Group {
    path: PathBuf,
    primary: bool,
    /// A Matroska file: its timestamps keep the container's start, which the encoded tracks do not have.
    matroska: bool,
    start: f64,
    chapters: bool,
    /// (index in media.tracks, mkvmerge track id)
    tids: Vec<(usize, u32)>,
    attachments: Vec<MkAttachment>,
}

struct Runner<'a> {
    tools: Tools,
    job: &'a Job,
    o: &'a Options,
    ctl: &'a Control,
    report: &'a mut dyn FnMut(String, f32, f32),
    tmp: PathBuf,
    notes: Vec<String>,
    stages: Stages,
}

static TMP_N: AtomicU32 = AtomicU32::new(0);

fn make_tmp(dir: &Path) -> std::io::Result<PathBuf> {
    loop {
        let p = dir.join(format!(".synmux-{}-{}", std::process::id(), TMP_N.fetch_add(1, Ordering::Relaxed)));
        match std::fs::create_dir(&p) {
            Ok(()) => return Ok(p),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        }
    }
}

fn remove_tmp(p: &Path) {
    for _ in 0..15 {
        if std::fs::remove_dir_all(p).is_ok() || !p.exists() {
            return;
        }
        std::thread::sleep(Duration::from_millis(200)); // antivirus may hold a file for a moment
    }
}

fn valid_langs(tools: &Tools) -> &'static Option<std::collections::HashSet<String>> {
    static L: OnceLock<Option<std::collections::HashSet<String>>> = OnceLock::new();
    L.get_or_init(|| load_langs(tools))
}

/// mkvmerge's own list of language codes (ISO 639-3, -2 and -1).
fn load_langs(tools: &Tools) -> Option<std::collections::HashSet<String>> {
    let c = probe::capture(&tools.mkvmerge, &["--list-languages".as_ref()]).ok()?;
    let mut set = std::collections::HashSet::new();
    for l in c.stdout.lines().skip(2) {
        for f in l.split('|').skip(1) {
            let f = f.trim();
            if !f.is_empty() {
                set.insert(f.to_string());
            }
        }
    }
    (set.len() > 100).then_some(set)
}

fn a(p: &Path) -> PathBuf {
    std::path::absolute(p).unwrap_or_else(|_| p.to_path_buf())
}

fn os(s: &str) -> OsString {
    OsString::from(s)
}

impl<'a> Runner<'a> {
    fn begin_hold(&mut self, name: &str) {
        self.stages.hold = true;
        self.stages.name = name.to_string();
        let v = self.stages.overall(0.0);
        (self.report)(name.to_string(), v, 0.0);
    }

    fn begin(&mut self, name: &str) {
        self.stages.hold = false;
        self.stages.idx += 1;
        self.stages.name = name.to_string();
        let v = self.stages.overall(0.0);
        (self.report)(name.to_string(), v, 0.0);
    }

    fn tick(&mut self, frac: f32, fps: f32) {
        let v = self.stages.overall(frac);
        (self.report)(self.stages.name.clone(), v, fps);
    }

    fn check(&self) -> R<()> {
        if self.ctl.cancelled() {
            Err(Fail::Cancelled)
        } else {
            Ok(())
        }
    }

    fn start(&self, name: &str, exe: &Path, args: &[OsString], flavor: Flavor, stdin: Stdio, stdout: Option<Stdio>) -> R<Proc> {
        self.check()?;
        let mut cmd = tools::command(exe);
        cmd.args(args).current_dir(&self.tmp).stdin(stdin).stderr(Stdio::piped());
        let piped = stdout.is_none();
        cmd.stdout(stdout.unwrap_or_else(Stdio::piped));
        let mut child = self.ctl.spawn(cmd, name)?;
        let tail = Arc::new(Mutex::new(VecDeque::new()));
        let prog = Arc::new(Mutex::new(Prog::default()));
        let mut readers = Vec::new();
        if let Some(e) = child.stderr.take() {
            readers.push(reader(e, flavor, tail.clone(), prog.clone()));
        }
        if piped {
            if let Some(o) = child.stdout.take() {
                readers.push(reader(o, flavor, tail.clone(), prog.clone()));
            }
        }
        Ok(Proc { name: name.to_string(), flavor, child, ctl: self.ctl.clone(), tail, prog, readers, status: None })
    }

    /// Waits for every process, reporting progress from `procs[main]`; `dur` is the length (s) the
    /// decoder's time is measured against.
    fn wait(&mut self, procs: &mut [&mut Proc], main: usize, dur: f64) -> R<()> {
        loop {
            let mut all = true;
            for p in procs.iter_mut() {
                if p.status.is_none() {
                    match p.ctl.try_wait(&mut p.child) {
                        Ok(Some(s)) => p.status = Some(s),
                        Ok(None) => all = false,
                        Err(e) => {
                            p.kill();
                            return Err(Fail::msg(format!("{}: {e}", p.name)));
                        }
                    }
                }
            }
            let (frac, fps) = {
                let p = &procs[main];
                let g = lock(&p.prog);
                let f = match p.flavor {
                    Flavor::Ffmpeg if dur > 0.0 => (g.out_us as f64 / 1e6 / dur) as f32,
                    Flavor::Mkv => g.pct / 100.0,
                    _ => 0.0,
                };
                (f, g.fps)
            };
            self.tick(frac, fps);
            if all {
                break;
            }
            std::thread::sleep(Duration::from_millis(60));
        }
        for p in procs.iter_mut() {
            for h in p.readers.drain(..) {
                let _ = h.join();
            }
        }
        self.check()
    }

    /// Decoder into encoder. Returns the decoder's final numbers.
    fn pipeline(&mut self, dec: (&Path, Vec<OsString>), enc: (&Path, Vec<OsString>), out: &str, dur: f64) -> R<Prog> {
        let (r, w) = make_pipe().map_err(|e| Fail::msg(format!("Cannot make a pipe: {e}")))?;
        let mut encp = self.start(&exe_name(enc.0), enc.0, &enc.1, Flavor::Plain, r, None)?;
        let mut decp = match self.start("ffmpeg", dec.0, &dec.1, Flavor::Ffmpeg, Stdio::null(), Some(w)) {
            Ok(p) => p,
            Err(e) => {
                encp.kill();
                return Err(e);
            }
        };
        let res = self.wait(&mut [&mut decp, &mut encp], 0, dur);
        if let Err(e) = res {
            decp.kill();
            encp.kill();
            return Err(e);
        }
        // a decoder that never produced a picture is the root cause; the encoder then only lacked input
        let produced = {
            let g = lock(&decp.prog);
            g.frames > 0 || g.out_us > 0
        };
        if !decp.ok() && !produced {
            return Err(Fail::msg(decp.error_line()));
        }
        if !encp.ok() {
            return Err(Fail::msg(encp.error_line()));
        }
        if !decp.ok() {
            return Err(Fail::msg(decp.error_line()));
        }
        let size = std::fs::metadata(self.tmp.join(out)).map(|m| m.len()).unwrap_or(0);
        if size == 0 {
            return Err(Fail::msg(format!("{} wrote nothing", encp.name)));
        }
        let g = lock(&decp.prog);
        let short = dur > 0.0 && (dur - g.out_us as f64 / 1e6) > 1.0;
        let n = "Source damaged or incomplete".to_string();
        if (short || !lock(&decp.tail).is_empty()) && !self.notes.contains(&n) {
            self.notes.push(n);
        }
        Ok(Prog { out_us: g.out_us, fps: g.fps, frames: g.frames, dup: g.dup, drop: g.drop, pct: g.pct, warnings: Vec::new() })
    }

    /// One tool to the end, e.g. mkvmerge. Returns it for its exit code and warnings.
    fn run_tool(&mut self, name: &str, exe: &Path, args: &[OsString], flavor: Flavor, dur: f64) -> R<Proc> {
        let mut p = self.start(name, exe, args, flavor, Stdio::null(), None)?;
        if let Err(e) = self.wait(&mut [&mut p], 0, dur) {
            p.kill();
            return Err(e);
        }
        Ok(p)
    }

    fn lang(&self, l: &str) -> String {
        if l == "und" {
            return l.to_string();
        }
        match valid_langs(&self.tools) {
            Some(set) => {
                let primary = l.split('-').next().unwrap_or(l);
                if set.contains(primary) {
                    l.to_string()
                } else {
                    "und".into()
                }
            }
            None => l.to_string(),
        }
    }

    // ----- sources -----

    fn track_src(&self, t: &Track) -> PathBuf {
        a(t.file.as_deref().unwrap_or(&self.job.media.path))
    }

    /// The mkvmerge inputs for the tracks that are copied (`copied`: indexes into media.tracks). A group whose
    /// tracks mkvmerge cannot read (or any group when `force_mkv`) goes through ffmpeg into a temporary MKV first.
    fn groups(&mut self, copied: &[usize], force_mkv: bool, want_chapters: bool, want_attach: bool) -> R<Vec<Group>> {
        let job = self.job;
        let media = &job.media;
        let mut order: Vec<Option<PathBuf>> = Vec::new();
        for &i in copied {
            let f = media.tracks[i].file.clone();
            if !order.contains(&f) {
                order.push(f);
            }
        }
        // chapters and attachments come with the source even when none of its tracks is copied
        let primary_readable = media.matroska || media.tracks.iter().any(|t| t.file.is_none() && t.mkv_id.is_some());
        if (want_chapters || want_attach) && !order.contains(&None) && primary_readable && !(force_mkv && !media.matroska) {
            order.insert(0, None);
        }
        let mut out = Vec::new();
        for (gi, f) in order.into_iter().enumerate() {
            let primary = f.is_none();
            let idxs: Vec<usize> = copied.iter().copied().filter(|&i| media.tracks[i].file == f).collect();
            let path = a(f.as_deref().unwrap_or(&media.path));
            let need_remux = idxs.iter().any(|&i| media.tracks[i].mkv_id.is_none()) || (force_mkv && !(primary && media.matroska));
            if !need_remux {
                let tids = idxs.iter().map(|&i| (i, media.tracks[i].mkv_id.unwrap_or(0))).collect();
                let attachments = if primary && want_attach {
                    probe::mkv_info(&self.tools, &path).map(|m| m.attachments).unwrap_or_default()
                } else {
                    Vec::new()
                };
                out.push(Group { path, primary, matroska: primary && media.matroska, start: if primary { media.start } else { 0.0 }, chapters: primary && want_chapters, tids, attachments });
                continue;
            }
            // remux through ffmpeg: the copied tracks (mov_text becomes srt), chapters and attachments of the source
            let name = format!("rm{gi}.mkv");
            let mut args: Vec<OsString> =
                ["-hide_banner", "-loglevel", "error", "-nostdin", "-progress", "pipe:2", "-nostats", "-i"].iter().map(|s| os(s)).collect();
            args.push(path.clone().into_os_string());
            for &i in &idxs {
                args.extend([os("-map"), os(&format!("0:{}", media.tracks[i].index))]);
            }
            if primary && want_attach {
                args.extend([os("-map"), os("0:t?")]);
            }
            if !(primary && want_chapters) {
                args.extend([os("-map_chapters"), os("-1")]);
            }
            args.extend([os("-c"), os("copy")]);
            for (k, &i) in idxs.iter().enumerate() {
                if media.tracks[i].codec == "mov_text" {
                    args.extend([os(&format!("-c:{k}")), os("srt")]);
                }
            }
            args.push(os(&name));
            self.begin_hold("Muxing");
            let ff = self.tools.ffmpeg.clone();
            let p = self.run_tool("ffmpeg", &ff, &args, Flavor::Ffmpeg, 0.0)?;
            if !p.ok() {
                return Err(Fail::msg(p.error_line()));
            }
            let rm = self.tmp.join(&name);
            let re = probe::probe_any(&self.tools, &a(&rm)).map_err(|e| Fail::msg(format!("Cannot read the remuxed tracks: {e}")))?;
            if re.tracks.len() != idxs.len() || re.tracks.iter().any(|t| t.mkv_id.is_none()) {
                return Err(Fail::msg("The remuxed tracks do not match"));
            }
            let tids = idxs.iter().zip(&re.tracks).map(|(&i, t)| (i, t.mkv_id.unwrap_or(0))).collect();
            let attachments = if primary && want_attach {
                probe::mkv_info(&self.tools, &a(&rm)).map(|m| m.attachments).unwrap_or_default()
            } else {
                Vec::new()
            };
            out.push(Group { path: a(&rm), primary, matroska: true, start: re.start, chapters: primary && want_chapters && re.chapters > 0, tids, attachments });
        }
        Ok(out)
    }

    // ----- convert -----

    fn convert(&mut self, taken: &[PathBuf]) -> R<Outcome> {
        let (job, o) = (self.job, self.o);
        let media = &job.media;
        let kept: Vec<usize> = (0..media.tracks.len()).filter(|&i| media.tracks[i].keep).collect();
        if kept.is_empty() {
            return Err(Fail::msg("No track selected"));
        }
        let mp4 = o.container == Container::Mp4;
        let vo = o.vo().clone();
        let enc_video = o.video != VideoCodec::Copy;

        // what each kept track becomes
        #[derive(Clone, Copy, PartialEq)]
        enum Act {
            Copy,
            Video,
            Audio,
            Skip,
        }
        let mut act = vec![Act::Skip; media.tracks.len()];
        let mut dropped_pics = 0;
        for &i in &kept {
            let t = &media.tracks[i];
            act[i] = match t.kind {
                Kind::Video if enc_video => Act::Video,
                Kind::Audio if !encode::audio_is_target(&t.codec, o.audio) => Act::Audio,
                _ => Act::Copy,
            };
            if mp4 && act[i] == Act::Copy {
                if t.kind == Kind::Subtitle && !encode::mp4_can_carry(Kind::Subtitle, &t.codec) {
                    act[i] = Act::Skip;
                    dropped_pics += 1;
                } else if !encode::mp4_can_carry(t.kind, &t.codec) {
                    return Err(Fail::msg(format!("MP4 cannot hold {} ({}); use MKV or convert it", t.codec, match t.kind { Kind::Video => "video", Kind::Audio => "audio", Kind::Subtitle => "subtitles" })));
                }
            }
        }
        if act.iter().all(|x| matches!(x, Act::Skip)) {
            return Err(Fail::msg("No track selected"));
        }
        if dropped_pics > 0 {
            self.notes.push(format!("{dropped_pics} subtitle track(s) left out (MP4 holds text subtitles only)"));
        }
        let mut want_attach = job.keep_attachments && media.attachments > 0;
        if mp4 && want_attach {
            self.notes.push("Attachments left out (MP4 cannot hold them)".into());
            want_attach = false;
        }
        let want_chapters = job.keep_chapters && media.chapters > 0;

        // checks before anything runs
        let tl = self.tools.clone();
        if enc_video {
            let exe = match o.video {
                VideoCodec::X264 => &tl.x264,
                VideoCodec::X265 => &tl.x265,
                VideoCodec::SvtAv1 => &tl.svtav1,
                _ => &tl.nvencc,
            };
            if !exe.exists() {
                return Err(Fail::msg(format!("{} not found", exe.file_name().unwrap_or_default().to_string_lossy())));
            }
            for &i in &kept {
                if act[i] == Act::Video {
                    match media.tracks[i].video.as_ref().and_then(|v| v.dovi_profile) {
                        Some(5) => return Err(Fail::msg("Dolby Vision profile 5 cannot be re-encoded without wrong colours")),
                        Some(_) => {
                            let n = "Dolby Vision layer dropped".to_string();
                            if !self.notes.contains(&n) {
                                self.notes.push(n);
                            }
                        }
                        None => {}
                    }
                }
            }
        }
        if kept.iter().any(|&i| act[i] == Act::Audio) {
            let exe = if o.audio == AudioCodec::Opus { &tl.opusenc } else { &tl.qaac };
            if !exe.exists() {
                return Err(Fail::msg(format!("{} not found", exe.file_name().unwrap_or_default().to_string_lossy())));
            }
            for &i in &kept {
                if act[i] == Act::Audio && encode::layout_for(media.tracks[i].channels).is_none() {
                    return Err(Fail::msg("Audio with more than 8 channels cannot be re-encoded"));
                }
            }
        }

        // stage weights: video 90, each audio 3, the remux steps 1, muxing 3, MP4 2
        let n_video = kept.iter().filter(|&&i| act[i] == Act::Video).count();
        let n_audio = kept.iter().filter(|&&i| act[i] == Act::Audio).count();
        let copied: Vec<usize> = kept.iter().copied().filter(|&i| act[i] == Act::Copy).collect();
        // in the order the encodes will run
        let mut w: Vec<f32> = Vec::new();
        for &i in &kept {
            match act[i] {
                Act::Video => w.push(90.0 / n_video.max(1) as f32),
                Act::Audio => w.push(3.0),
                _ => {}
            }
        }
        w.push(3.0);
        if mp4 {
            w.push(2.0);
        }
        self.stages = Stages::new(w);
        let out_final = files::output_path(job, o, taken);

        // remux if needed, to know every copied track's mkvmerge id
        let primary_enc = kept.iter().any(|&i| act[i] != Act::Copy && media.tracks[i].file.is_none());
        let groups = self.groups(&copied, false, want_chapters, want_attach)?;
        self.check()?;

        // encode
        let mut enc_files: Vec<(usize, String, Option<(u32, u32)>)> = Vec::new(); // (track idx, file, fps)
        let mut frames: Vec<(usize, u64)> = Vec::new();
        let mut vn = 0;
        let mut an = 0;
        for &i in &kept {
            let t = media.tracks[i].clone();
            let src = self.track_src(&t);
            match act[i] {
                Act::Video => {
                    let v = t.video.clone().unwrap_or_default();
                    let (fps, assumed) = match v.fps {
                        Some(f) => (f, false),
                        None => ((25, 1), true),
                    };
                    if assumed {
                        self.notes.push("Frame rate unknown, 25 fps assumed".into());
                    }
                    let name = format!("v{vn}.{}", encode::video_ext(o.video));
                    vn += 1;
                    let dec = encode::decoder_args(&src, t.index, &v, vo.ten_bit, fps);
                    let color = encode::effective_color(&v);
                    let enc = encode::encoder_args(o.video, &vo, &color, &name);
                    let exe = match o.video {
                        VideoCodec::X264 => tl.x264.clone(),
                        VideoCodec::X265 => tl.x265.clone(),
                        VideoCodec::SvtAv1 => tl.svtav1.clone(),
                        _ => tl.nvencc.clone(),
                    };
                    let stage = "Video";
                    self.begin(stage);
                    let dur = if t.duration > 0.0 { t.duration } else { media.duration };
                    let p = self.pipeline((&tl.ffmpeg, dec), (&exe, enc), &name, dur)?;
                    if p.dup > 0 || p.drop > 0 {
                        self.notes.push(format!("Frame rate converted: {} frame(s) repeated, {} dropped", p.dup, p.drop));
                    }
                    frames.push((i, p.frames));
                    enc_files.push((i, name, Some(fps)));
                }
                Act::Audio => {
                    an += 1;
                    let ext = encode::audio_ext(o.audio);
                    let name = format!("a{}.{ext}", an - 1);
                    let dec = encode::audio_decoder_args(&src, t.index, t.channels);
                    let kbps = encode::audio_bitrate(o.bitrate, t.channels, o.audio);
                    let (exe, enc) = if o.audio == AudioCodec::Opus {
                        (tl.opusenc.clone(), encode::opus_args(kbps, &name))
                    } else {
                        (tl.qaac.clone(), encode::qaac_args(kbps, &name))
                    };
                    self.begin(&if n_audio > 1 { format!("Audio {an}/{n_audio}") } else { "Audio".to_string() });
                    let dur = if t.duration > 0.0 { t.duration } else { media.duration };
                    self.pipeline((&tl.ffmpeg, dec), (&exe, enc), &name, dur)?;
                    enc_files.push((i, name, None));
                }
                _ => {}
            }
        }
        self.check()?;

        // mux
        let mut inputs: Vec<MuxInput> = Vec::new();
        let mut place_of: Vec<Option<(usize, u32)>> = vec![None; media.tracks.len()];
        for g in &groups {
            let shift = if g.matroska && primary_enc && g.start > 0.0005 { Some(-((g.start * 1000.0).round() as i64)) } else { None };
            let inp_idx = inputs.len();
            let mut tracks = Vec::new();
            for &(i, tid) in &g.tids {
                let t = &media.tracks[i];
                tracks.push(MuxTrack {
                    kind: t.kind,
                    tid,
                    lang: self.lang(&t.lang),
                    title: t.title.clone(),
                    default: t.default,
                    forced: t.forced,
                    video: None,
                    sync_ms: shift,
                });
                place_of[i] = Some((inp_idx, tid));
            }
            inputs.push(MuxInput {
                file: g.path.to_string_lossy().into_owned(),
                primary: g.primary,
                chapters: g.chapters,
                attachments: g.primary && want_attach,
                chapter_sync_ms: shift,
                tracks,
            });
        }
        for (i, name, fps) in &enc_files {
            let t = &media.tracks[*i];
            let video = match (t.kind, fps) {
                (Kind::Video, Some(f)) => {
                    let v = t.video.clone().unwrap_or_default();
                    Some(EncodedVideo { fps: *f, dar: v.dar, color: encode::effective_color(&v) })
                }
                _ => None,
            };
            let inp_idx = inputs.len();
            inputs.push(MuxInput {
                file: name.clone(),
                primary: false,
                chapters: false,
                attachments: false,
                chapter_sync_ms: None,
                tracks: vec![MuxTrack { kind: t.kind, tid: 0, lang: self.lang(&t.lang), title: t.title.clone(), default: t.default, forced: t.forced, video, sync_ms: None }],
            });
            place_of[*i] = Some((inp_idx, 0));
        }
        let order: Vec<(usize, u32)> = (0..media.tracks.len()).filter_map(|i| place_of[i]).collect();
        let mut margs = encode::mux_args("out.mkv", &inputs, &order, if mp4 { Some(10000) } else { None });
        // the @option file keeps odd characters and long lines safe
        let json = format!("[{}]", margs.drain(..).map(|s| json_str(&s)).collect::<Vec<_>>().join(",\n"));
        std::fs::write(self.tmp.join("opts.json"), json).map_err(|e| Fail::msg(format!("Cannot write the option file: {e}")))?;
        self.begin("Muxing");
        let mm = tl.mkvmerge.clone();
        let p = self.run_tool("mkvmerge", &mm, &[os("@opts.json")], Flavor::Mkv, 0.0)?;
        match p.code() {
            Some(0) => {}
            Some(1) => {
                for wline in lock(&p.prog).warnings.iter() {
                    let n = format!("mkvmerge: {wline}");
                    if !self.notes.contains(&n) {
                        self.notes.push(n);
                    }
                }
            }
            _ => return Err(Fail::msg(p.error_line())),
        }
        let mkv = self.tmp.join("out.mkv");
        self.verify_mkv(&mkv, &order, &frames, &place_of)?;

        let result = if mp4 {
            self.to_mp4(&mkv, &enc_files)?
        } else {
            mkv
        };
        self.check()?;
        if !result.exists() {
            return Err(Fail::msg("The result is missing"));
        }
        let placed = place(&result, &out_final).map_err(|e| Fail::msg(format!("Cannot write {}: {e}", out_final.display())))?;
        Ok(Outcome { output: placed, note: self.notes.join("; ") })
    }

    /// The finished MKV has every track and every frame sent.
    fn verify_mkv(&mut self, mkv: &Path, order: &[(usize, u32)], frames: &[(usize, u64)], place_of: &[Option<(usize, u32)>]) -> R<()> {
        let info = probe::mkv_info(&self.tools, &a(mkv)).ok_or_else(|| Fail::msg("The muxed file cannot be read back"))?;
        if info.tracks.iter().filter(|t| t.kind.is_some()).count() != order.len() {
            return Err(Fail::msg("The muxed file lacks tracks"));
        }
        let media = &self.job.media;
        // output position k (in `order`) is the k-th track listed in the file
        for &(i, sent) in frames {
            let pos = order.iter().position(|x| Some(*x) == place_of[i]).unwrap_or(usize::MAX);
            let t = info.tracks.get(pos);
            if t.and_then(|t| t.kind) != Some(Kind::Video) || media.tracks[i].kind != Kind::Video {
                return Err(Fail::msg("The muxed file's tracks are not as planned"));
            }
            match t.and_then(|t| t.frames) {
                Some(n) if n == sent => {}
                Some(n) => return Err(Fail::msg(format!("Video incomplete: {n} of {sent} frames reached the file"))),
                None => return Err(Fail::msg("Cannot verify the video frame count")),
            }
        }
        Ok(())
    }

    /// The MKV becomes an MP4; picture subtitles and attachments are already out of it.
    fn to_mp4(&mut self, mkv: &Path, enc_files: &[(usize, String, Option<(u32, u32)>)]) -> R<PathBuf> {
        let info = probe::probe_any(&self.tools, &a(mkv)).map_err(|e| Fail::msg(format!("Cannot read the muxed file: {e}")))?;
        let maps: Vec<u32> = info.tracks.iter().map(|t| t.index).collect();
        let mut hevc = Vec::new();
        let mut vpos = 0;
        for t in &info.tracks {
            if t.kind == Kind::Video {
                if t.codec == "hevc" {
                    hevc.push(vpos);
                }
                vpos += 1;
            }
        }
        let fps = enc_files.iter().find_map(|(_, _, f)| *f);
        let args = encode::mp4_args("out.mkv", "out.mp4", &maps, &hevc, fps.map(encode::mp4_timescale));
        self.begin("Muxing");
        let ff = self.tools.ffmpeg.clone();
        let p = self.run_tool("ffmpeg", &ff, &args, Flavor::Ffmpeg, info.duration)?;
        if !p.ok() {
            return Err(Fail::msg(p.error_line()));
        }
        let out = self.tmp.join("out.mp4");
        let back = probe::probe_any(&self.tools, &a(&out)).map_err(|e| Fail::msg(format!("The MP4 cannot be read back: {e}")))?;
        for k in [Kind::Video, Kind::Audio, Kind::Subtitle] {
            let (x, y) = (info.tracks.iter().filter(|t| t.kind == k).count(), back.tracks.iter().filter(|t| t.kind == k).count());
            if x != y {
                return Err(Fail::msg("The MP4 lacks tracks"));
            }
        }
        Ok(out)
    }

    // ----- extract -----

    fn extract(&mut self) -> R<Outcome> {
        let (job, o) = (self.job, self.o);
        let media = &job.media;
        let kept: Vec<usize> = (0..media.tracks.len()).filter(|&i| media.tracks[i].keep).collect();
        let want_chapters = job.keep_chapters && media.chapters > 0;
        let want_attach = job.keep_attachments && media.attachments > 0;
        if kept.is_empty() && !want_chapters && !want_attach {
            return Err(Fail::msg("No track selected"));
        }
        let groups = self.groups(&kept, true, want_chapters, want_attach)?;
        self.check()?;
        let steps: usize =
            groups.iter().map(|g| (!g.tids.is_empty()) as usize + (g.primary && g.chapters) as usize + (g.primary && !g.attachments.is_empty()) as usize).sum();
        if steps == 0 {
            return Err(Fail::msg("Nothing to extract"));
        }
        self.stages = Stages::new(vec![1.0; steps.max(1)]);
        let stem = {
            let c = files::clean_name(&crate::model::stem(&media.path));
            if c.is_empty() {
                "output".to_string()
            } else {
                c
            }
        };
        let tl = self.tools.clone();
        // (temp name, final directory-relative name)
        let mut results: Vec<(String, String)> = Vec::new();
        let mut attach_results: Vec<(String, String)> = Vec::new();
        let mut n = 0;
        for (gi, g) in groups.iter().enumerate() {
            let mut tr_args: Vec<OsString> = vec![os("--ui-language"), os("en"), os("--gui-mode"), g.path.clone().into_os_string(), os("tracks")];
            let mut pending: Vec<(String, String)> = Vec::new();
            for &(i, tid) in &g.tids {
                let t = &media.tracks[i];
                let ext = encode::extract_ext(&t.codec);
                let tmp_name = format!("t{n}.{ext}");
                n += 1;
                tr_args.push(os(&format!("{tid}:{tmp_name}")));
                let mut tt = t.clone();
                tt.lang = probe::clean_lang(&tt.lang);
                pending.push((tmp_name, encode::extract_name(&stem, &tt)));
            }
            if !g.tids.is_empty() {
                self.begin("Extracting");
                let p = self.run_tool("mkvextract", &tl.mkvextract, &tr_args, Flavor::Mkv, 0.0)?;
                if !matches!(p.code(), Some(0) | Some(1)) {
                    return Err(Fail::msg(p.error_line()));
                }
                for (t, _) in &pending {
                    if !self.tmp.join(t).exists() {
                        return Err(Fail::msg(format!("mkvextract wrote no {t}")));
                    }
                }
                results.extend(pending);
            }
            if g.primary && g.chapters {
                let name = format!("chapters{gi}.xml");
                let args = [os("--ui-language"), os("en"), os("--gui-mode"), g.path.clone().into_os_string(), os("chapters"), os(&name)];
                self.begin("Extracting");
                let p = self.run_tool("mkvextract", &tl.mkvextract, &args, Flavor::Mkv, 0.0)?;
                if !matches!(p.code(), Some(0) | Some(1)) {
                    return Err(Fail::msg(p.error_line()));
                }
                if !self.tmp.join(&name).exists() {
                    return Err(Fail::msg("mkvextract wrote no chapters"));
                }
                results.push((name, format!("{stem}.chapters.xml")));
            }
            if g.primary && !g.attachments.is_empty() {
                let names = files::attachment_names(&g.attachments.iter().map(|x| (x.id, x.name.clone())).collect::<Vec<_>>());
                let mut args = vec![os("--ui-language"), os("en"), os("--gui-mode"), g.path.clone().into_os_string(), os("attachments")];
                let mut tmp_names = Vec::new();
                for x in &g.attachments {
                    let t = format!("att{}", x.id);
                    args.push(os(&format!("{}:{t}", x.id)));
                    tmp_names.push(t);
                }
                self.begin("Extracting");
                let p = self.run_tool("mkvextract", &tl.mkvextract, &args, Flavor::Mkv, 0.0)?;
                if !matches!(p.code(), Some(0) | Some(1)) {
                    return Err(Fail::msg(p.error_line()));
                }
                for (t, nm) in tmp_names.into_iter().zip(names) {
                    if self.tmp.join(&t).exists() {
                        attach_results.push((t, nm));
                    }
                }
            }
        }
        self.check()?;
        // everything worked: now the files get their final names, none replaced
        let dir = files::out_folder(job, o);
        for (t, f) in &results {
            let placed = place(&self.tmp.join(t), &dir.join(f)).map_err(|e| Fail::msg(format!("Cannot write {f}: {e}")))?;
            // a VobSub pair keeps one stem
            if t.ends_with(".idx") {
                let sub_from = self.tmp.join(t.replace(".idx", ".sub"));
                if sub_from.exists() {
                    place(&sub_from, &placed.with_extension("sub")).map_err(|e| Fail::msg(format!("Cannot write the .sub file: {e}")))?;
                }
            }
        }
        if !attach_results.is_empty() {
            let adir = dir.join(format!("{stem} attachments"));
            std::fs::create_dir_all(&adir).map_err(|e| Fail::msg(format!("Cannot create {}: {e}", adir.display())))?;
            for (t, f) in &attach_results {
                place(&self.tmp.join(t), &adir.join(f)).map_err(|e| Fail::msg(format!("Cannot write {f}: {e}")))?;
            }
        }
        Ok(Outcome { output: dir, note: self.notes.join("; ") })
    }
}

fn exe_name(p: &Path) -> String {
    p.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_else(|| "tool".into())
}

fn json_str(s: &str) -> String {
    serde_json::Value::String(s.to_string()).to_string()
}

/// Runs one job to the end on the calling thread. `taken`: outputs of earlier jobs of the same run.
/// `report(stage, overall 0..1, fps)` is called every ~60 ms while something runs.
pub fn run_job(
    tools: &Tools,
    job: &Job,
    o: &Options,
    taken: &[PathBuf],
    control: &Control,
    report: &mut dyn FnMut(String, f32, f32),
) -> State {
    let started = Instant::now();
    let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| run_inner(tools, job, o, taken, control, report)));
    match res {
        Ok(Ok(out)) => State::Done { output: out.output, seconds: started.elapsed().as_secs() as u32, note: out.note },
        Ok(Err(Fail::Cancelled)) => State::Cancelled,
        Ok(Err(Fail::Msg(m))) => State::Failed { error: m },
        Err(_) => State::Failed { error: "Internal error".into() },
    }
}

fn run_inner(tools: &Tools, job: &Job, o: &Options, taken: &[PathBuf], ctl: &Control, report: &mut dyn FnMut(String, f32, f32)) -> R<Outcome> {
    if !job.media.path.is_file() {
        return Err(Fail::msg("Source file not found"));
    }
    if ctl.cancelled() {
        return Err(Fail::Cancelled);
    }
    let tools = tools.absolute();
    if !tools.ffmpeg.exists() || !tools.mkvmerge.exists() {
        return Err(Fail::msg("ffmpeg or mkvmerge not found"));
    }
    let dir = a(&files::out_folder(job, o));
    std::fs::create_dir_all(&dir).map_err(|e| Fail::msg(format!("Cannot create the output folder: {e}")))?;
    let tmp = make_tmp(&dir).map_err(|e| Fail::msg(format!("Cannot make a temporary folder: {e}")))?;
    let mut r = Runner { tools, job, o, ctl, report, tmp: tmp.clone(), notes: Vec::new(), stages: Stages::new(vec![1.0]) };
    let res = match o.mode {
        Mode::Convert => r.convert(taken),
        Mode::Extract => r.extract(),
    };
    remove_tmp(&tmp);
    res
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn progress_is_weighted_monotonic_and_never_one() {
        let mut s = Stages::new(vec![90.0, 3.0, 3.0]);
        s.idx = 0;
        assert_eq!(s.overall(0.0), 0.0);
        let half = s.overall(0.5);
        assert!((half - 45.0 / 96.0).abs() < 1e-5);
        assert!(s.overall(0.2) >= half, "never goes back");
        s.idx = 2;
        let v = s.overall(1.0);
        assert!(v < 1.0 && v > 0.98);
        s.hold = true;
        s.idx = 0;
        assert!(s.overall(1.0) >= v, "a held side step moves nothing");
    }

    #[test]
    fn ffmpeg_progress_keys_stay_out_of_the_error_tail() {
        let tail = Mutex::new(VecDeque::new());
        let prog = Mutex::new(Prog::default());
        for l in ["frame=12", "fps=24.5", "stream_0_0_q=-0.0", "out_time_us=500000", "dup_frames=1", "drop_frames=2", "progress=continue", "Invalid data found when processing input"] {
            handle_line(Flavor::Ffmpeg, l, &tail, &prog);
        }
        assert_eq!(lock(&tail).iter().cloned().collect::<Vec<_>>(), ["Invalid data found when processing input"]);
        let p = lock(&prog);
        assert_eq!((p.frames, p.out_us, p.dup, p.drop), (12, 500000, 1, 2));
        assert_eq!(p.fps, 24.5);
    }

    #[test]
    fn mkvmerge_progress_and_warnings() {
        let tail = Mutex::new(VecDeque::new());
        let prog = Mutex::new(Prog::default());
        handle_line(Flavor::Mkv, "#GUI#progress 42%", &tail, &prog);
        handle_line(Flavor::Mkv, "#GUI#warning Something odd", &tail, &prog);
        handle_line(Flavor::Mkv, "#GUI#error broke", &tail, &prog);
        assert_eq!(lock(&prog).pct, 42.0);
        assert_eq!(lock(&prog).warnings, ["Something odd"]);
        assert_eq!(lock(&tail).len(), 2);
    }

    #[test]
    fn tail_keeps_only_the_last_lines() {
        let tail = Mutex::new(VecDeque::new());
        let prog = Mutex::new(Prog::default());
        for i in 0..100 {
            handle_line(Flavor::Plain, &format!("line {i}"), &tail, &prog);
        }
        let t = lock(&tail);
        assert_eq!((t.len(), t.front().unwrap().as_str(), t.back().unwrap().as_str()), (TAIL, "line 60", "line 99"));
    }
}
