// Running a job: the children (all in one Windows Job Object), the pipes between them, progress, the checks
// that a result is complete, and the final non-overwriting move. No GUI code in here.
use std::collections::VecDeque;
use std::ffi::OsString;
use std::io::{BufReader, BufWriter, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use crate::chunk;
use crate::encode::{self, EncodedVideo, MuxInput, MuxTrack, Source};
use crate::files;
use crate::model::{AudioCodec, Container, Job, Kind, Mode, Options, State, Track, VideoCodec, VideoOptions};
use crate::probe::{self, MkAttachment};
use crate::quality;
use crate::scenes;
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

    /// Takes the exit status once there is one, and then the rest of the output.
    fn poll(&mut self) -> R<bool> {
        if self.status.is_none() {
            self.status = self.ctl.try_wait(&mut self.child).map_err(|e| Fail::msg(format!("{}: {e}", self.name)))?;
            if self.status.is_some() {
                for h in self.readers.drain(..) {
                    let _ = h.join();
                }
            }
        }
        Ok(self.status.is_some())
    }
}

/// No child outlives the code that watches it.
impl Drop for Proc {
    fn drop(&mut self) {
        if self.status.is_none() {
            self.kill();
        }
    }
}

// ---------- decoder and encoder pairs, several at once ----------

struct Pair {
    dec: Vec<OsString>,
    exe: PathBuf,
    enc: Vec<OsString>,
    frames: u64,
}

struct Active {
    k: usize,
    dec: Proc,
    enc: Proc,
    accepted: bool,
}

enum Stop {
    /// Cancelled, or a process that could not be run at all.
    Fail(Fail),
    /// An encoder failed: its line.
    Encoder(String),
    /// The pictures did not arrive as they should.
    Pictures(String),
}

impl From<Fail> for Stop {
    fn from(f: Fail) -> Stop {
        Stop::Fail(f)
    }
}

/// What a pair has finished.
enum Part {
    /// The decoder sent this many pictures.
    Pictures(u64),
    /// The encoder's file is complete.
    File,
}

/// The pictures looked at where a chunk starts, before anything is encoded.
const PROBE: u64 = 8;

/// What the scan of a whole track found.
struct Scan {
    crc: Vec<(u64, u32)>,
    plan: Vec<(u64, u64)>,
    phase: f64,
    dup: u64,
    drop: u64,
    damaged: bool,
}

/// A finished encode of a whole track.
struct Encoded {
    name: String,
    prog: Prog,
    size: u64,
    qualities: Vec<i32>,
    /// Scenes below the target and by how much; None: not measured.
    failed: Option<(usize, u64)>,
}

const DAMAGED: &str = "Source damaged or incomplete";

/// The check for samples.
fn some_pictures(_: usize, part: Part) -> Result<(), String> {
    match part {
        Part::Pictures(0) => Err("no pictures in a sample".into()),
        _ => Ok(()),
    }
}

/// The start of a file, enough for its headers.
fn head_of(p: &Path) -> std::io::Result<Vec<u8>> {
    let mut b = Vec::new();
    std::fs::File::open(p)?.take(64 << 10).read_to_end(&mut b)?;
    Ok(b)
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

    /// The stage starts over: the bar goes back to where it began.
    fn restart(&mut self) {
        self.last = self.weights.iter().take(self.idx.max(0) as usize).sum::<f32>() / self.total;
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
        let n = DAMAGED.to_string();
        if (short || !lock(&decp.tail).is_empty()) && !self.notes.contains(&n) {
            self.notes.push(n);
        }
        Ok(Prog { out_us: g.out_us, fps: g.fps, frames: g.frames, dup: g.dup, drop: g.drop, pct: g.pct, warnings: Vec::new() })
    }

    fn start_pair(&self, k: usize, j: &Pair) -> R<Active> {
        let (r, w) = make_pipe().map_err(|e| Fail::msg(format!("Cannot make a pipe: {e}")))?;
        let enc = self.start(&exe_name(&j.exe), &j.exe, &j.enc, Flavor::Plain, r, None)?;
        let dec = self.start("ffmpeg", &self.tools.ffmpeg, &j.dec, Flavor::Ffmpeg, Stdio::null(), Some(w))?;
        Ok(Active { k, dec, enc, accepted: false })
    }

    /// Runs decoder-encoder pairs, `workers` at a time, in order; the first failure ends them all. `accept` sees
    /// what each pair (by index) finished and may say what is wrong with it. `span`: the part of the stage this is.
    fn pairs(
        &mut self,
        jobs: &[Pair],
        workers: usize,
        span: (f32, f32),
        accept: &dyn Fn(usize, Part) -> Result<(), String>,
    ) -> Result<Vec<u64>, Stop> {
        let total = jobs.iter().map(|j| j.frames).sum::<u64>().max(1);
        let mut sent = vec![0; jobs.len()];
        let mut active: Vec<Active> = Vec::new(); // dropped on every way out, which kills what still runs
        let (mut next, mut finished) = (0, 0);
        loop {
            self.check()?;
            while next < jobs.len() && active.len() < workers.max(1) {
                active.push(self.start_pair(next, &jobs[next])?);
                next += 1;
            }
            let (mut now, mut fps, mut ended) = (finished, 0.0, false);
            let mut i = 0;
            while i < active.len() {
                let x = &mut active[i];
                let enc_over = x.enc.poll()?;
                let dec_over = x.dec.poll()?;
                let (frames, rate, produced) = {
                    let g = lock(&x.dec.prog);
                    (g.frames, g.fps, g.frames > 0 || g.out_us > 0)
                };
                if enc_over && !x.enc.ok() {
                    self.check()?; // a cancel kills them too
                    // a decoder that never produced a picture is the root cause
                    return Err(if dec_over && !x.dec.ok() && !produced {
                        Stop::Pictures(x.dec.error_line())
                    } else {
                        Stop::Encoder(x.enc.error_line())
                    });
                }
                if dec_over && x.dec.ok() && !x.accepted {
                    accept(x.k, Part::Pictures(frames)).map_err(Stop::Pictures)?;
                    x.accepted = true;
                }
                if dec_over && enc_over {
                    self.check()?;
                    if !x.dec.ok() {
                        return Err(Stop::Pictures(x.dec.error_line()));
                    }
                    accept(x.k, Part::File).map_err(Stop::Pictures)?;
                    sent[x.k] = frames;
                    finished += jobs[x.k].frames;
                    now += jobs[x.k].frames;
                    active.swap_remove(i);
                    ended = true;
                    continue;
                }
                now += frames.min(jobs[x.k].frames);
                if !dec_over {
                    fps += rate;
                }
                i += 1;
            }
            self.tick(span.0 + span.1 * (now as f64 / total as f64) as f32, fps);
            if next == jobs.len() && active.is_empty() {
                return Ok(sent);
            }
            if !ended {
                std::thread::sleep(Duration::from_millis(60));
            }
        }
    }

    /// Reads the whole track once for its checksums and scene changes, and plans the chunks. Or says why not.
    fn scan(&mut self, s: &Source, dur: f64) -> R<Result<Scan, String>> {
        let (crc, cuts) = (self.tmp.join("scan.crc"), self.tmp.join("scan.txt"));
        let ff = self.tools.ffmpeg.clone();
        let p = self.run_tool("ffmpeg", &ff, &s.scan_args("scan.crc", "scan.txt"), Flavor::Ffmpeg, dur)?;
        let sums = std::fs::read_to_string(&crc).ok().and_then(|t| chunk::parse_crc(&t));
        let seen = std::fs::File::open(&cuts).ok().map(|f| chunk::parse_cuts(BufReader::new(f)));
        let _ = std::fs::remove_file(&crc);
        let _ = std::fs::remove_file(&cuts);
        if !p.ok() {
            return Ok(Err(p.error_line()));
        }
        let (Some(crc), Some((first, cuts))) = (sums, seen) else { return Ok(Err("the scan cannot be read".into())) };
        let (sent, dup, drop) = {
            let g = lock(&p.prog);
            (g.frames, g.dup, g.drop)
        };
        if crc.is_empty() || crc.len() as u64 != sent {
            return Ok(Err(format!("the scan has {} of {sent} frames", crc.len())));
        }
        let fps = s.fps.0 as f64 / s.fps.1 as f64;
        let phase = chunk::phase(first, fps);
        let damaged = dur - crc.len() as f64 / fps > 1.0 || !lock(&p.tail).is_empty();
        let plan = chunk::plan(crc.len() as u64, &chunk::cut_frames(&cuts, phase, fps), fps);
        let mut scan = Scan { crc, plan, phase, dup, drop, damaged };
        let good = self.probe_cuts(s, &scan)?;
        match chunk::merge(&scan.plan, &good) {
            Some(p) => scan.plan = p,
            None => {
                let bad = good.iter().filter(|g| !**g).count();
                return Ok(Err(format!("{bad} of {} chunk starts give other pictures", good.len() - 1)));
            }
        }
        Ok(Ok(scan))
    }

    /// Whether seeking to each chunk gives the scan's pictures, judged by its first ones.
    fn probe_cuts(&mut self, s: &Source, scan: &Scan) -> R<Vec<bool>> {
        let fps = s.fps.0 as f64 / s.fps.1 as f64;
        let ff = self.tools.ffmpeg.clone();
        let mut good = vec![true; scan.plan.len()];
        let starts: Vec<usize> = (1..scan.plan.len()).collect();
        for some in starts.chunks(chunk::workers(s.info.width, s.info.height, chunk::free_ram())) {
            let mut procs = Vec::new();
            for &k in some {
                let (first, len) = scan.plan[k];
                let args = s.probe_args(chunk::seek_to(first, scan.phase, fps), len.min(PROBE), &format!("p{k}.crc"));
                procs.push(self.start("ffmpeg", &ff, &args, Flavor::Ffmpeg, Stdio::null(), None)?);
            }
            self.wait(&mut procs.iter_mut().collect::<Vec<_>>(), 0, 0.0)?;
            for (p, &k) in procs.iter().zip(some) {
                let (first, len) = scan.plan[k];
                let file = self.tmp.join(format!("p{k}.crc"));
                let sums = std::fs::read_to_string(&file).unwrap_or_default();
                good[k] = p.ok() && chunk::same_pictures(&scan.crc, first, len.min(PROBE), &sums);
                let _ = std::fs::remove_file(&file);
            }
        }
        Ok(good)
    }

    /// Encodes the track as chunks into `out`. Or says why it has to be encoded whole (empty: chunks would bring
    /// nothing); nothing is left behind then.
    fn chunks(&mut self, s: &Source, scan: &Scan, vo: &VideoOptions, exe: &Path, out: &str) -> R<Result<(), String>> {
        let codec = self.o.video;
        let fps = s.fps.0 as f64 / s.fps.1 as f64;
        let plan = &scan.plan;
        let workers = chunk::workers(s.info.width, s.info.height, chunk::free_ram()).min(plan.len());
        if workers < 2 {
            return Ok(Err(String::new()));
        }
        let mut share = chunk::share(codec, workers, cores());
        if codec == VideoCodec::X264 {
            share.push("--stitchable".into()); // the same headers whatever the pictures are
        }
        let color = encode::effective_color(s.info);
        let name = |k: usize| format!("c{k}.{}", encode::video_ext(codec));
        let jobs: Vec<Pair> = plan
            .iter()
            .enumerate()
            .map(|(k, &(first, frames))| Pair {
                dec: s.chunk_args(chunk::seek_to(first, scan.phase, fps), frames, &format!("c{k}.crc")),
                exe: exe.to_path_buf(),
                enc: encode::encoder_args(codec, vo, self.o.content, &color, s.fps, &share, &name(k)),
                frames,
            })
            .collect();
        let tmp = self.tmp.clone();
        let headers = std::cell::RefCell::new(None); // the first finished chunk's
        let accept = |k: usize, part: Part| match part {
            Part::Pictures(sent) => {
                let (first, len) = plan[k];
                let sums = std::fs::read_to_string(tmp.join(format!("c{k}.crc"))).unwrap_or_default();
                if sent == len && chunk::same_pictures(&scan.crc, first, len, &sums) {
                    Ok(())
                } else {
                    Err(format!("chunk {}: the pictures differ", k + 1))
                }
            }
            Part::File => {
                let h = head_of(&tmp.join(name(k))).map(|b| chunk::headers(codec, &b)).unwrap_or_default();
                if !h.is_empty() && *headers.borrow_mut().get_or_insert_with(|| h.clone()) == h {
                    Ok(())
                } else {
                    Err(format!("chunk {}: the stream headers differ", k + 1))
                }
            }
        };
        let done = match self.pairs(&jobs, workers, (0.0, 1.0), &accept) {
            Ok(_) => self.join(plan, &name, scan.crc.len() as u64, out)?,
            Err(Stop::Fail(f)) => return Err(f),
            Err(Stop::Encoder(e) | Stop::Pictures(e)) => Err(e),
        };
        for k in 0..plan.len() {
            let _ = std::fs::remove_file(tmp.join(name(k)));
            let _ = std::fs::remove_file(tmp.join(format!("c{k}.crc")));
        }
        if done.is_err() {
            let _ = std::fs::remove_file(tmp.join(out));
        }
        self.check()?;
        Ok(done)
    }

    /// The finished chunks one after the other in `out`; each is deleted once it is in. A disk error is the
    /// job's: a whole encode would need the same room.
    fn join(&self, plan: &[(u64, u64)], name: &dyn Fn(usize) -> String, total: u64, out: &str) -> R<Result<(), String>> {
        let io = |e: std::io::Error| Fail::msg(format!("Cannot join the chunks: {e}"));
        let mut w = BufWriter::with_capacity(1 << 20, std::fs::File::create(self.tmp.join(out)).map_err(io)?);
        let mut head = None;
        for (k, &(first, len)) in plan.iter().enumerate() {
            self.check()?;
            let p = self.tmp.join(name(k));
            let mut f = BufReader::with_capacity(1 << 20, std::fs::File::open(&p).map_err(io)?);
            if self.o.video == VideoCodec::SvtAv1 {
                match chunk::append_ivf(&mut f, &mut w, first, len, total, &mut head) {
                    Ok(()) => {}
                    Err(chunk::JoinError::Io(e)) => return Err(io(e)),
                    Err(chunk::JoinError::Format(e)) => return Ok(Err(format!("chunk {}: {e}", k + 1))),
                }
            } else {
                std::io::copy(&mut f, &mut w).map_err(io)?;
            }
            drop(f);
            let _ = std::fs::remove_file(&p);
        }
        w.flush().map_err(io)?;
        Ok(Ok(()))
    }

    /// Only a cancel ends the job; any other failure to measure becomes its reason.
    fn measured<T>(&self, r: Result<T, Stop>) -> R<Result<T, String>> {
        match r {
            Ok(v) => Ok(Ok(v)),
            Err(Stop::Fail(Fail::Cancelled)) => Err(Fail::Cancelled),
            Err(Stop::Fail(Fail::Msg(m)) | Stop::Encoder(m) | Stop::Pictures(m)) => {
                self.check()?;
                Ok(Err(m))
            }
        }
    }

    /// The bytes of the track's packets, and where the samples for its quality start (empty: no idea).
    fn packets(&mut self, s: &Source, dur: f64) -> Result<(u64, Vec<f64>), Stop> {
        const LIST: &str = "packets.crc";
        let ff = self.tools.ffmpeg.clone();
        let p = self.run_tool("ffmpeg", &ff, &s.packet_args(LIST), Flavor::Ffmpeg, dur)?;
        let list = self.tmp.join(LIST);
        let found = std::fs::File::open(&list).ok().and_then(|f| scenes::parse_packets(BufReader::new(f)));
        let _ = std::fs::remove_file(&list);
        match found {
            Some(v) if p.ok() => Ok((v.iter().map(|x| x.1).sum(), scenes::samples(&v, dur))),
            _ => Err(Stop::Pictures("the packets cannot be read".into())),
        }
    }

    /// The scene changes of the track as frame numbers.
    fn cuts(&mut self, s: &Source, dur: f64) -> Result<Vec<u64>, Stop> {
        const LIST: &str = "scan.txt";
        let ff = self.tools.ffmpeg.clone();
        let p = self.run_tool("ffmpeg", &ff, &s.cuts_args(LIST), Flavor::Ffmpeg, dur)?;
        let list = self.tmp.join(LIST);
        let some = std::fs::metadata(&list).is_ok_and(|m| m.len() > 0);
        let seen = std::fs::File::open(&list).ok().filter(|_| some).map(|f| chunk::parse_cuts(BufReader::new(f)));
        let _ = std::fs::remove_file(&list);
        if !p.ok() {
            return Err(Stop::Pictures(p.error_line()));
        }
        let Some((first, cuts)) = seen else { return Err(Stop::Pictures("the scan cannot be read".into())) };
        let fps = s.fps.0 as f64 / s.fps.1 as f64;
        Ok(chunk::cut_frames(&cuts, chunk::phase(first, fps), fps))
    }

    /// Deletes an encode that is not wanted; an antivirus may hold it for a moment.
    fn discard(&self, name: &str) -> bool {
        let p = self.tmp.join(name);
        for _ in 0..15 {
            if std::fs::remove_file(&p).is_ok() || !p.exists() {
                return true;
            }
            std::thread::sleep(Duration::from_millis(200));
        }
        false
    }

    /// Encodes the whole track up to `scenes::PASSES` times, starting at `vo.quality`; each pass corrects the
    /// scenes' qualities by what the one before lost. Returns the best encode. Files are named after `stem`.
    fn passes(&mut self, s: &Source, vo: &VideoOptions, exe: &Path, cuts: &[u64], stem: &str, dur: f64) -> R<Encoded> {
        let codec = self.o.video;
        let ff = self.tools.ffmpeg.clone();
        let dec = encode::decoder_args(s.path, s.index, s.info, s.ten_bit, s.fps);
        let color = encode::effective_color(s.info);
        let most = scenes::max_bitrate(s.info.width, s.info.height, &vo.extra);
        let (_, top) = quality::range(codec, self.o.content);
        let mut zones: Vec<scenes::Zone> = Vec::new(); // known once a pass has counted the frames
        let mut frames = 0;
        let mut source = Vec::new(); // its pictures against themselves
        let mut best: Option<Encoded> = None;
        let mut stopped = None;
        let mut done = 0;
        for pass in 1..=scenes::PASSES {
            let name = format!("{stem}p{pass}.{}", encode::video_ext(codec));
            self.begin(&format!("Video (pass {pass})"));
            let mut limits = scenes::max_bitrate_args(most);
            limits.extend(scenes::zone_args(&zones, vo.quality));
            let enc = encode::encoder_args(codec, vo, self.o.content, &color, s.fps, &limits, &name);
            let prog = match self.pipeline((&ff, dec.clone()), (exe, enc), &name, dur) {
                Ok(p) => p,
                Err(Fail::Msg(m)) if best.is_some() => {
                    self.check()?;
                    self.discard(&name);
                    stopped = Some(format!("pass {pass} failed: {m}"));
                    break;
                }
                Err(e) => return Err(e),
            };
            done = pass;
            if pass == 1 {
                frames = prog.frames;
                zones = scenes::zones(frames, cuts, s.fps.0 as f64 / s.fps.1 as f64, vo.quality);
            }
            self.begin("Checking");
            let seen = if prog.frames == frames {
                self.losses(s, &dec, &name, frames, &zones, &mut source)
            } else {
                Err(Stop::Pictures("the passes' frame counts differ".into()))
            };
            let seen = self.measured(seen)?;
            let size = std::fs::metadata(self.tmp.join(&name)).map_or(0, |m| m.len());
            let failed = seen.as_ref().ok().map(|l| scenes::failures(&zones, l));
            // an encode that could not be measured never replaces one that was
            let wins = match (&best, failed) {
                (None, _) => true,
                (Some(b), Some(n)) => scenes::better((n, size), (b.failed.unwrap_or((usize::MAX, 0)), b.size)),
                (Some(_), None) => false,
            };
            let new = Encoded { name, prog, size, qualities: zones.iter().map(|z| z.q).collect(), failed };
            let loser = if wins { best.replace(new) } else { Some(new) };
            let gone = match loser {
                Some(l) => self.discard(&l.name),
                None => true,
            };
            match seen {
                Err(why) => {
                    stopped = Some(why);
                    break;
                }
                Ok(l) => {
                    if pass == scenes::PASSES || !scenes::advance(&mut zones, &l, pass, top) {
                        break;
                    }
                }
            }
            if !gone {
                stopped = Some("an earlier encode cannot be deleted".into());
                break;
            }
        }
        let best = best.ok_or_else(|| Fail::msg("No encode was finished"))?;
        self.notes.push(scenes::note(&best.qualities, done, best.failed.map(|f| f.0), stopped.as_deref()));
        Ok(best)
    }

    /// What the encode `name` loses in each zone. `source` is measured the first time and kept.
    fn losses(
        &mut self,
        s: &Source,
        dec: &[OsString],
        name: &str,
        frames: u64,
        zones: &[scenes::Zone],
        source: &mut Vec<scenes::Picture>,
    ) -> Result<Vec<scenes::Loss>, Stop> {
        let mut span = (0.0, 1.0);
        if source.is_empty() {
            *source = self.pictures(s, dec, None, frames, (0.0, 0.5))?;
            span = (0.5, 0.5);
        }
        let encode = self.pictures(s, dec, Some(name), frames, span)?;
        Ok(scenes::losses(zones, source, &encode, s.fps.0 as f64 / s.fps.1 as f64))
    }

    /// The scores of all the track's `frames` pictures, in an encode of it or (None) in the source itself.
    fn pictures(&mut self, s: &Source, dec: &[OsString], encode: Option<&str>, frames: u64, span: (f32, f32)) -> Result<Vec<scenes::Picture>, Stop> {
        let (sent, log) = self.compare(s, dec, encode, frames, span)?;
        let found = std::fs::File::open(&log).ok().and_then(|f| scenes::parse_pictures(BufReader::new(f)));
        let _ = std::fs::remove_file(&log);
        match found {
            Some(v) if sent == frames && v.len() as u64 == frames => Ok(v),
            Some(_) => Err(Stop::Pictures("the frame counts differ".into())),
            None => Err(Stop::Pictures("no score for every picture".into())),
        }
    }

    /// The quality number to use, or why it could not be found.
    fn find_quality(&mut self, s: &Source, vo: &VideoOptions, exe: &Path, starts: &[f64]) -> R<Result<i32, String>> {
        let r = self.search_quality(s, vo, exe, starts);
        self.measured(r)
    }

    fn search_quality(&mut self, s: &Source, vo: &VideoOptions, exe: &Path, starts: &[f64]) -> Result<i32, Stop> {
        let codec = self.o.video;
        let frames = quality::sample_frames(s.fps.0 as f64 / s.fps.1 as f64);
        let decs: Vec<Vec<OsString>> = starts.iter().map(|t| s.sample_args(Some(*t), frames)).collect();
        let workers = if codec == VideoCodec::NvencAv1 { 1 } else { chunk::workers(s.info.width, s.info.height, chunk::free_ram()) };
        let share = if codec == VideoCodec::NvencAv1 {
            scenes::max_bitrate_args(scenes::max_bitrate(s.info.width, s.info.height, &vo.extra))
        } else {
            chunk::share(codec, workers, cores())
        };
        let color = encode::effective_color(s.info);
        let (lo, hi) = quality::range(codec, self.o.content);
        // the stage in equal parts: the ceilings, then encoding and scoring for every number tried
        let part = 1.0 / (1 + 2 * quality::steps(lo, hi)) as f32;
        let small = part / decs.len() as f32;
        let mut ceilings = Vec::new();
        for (i, d) in decs.iter().enumerate() {
            ceilings.push(self.score(s, d, None, frames, (small * i as f32, small))?);
        }
        let mut at = part;
        quality::search(lo, hi, |q| {
            let vo = VideoOptions { quality: q, ..vo.clone() };
            let name = |i: usize| format!("q{i}.{}", encode::video_ext(codec));
            let jobs: Vec<Pair> = decs
                .iter()
                .enumerate()
                .map(|(i, d)| Pair {
                    dec: d.clone(),
                    exe: exe.to_path_buf(),
                    enc: encode::encoder_args(codec, &vo, self.o.content, &color, s.fps, &share, &name(i)),
                    frames,
                })
                .collect();
            let sent = self.pairs(&jobs, workers, (at, part), &some_pictures)?;
            let mut good = true;
            for (i, d) in decs.iter().enumerate() {
                let (n, score, cambi) = self.score(s, d, Some(&name(i)), frames, (at + part + small * i as f32, small))?;
                if n != sent[i] || n != ceilings[i].0 {
                    return Err(Stop::Pictures("the samples' frame counts differ".into()));
                }
                if !quality::good(score, ceilings[i].1) || !scenes::banding_ok(cambi, ceilings[i].2) {
                    good = false;
                    break;
                }
            }
            for i in 0..decs.len() {
                let _ = std::fs::remove_file(self.tmp.join(name(i)));
            }
            at += 2.0 * part;
            Ok(good)
        })
    }

    /// Number, VMAF and banding (NVENC only, else 0) of a sample's pictures (None: the source's own) against those
    /// `dec` sends.
    fn score(&mut self, s: &Source, dec: &[OsString], sample: Option<&str>, frames: u64, span: (f32, f32)) -> Result<(u64, f64, f64), Stop> {
        let (sent, log) = self.compare(s, dec, sample, frames, span)?;
        match std::fs::read_to_string(&log).ok().and_then(|t| quality::parse_score(&t)) {
            Some((n, ..)) if n != sent => Err(Stop::Pictures("the samples' frame counts differ".into())),
            Some((_, _, None)) if self.o.video == VideoCodec::NvencAv1 => Err(Stop::Pictures("no banding score".into())),
            Some((n, v, cambi)) => Ok((n, v, cambi.unwrap_or(0.0))),
            None => Err(Stop::Pictures("no score".into())),
        }
    }

    /// libvmaf over the pictures `dec` sends: how many those were, and the log.
    fn compare(&mut self, s: &Source, dec: &[OsString], sample: Option<&str>, frames: u64, span: (f32, f32)) -> Result<(u64, PathBuf), Stop> {
        const LOG: &str = "score.json";
        let log = self.tmp.join(LOG);
        let _ = std::fs::remove_file(&log);
        let job = Pair {
            dec: dec.to_vec(),
            exe: self.tools.ffmpeg.clone(),
            enc: quality::score_args(sample, s.info.height, s.fps, cores(), self.o.video == VideoCodec::NvencAv1, LOG),
            frames,
        };
        let sent = self.pairs(&[job], 1, span, &some_pictures)?;
        Ok((sent[0], log))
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
        // how each video track is done: (scanned for chunks, why its quality cannot be measured)
        let mut ways: Vec<(bool, Option<&str>)> = Vec::new();
        // in the order the encodes will run
        let mut w: Vec<f32> = Vec::new();
        for &i in &kept {
            match act[i] {
                Act::Video => {
                    let t = &media.tracks[i];
                    let v = t.video.clone().unwrap_or_default();
                    let dur = if t.duration > 0.0 { t.duration } else { media.duration };
                    let whole = chunk::needs_whole_file(o.video, &vo.extra);
                    // a deinterlacer looks at the pictures before the first one, which a chunk does not have
                    let scan = o.video != VideoCodec::NvencAv1
                        && !v.interlaced
                        && !chunk::one_piece(o.video, &vo.extra)
                        && dur > chunk::WORTH
                        && chunk::workers(v.width, v.height, chunk::free_ram()) > 1;
                    let skip = quality::skip_reason(o.video, &encode::effective_color(&v), dur, &vo.extra)
                        .or(whole.then_some("the extra arguments need the whole file"));
                    let mut left = 90.0 / n_video.max(1) as f32;
                    if scan {
                        w.push(left * 0.05);
                        left *= 0.95;
                    }
                    let by_scene = o.video == VideoCodec::NvencAv1 && o.auto_quality && skip.is_none();
                    if by_scene {
                        w.extend([left * 0.01, left * 0.04]);
                        left *= 0.95;
                    }
                    if o.auto_quality && skip.is_none() {
                        let part = left * (60.0 / (60.0 + dur)) as f32;
                        w.push(part);
                        left -= part;
                    }
                    if by_scene {
                        // the first check also measures the source
                        let part = left / (2 * scenes::PASSES + 1) as f32;
                        w.extend([part, part * 2.0]);
                        w.extend([part; 2 * (scenes::PASSES - 1)]);
                    } else {
                        w.push(left);
                    }
                    ways.push((scan, skip));
                }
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
                    let stem = format!("v{vn}");
                    let mut name = format!("{stem}.{}", encode::video_ext(o.video));
                    let (scan, skip) = ways[vn];
                    vn += 1;
                    let dec = encode::decoder_args(&src, t.index, &v, vo.ten_bit, fps);
                    let color = encode::effective_color(&v);
                    let exe = match o.video {
                        VideoCodec::X264 => tl.x264.clone(),
                        VideoCodec::X265 => tl.x265.clone(),
                        VideoCodec::SvtAv1 => tl.svtav1.clone(),
                        _ => tl.nvencc.clone(),
                    };
                    let dur = if t.duration > 0.0 { t.duration } else { media.duration };
                    let source = Source { path: &src, index: t.index, info: &v, ten_bit: vo.ten_bit, fps };
                    let mut vo = vo.clone();
                    let scan = if scan {
                        self.begin("Analysing");
                        Some(self.scan(&source, dur)?)
                    } else {
                        None
                    };
                    let by_scene = o.video == VideoCodec::NvencAv1 && o.auto_quality && skip.is_none();
                    // packets, scene changes, samples, then two for each pass
                    let last_stage = self.stages.idx + 3 + 2 * scenes::PASSES as isize;
                    let mut starts = quality::starts(dur).to_vec();
                    let mut source_bytes = 0;
                    let mut cuts = None;
                    if by_scene {
                        self.begin("Analysing");
                        let r = self.packets(&source, dur);
                        if let Ok((bytes, hard)) = self.measured(r)? {
                            source_bytes = bytes;
                            if !hard.is_empty() {
                                starts = hard;
                            }
                        }
                        self.begin("Analysing");
                        let r = self.cuts(&source, dur);
                        cuts = Some(self.measured(r)?);
                    }
                    let mut scene_cuts = None;
                    if o.auto_quality {
                        let found = match skip {
                            Some(why) => Err(why.to_string()),
                            None => {
                                self.begin("Finding quality");
                                self.find_quality(&source, &vo, &exe, &starts)?
                            }
                        };
                        let scale = quality::scale_name(o.video);
                        match found {
                            Ok(q) => {
                                vo.quality = q;
                                match cuts {
                                    Some(Ok(c)) => scene_cuts = Some(c), // the passes say how it went
                                    Some(Err(why)) => {
                                        self.notes.push(format!("Scene changes not found ({why}); checked in equal parts"));
                                        scene_cuts = Some(Vec::new());
                                    }
                                    None => self.notes.push(format!("Auto quality: {scale} {q}")),
                                }
                            }
                            Err(why) => self.notes.push(format!("Auto quality not used ({why}): {scale} {}", vo.quality)),
                        }
                    }
                    if scene_cuts.is_none() {
                        self.begin("Video");
                    }
                    let mut p = Prog::default();
                    let mut chunked = false;
                    if let Some(scan) = scan {
                        let done = match scan {
                            Ok(sc) => self.chunks(&source, &sc, &vo, &exe, &name)?.map(|()| sc),
                            Err(why) => Err(why),
                        };
                        match done {
                            Ok(sc) => {
                                chunked = true;
                                (p.frames, p.dup, p.drop) = (sc.crc.len() as u64, sc.dup, sc.drop);
                                if sc.damaged && !self.notes.iter().any(|n| n == DAMAGED) {
                                    self.notes.push(DAMAGED.into());
                                }
                            }
                            Err(why) if why.is_empty() => {}
                            Err(why) => {
                                self.notes.push(format!("Encoded in one piece ({why})"));
                                self.stages.restart();
                            }
                        }
                    }
                    if let Some(c) = scene_cuts {
                        let best = self.passes(&source, &vo, &exe, &c, &stem, dur)?;
                        (name, p) = (best.name, best.prog);
                    } else if !chunked {
                        let limits = if o.video == VideoCodec::NvencAv1 {
                            scenes::max_bitrate_args(scenes::max_bitrate(v.width, v.height, &vo.extra))
                        } else {
                            Vec::new()
                        };
                        let enc = encode::encoder_args(o.video, &vo, o.content, &color, fps, &limits, &name);
                        p = self.pipeline((&tl.ffmpeg, dec), (&exe, enc), &name, dur)?;
                    }
                    if by_scene {
                        self.stages.idx = last_stage; // some passes may not have been needed
                        let size = std::fs::metadata(self.tmp.join(&name)).map_or(0, |m| m.len());
                        self.notes.extend(scenes::size_note(size, source_bytes));
                    }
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

fn cores() -> usize {
    std::thread::available_parallelism().map_or(1, |n| n.get())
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
    fn a_stage_that_starts_over_takes_the_bar_back_to_its_start() {
        let mut s = Stages::new(vec![10.0, 80.0, 10.0]);
        s.idx = 1;
        assert!(s.overall(0.9) > 0.8);
        s.restart();
        assert!((s.overall(0.0) - 0.1).abs() < 1e-5);
        assert!((s.overall(0.5) - 0.5).abs() < 1e-5);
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
