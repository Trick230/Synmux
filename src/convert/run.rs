// Running a job: the children (all in one Windows Job Object), the pipes between them, progress, the checks
// that a result is complete, and the final non-overwriting move. No GUI code in here.
use std::collections::VecDeque;
use std::ffi::OsString;
use std::io::{BufReader, BufWriter, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use crate::convert::chunk;
use crate::convert::encode::{self, EncodedVideo, MuxInput, MuxTrack, Program, Source};
use crate::tools::engine::{self, Engine};
use crate::media::files;
use crate::filters::filter;
use crate::media::model::{AudioCodec, AudioPick, Color, Container, Content, Crop, Filters, Job, Kind, Media, Mode, Options, RateMode, Rotate, State, Track, VideoCodec, VideoInfo, VideoOptions, Volume};
use crate::filters::preview::{self, Before, Picture, Request, Shown};
use crate::media::probe::{self, MkAttachment};
use crate::convert::quality;
use crate::convert::scenes;
use crate::media::script::{self, Host};
use crate::tools::{self, Tools};
use crate::tools::updates::{self, NO_SVT};

mod kept;
pub use kept::Kept;

/// Why a job (and a Start) with filters cannot run without the engine.
pub const NO_ENGINE: &str = "The filters need VapourSynth: install it in Settings";
const DOVI_5: &str = "Dolby Vision profile 5 cannot be re-encoded without wrong colours";
const FPS_ASSUMED: &str = "Frame rate unknown, 25 fps assumed";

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

/// Asks Windows to run `child` at full speed: a process without a window may be treated as background work, held
/// to a low clock and the efficiency cores. Windows versions without the setting refuse it, and nothing is lost.
#[cfg(windows)]
fn full_speed(child: &Child) {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::System::Threading::{
        ProcessPowerThrottling, SetProcessInformation, PROCESS_POWER_THROTTLING_CURRENT_VERSION, PROCESS_POWER_THROTTLING_EXECUTION_SPEED,
        PROCESS_POWER_THROTTLING_STATE,
    };
    // the bit in ControlMask and not in StateMask: throttling is off, not left to Windows
    let state = PROCESS_POWER_THROTTLING_STATE {
        Version: PROCESS_POWER_THROTTLING_CURRENT_VERSION,
        ControlMask: PROCESS_POWER_THROTTLING_EXECUTION_SPEED,
        StateMask: 0,
    };
    // SAFETY: the child's own live handle, and a struct of the size given.
    unsafe {
        SetProcessInformation(
            child.as_raw_handle() as _,
            ProcessPowerThrottling,
            &state as *const _ as *const _,
            std::mem::size_of_val(&state) as u32,
        );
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
    pub(crate) fn try_wait(&self, child: &mut Child) -> std::io::Result<Option<ExitStatus>> {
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
    pub(crate) fn kill_wait(&self, child: &mut Child) {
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
    pub(crate) fn spawn(&self, mut cmd: Command, name: &str) -> Result<Child, Fail> {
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
            full_speed(&child);
        }
        #[cfg(not(windows))]
        g.pids.push(child.id());
        Ok(child)
    }
}

#[derive(Debug)]
pub(crate) enum Fail {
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
    /// The filter script's own count arrived, so `frame=` is not looked at.
    own_frames: bool,
    dup: u64,
    drop: u64,
    pct: f32,
    /// The highest peak astats measured, in dB. It prints one each time the sound changes its format.
    peak: Option<f64>,
    warnings: Vec<String>,
}

const TAIL: usize = 40;

const NO_SOUND: &str = "No sound could be read from an audio track; leave that track out";
const NO_AMF: &str = "No AMD graphics card or driver that can encode was found";
const NO_QSV: &str = "No Intel graphics chip or driver that can encode was found";
const BAD_CPU: &str = "does not run on this processor. Delete its folder in tools and install it again.";

struct Proc {
    name: String,
    flavor: Flavor,
    child: Child,
    ctl: Control,
    tail: Arc<Mutex<VecDeque<String>>>,
    prog: Arc<Mutex<Prog>>,
    readers: Vec<JoinHandle<()>>,
    status: Option<ExitStatus>,
    /// The wrapper, when this is the ffmpeg of an .avs.
    hosted: Option<PathBuf>,
    /// What reads a .vpy into this ffmpeg.
    feeder: Option<Box<Proc>>,
    /// When this process ended before its feeder did.
    enough: Option<Instant>,
    /// A feeder that was stopped because its pictures were no longer wanted.
    unwanted: bool,
    /// When VCEEncC or QSVEncC was first seen to have said its closing error.
    closing: Option<Instant>,
    #[cfg(windows)]
    scope: Option<winjob::Job>,
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

fn is_progress_key(k: &str) -> bool {
    matches!(
        k,
        "frame" | "synmux_frame" | "fps" | "bitrate" | "total_size" | "out_time_us" | "out_time_ms" | "out_time" | "dup_frames" | "drop_frames" | "speed" | "progress"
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
                        "frame" if !p.own_frames => p.frames = v.trim().parse().unwrap_or(p.frames),
                        "synmux_frame" => {
                            if let Ok(n) = v.trim().parse() {
                                (p.frames, p.own_frames) = (n, true);
                            }
                        }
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
            if let Some(v) = encode::parse_peak(line) {
                let mut p = lock(prog);
                p.peak = Some(p.peak.map_or(v, |was| was.max(v)));
                return;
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

/// Waits for the readers of a process that has ended. A process it left behind may hold a pipe open: that one
/// is not waited for for ever.
fn join_readers(readers: &mut Vec<JoinHandle<()>>) {
    let until = Instant::now() + Duration::from_secs(2);
    for h in readers.drain(..) {
        while !h.is_finished() && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(10));
        }
        if h.is_finished() {
            let _ = h.join();
        }
    }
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

/// The last line that says what went wrong; ffmpeg's closing lines, which only say that something did, come second.
fn telling<'a>(lines: impl DoubleEndedIterator<Item = &'a str> + Clone) -> Option<&'a str> {
    const KEY: &[&str] = &["error", "fail", "invalid", "cannot", "unable", "not found", "no such", "denied"];
    const CLOSING: &[&str] = &[
        "task finished with error", "terminating thread with error", "error sending frames to consumers", "error while opening encoder",
        "could not open encoder", "nothing was written into output file", "conversion failed!", "finished with error in vceencc",
        "qsvencc.exe finished with error",
    ];
    let has = |l: &str, keys: &[&str]| {
        let s = l.to_lowercase();
        keys.iter().any(|k| s.contains(k))
    };
    let mut told = lines.clone().rev().filter(|l| !has(l, CLOSING));
    told.find(|l| has(l, KEY) || has(l, &["is not supported by"])).or_else(|| lines.rev().find(|l| has(l, KEY)))
}

/// The closing line of a failed VCEEncC or QSVEncC (ffmpeg has one like it: ask only for those two).
fn closing_error(line: &str) -> bool {
    line.to_lowercase().contains("finished with error")
}

/// They can say it and then never exit: true once it has stood for 2 s.
fn hung(seen: &mut Option<Instant>, said: bool) -> bool {
    said && seen.get_or_insert_with(Instant::now).elapsed() >= Duration::from_secs(2)
}

/// Said of a program that ended with STATUS_ILLEGAL_INSTRUCTION.
fn bad_cpu(name: &str, code: Option<i32>) -> Option<String> {
    (code == Some(0xC000_001D_u32 as i32)).then(|| match name {
        "SvtAv1EncApp" => NO_SVT.to_string(),
        _ => format!("{name} {BAD_CPU}"),
    })
}

impl Proc {
    /// The one line worth showing when this child failed.
    fn error_line(&self) -> String {
        if let Some(m) = self.feeder.as_ref().and_then(|f| f.feeding_failed()) {
            return m;
        }
        if let Some(m) = self.no_device() {
            return m;
        }
        let t = lock(&self.tail);
        // the filters' step of an audio track found nothing to work on
        if t.iter().any(|l| l.contains("Cannot initialize a standalone decoder")) {
            return NO_SOUND.into();
        }
        if let Some(w) = &self.hosted {
            let said = t.iter().map(String::as_str).collect::<Vec<_>>().join("\n");
            if let Some(m) = script::error_of(&said, w) {
                return m;
            }
        }
        let line = telling(t.iter().map(String::as_str)).or_else(|| t.back().map(String::as_str)).map(str::to_string).unwrap_or_else(|| match self.status.and_then(|s| s.code()) {
            Some(c) => format!("exit code {c}"),
            None => "stopped".into(),
        });
        let line: String = line.chars().take(240).collect();
        format!("{}: {}", self.name, line)
    }

    /// The plain sentence when an AMF or QSV encoder found no device to run on, or the processor cannot run the
    /// program at all.
    fn no_device(&self) -> Option<String> {
        if let Some(m) = bad_cpu(&self.name, self.code()) {
            return Some(m);
        }
        const AMF: &[&str] = &["DLL amfrt64.dll failed to open", "hardware device context (AMF)", "Failed to load amfrt64.dll.", "Failed to initialize VCE factory"];
        const QSV: &[&str] = &["Error creating a MFX session", "Failed to init session", "failed to initialize session"];
        lock(&self.tail).iter().find_map(|l| {
            if AMF.iter().any(|k| l.contains(k)) {
                Some(NO_AMF)
            } else {
                QSV.iter().any(|k| l.contains(k)).then_some(NO_QSV)
            }
        })
        .map(str::to_string)
    }

    /// The last line it wrote: the filter script's says why it failed.
    fn last_line(&self) -> String {
        match lock(&self.tail).back() {
            Some(l) => l.chars().take(240).collect(),
            None => format!("{}: exit code {}", self.name, self.code().unwrap_or(-1)),
        }
    }

    fn ok(&self) -> bool {
        self.status.is_some_and(|s| s.success()) && self.feeder.as_ref().is_none_or(|f| f.feeding_failed().is_none())
    }

    /// Why a script's pictures stopped; ffmpeg only sees their end. source.py's own last line must say that all were
    /// sent (0) or that ffmpeg had enough of them (1).
    fn feeding_failed(&self) -> Option<String> {
        let said = |line: &str| lock(&self.tail).iter().any(|l| l == line);
        match self.code() {
            _ if self.unwanted => None,
            Some(0) if said("Script: sent") => None,
            Some(1) if said("Script: left") => None,
            Some(2) => Some(self.last_line()),
            Some(c) => Some(format!("Script: crashed with exit code {c}")),
            None => Some("Script: stopped".into()),
        }
    }

    fn code(&self) -> Option<i32> {
        self.status.and_then(|s| s.code())
    }

    fn kill(&mut self) {
        if let Some(f) = &mut self.feeder {
            f.kill();
        }
        self.ctl.kill_wait(&mut self.child);
        self.close_scope();
        join_readers(&mut self.readers);
    }

    /// A kill scope of its own.
    fn supervise(&mut self) -> R<()> {
        #[cfg(windows)]
        {
            let job = winjob::Job::new().and_then(|j| j.assign(&self.child).map(|()| j));
            self.scope = Some(job.map_err(|e| Fail::msg(format!("Cannot supervise {}: {e}", self.name)))?);
        }
        Ok(())
    }

    /// What a script left behind ends with it.
    fn close_scope(&mut self) {
        #[cfg(windows)]
        drop(self.scope.take());
    }

    /// Takes the exit status once there is one.
    fn ended(&mut self) -> R<bool> {
        let fed = match &mut self.feeder {
            Some(f) => f.ended()?,
            None => true,
        };
        if self.status.is_none() {
            let rigaya = self.name.starts_with("VCEEncC") || self.name.starts_with("QSVEncC");
            if rigaya && hung(&mut self.closing, lock(&self.tail).iter().any(|l| closing_error(l))) {
                self.ctl.kill_wait(&mut self.child);
            }
            self.status = self.ctl.try_wait(&mut self.child).map_err(|e| Fail::msg(format!("{}: {e}", self.name)))?;
            if self.status.is_some() {
                self.close_scope();
            }
        }
        // ffmpeg ended without waiting for the pictures' end; the script may be long at the next one
        if let (false, true, Some(f)) = (fed, self.status.is_some(), &mut self.feeder) {
            if self.enough.get_or_insert_with(Instant::now).elapsed() < Duration::from_secs(2) {
                return Ok(false);
            }
            f.kill();
            f.unwanted = true;
            return f.ended();
        }
        Ok(fed && self.status.is_some())
    }

    /// The rest of the output of a child that ended.
    fn join(&mut self) {
        if let Some(f) = &mut self.feeder {
            f.join();
        }
        join_readers(&mut self.readers);
    }

    fn poll(&mut self) -> R<bool> {
        let ended = self.ended()?;
        if ended {
            self.join();
        }
        Ok(ended)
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

// ---------- the filter script between them ----------

/// filter.py's name in the job's temp folder.
const SCRIPT: &str = "filter.py";

/// The user's script's.
const OWN_SCRIPT: &str = "script.vpy";

/// How long a probe may take (a GPU's models may have to be compiled).
const PROBE_LIMIT: Duration = Duration::from_secs(120);

/// The last probe's answer and what it was for: the script's text and path, the engine and the arguments.
type Probed = ((Arc<[u8]>, PathBuf, PathBuf, Vec<String>), String);
static PROBED: Mutex<Option<Probed>> = Mutex::new(None);

fn script_gone(path: &Path) -> String {
    format!("The script is gone: {}", path.file_name().unwrap_or_default().to_string_lossy())
}

/// The text of the user's script, to go with the options (`Filters::script_text`).
pub fn read_script(path: &Path) -> Result<Arc<[u8]>, String> {
    // what it imports may have changed as well: ask it again
    *lock(&PROBED) = None;
    std::fs::read(path).map(Arc::from).map_err(|_| script_gone(path))
}

/// Runs a task of filter.py that takes no pictures to its end: exit code, standard output (through the file
/// `answer`) and the last line of standard error. What it started ends with it.
fn run_task(ctl: &Control, mut cmd: Command, answer: &Path, limit: Duration) -> R<(Option<i32>, String, Option<String>)> {
    let out = std::fs::File::create(answer).map_err(|e| Fail::msg(format!("Filters: {e}")))?;
    cmd.stdin(Stdio::null()).stdout(out).stderr(Stdio::piped());
    let mut child = ctl.spawn(cmd, "Filters")?;
    // a kill scope of its own, inside the job's
    #[cfg(windows)]
    let scope = match winjob::Job::new().and_then(|j| j.assign(&child).map(|()| j)) {
        Ok(j) => j,
        Err(e) => {
            ctl.kill_wait(&mut child);
            return Err(Fail::msg(format!("Cannot supervise Filters: {e}")));
        }
    };
    let tail = Arc::new(Mutex::new(VecDeque::new()));
    let mut readers: Vec<_> = child.stderr.take().map(|e| reader(e, Flavor::Ffmpeg, tail.clone(), Default::default())).into_iter().collect();
    let started = Instant::now();
    let status = loop {
        match ctl.try_wait(&mut child) {
            Ok(Some(s)) => break Ok(s),
            Ok(None) if ctl.cancelled() => break Err(Fail::Cancelled),
            Ok(None) if started.elapsed() >= limit => break Err(Fail::msg(format!("Filters: script: took longer than {} s and was stopped", limit.as_secs()))),
            Ok(None) => std::thread::sleep(Duration::from_millis(30)),
            Err(e) => break Err(Fail::msg(format!("Filters: {e}"))),
        }
    };
    #[cfg(windows)]
    drop(scope);
    if status.is_err() {
        ctl.kill_wait(&mut child);
    }
    join_readers(&mut readers);
    let status = status?;
    if ctl.cancelled() {
        return Err(Fail::Cancelled);
    }
    let said = lock(&tail).back().map(|l| l.chars().take(240).collect());
    Ok((status.code(), std::fs::read_to_string(answer).unwrap_or_default(), said))
}

/// Runs what reads a script to its end, in a kill scope of its own, keeping what it wrote.
pub(crate) fn capture_scoped(ctl: &Control, cmd: Command) -> Result<probe::Captured, String> {
    capture_within(ctl, cmd, Duration::MAX, false)
}

/// `capture_scoped` that stops what has not ended after `limit`; `rigaya`: also what hangs on its closing error.
fn capture_within(ctl: &Control, mut cmd: Command, limit: Duration, rigaya: bool) -> Result<probe::Captured, String> {
    // the end of it: a script that prints for ever must not fill the memory
    fn drain(mut s: impl Read + Send + 'static, closing: Arc<AtomicBool>) -> JoinHandle<String> {
        std::thread::spawn(move || {
            let (mut kept, mut buf) = (Vec::new(), [0u8; 8192]);
            while let Ok(n @ 1..) = s.read(&mut buf) {
                kept.extend_from_slice(&buf[..n]);
                // the line may come in two reads
                if closing_error(&String::from_utf8_lossy(&kept[kept.len().saturating_sub(n + 64)..])) {
                    closing.store(true, Ordering::Relaxed);
                }
                if kept.len() > 2 << 20 {
                    kept.drain(..kept.len() - (1 << 20));
                }
            }
            String::from_utf8_lossy(&kept).into_owned()
        })
    }
    cmd.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
    let cancelled = || "Cancelled".to_string();
    let mut child = match ctl.spawn(cmd, "Script") {
        Ok(c) => c,
        Err(Fail::Cancelled) => return Err(cancelled()),
        Err(Fail::Msg(m)) => return Err(m),
    };
    #[cfg(windows)]
    let scope = match winjob::Job::new().and_then(|j| j.assign(&child).map(|()| j)) {
        Ok(j) => j,
        Err(e) => {
            ctl.kill_wait(&mut child);
            return Err(format!("Cannot supervise the script: {e}"));
        }
    };
    let closing = Arc::new(AtomicBool::new(false));
    let (out, err) = (child.stdout.take().map(|s| drain(s, closing.clone())), child.stderr.take().map(|s| drain(s, closing.clone())));
    let (started, mut seen) = (Instant::now(), None);
    let status = loop {
        match ctl.try_wait(&mut child) {
            Ok(Some(s)) => break Ok(s),
            Ok(None) if ctl.cancelled() => break Err(cancelled()),
            Ok(None) if started.elapsed() >= limit => break Err("took too long".to_string()),
            Ok(None) if rigaya && hung(&mut seen, closing.load(Ordering::Relaxed)) => ctl.kill_wait(&mut child),
            Ok(None) => std::thread::sleep(Duration::from_millis(30)),
            Err(e) => break Err(format!("Script: {e}")),
        }
    };
    #[cfg(windows)]
    drop(scope);
    if status.is_err() {
        ctl.kill_wait(&mut child);
    }
    // the scope closed every copy of the pipes
    let said = |t: Option<JoinHandle<String>>| t.and_then(|t| t.join().ok()).unwrap_or_default();
    let (stdout, stderr) = (said(out), said(err));
    let status = status?;
    if ctl.cancelled() {
        return Err(cancelled());
    }
    Ok(probe::Captured { stdout, stderr, code: status.code().unwrap_or(-1) })
}

/// Writes the rows as a script of the user's own to `path`, which is replaced.
pub fn write_script(tools: &Tools, filters: &Filters, path: &Path) -> Result<(), String> {
    let tools = tools.absolute();
    let tmp = make_tmp(&std::env::temp_dir()).map_err(|e| format!("Cannot make a temporary folder: {e}"))?;
    let res = (|| {
        let engine = Engine::find(&tools).ok_or_else(|| Fail::msg(NO_ENGINE))?;
        std::fs::write(tmp.join(SCRIPT), include_str!("../filters/filter.py")).map_err(|e| Fail::msg(format!("Cannot write the filter script: {e}")))?;
        let mut cmd = engine::engine_command(&engine.dir, &engine.python);
        cmd.arg(tmp.join(SCRIPT)).args(filter::row_args(filters)).arg(format!("write={}", a(path).display()));
        match run_task(&Control::new(), cmd, &tmp.join("answer.txt"), PROBE_LIMIT)? {
            (Some(0), ..) => Ok(()),
            (code, _, said) => Err(Fail::Msg(said.unwrap_or_else(|| format!("Filters: exit code {}", code.unwrap_or(-1))))),
        }
    })();
    remove_tmp(&tmp);
    res.map_err(|e| match e {
        Fail::Cancelled => "Cancelled".into(),
        Fail::Msg(m) => m,
    })
}

/// The whole of the current stage.
const WHOLE: (f32, f32) = (0.0, 1.0);

struct Script<'a> {
    engine: &'a Engine,
    args: Vec<String>,
    /// The source's frame rate and the filtered one.
    rates: ((u32, u32), (u32, u32)),
    /// The source picture filter.py is told the input starts at (`start=`).
    start: u64,
}

/// How many pictures at `to` fps last as long as `frames` at `from` fps, rounded up.
fn converted(frames: u64, from: (u32, u32), to: (u32, u32)) -> u64 {
    (frames as u128 * to.0 as u128 * from.1 as u128).div_ceil(to.1 as u128 * from.0 as u128) as u64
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
    /// The part of the current stage that a tool's own progress covers.
    span: (f32, f32),
    /// The source is a script: what reads it.
    host: Option<Host>,
    /// What encodes the current video track, for AMD and Intel.
    program: Program,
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
        let v = self.stages.overall(self.span.0 + self.span.1 * frac.clamp(0.0, 1.0));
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
        // the one place a script's source is put in place
        let host = self.host.as_ref().filter(|h| exe == self.tools.ffmpeg && h.reads(args));
        let Some(h) = host else {
            let mut cmd = tools::command(exe);
            cmd.args(args).current_dir(&self.tmp);
            return self.launch(name, cmd, flavor, stdin, stdout);
        };
        if let Some((args, feeder)) = h.feed(args) {
            let (r, w) = make_pipe().map_err(|e| Fail::msg(format!("Cannot make a pipe: {e}")))?;
            let mut cmd = tools::command(exe);
            cmd.args(args).current_dir(&self.tmp);
            let mut p = self.launch(name, cmd, flavor, r, stdout)?;
            let mut f = self.launch("Script", feeder, Flavor::Plain, Stdio::null(), Some(w))?;
            f.supervise()?;
            p.feeder = Some(Box::new(f));
            return Ok(p);
        }
        let mut cmd = h.command(args);
        cmd.current_dir(&self.tmp);
        let mut p = self.launch(name, cmd, flavor, stdin, stdout)?;
        p.hosted = h.wrapper().map(Path::to_path_buf);
        p.supervise()?;
        Ok(p)
    }

    fn launch(&self, name: &str, mut cmd: Command, flavor: Flavor, stdin: Stdio, stdout: Option<Stdio>) -> R<Proc> {
        self.check()?;
        cmd.stdin(stdin).stderr(Stdio::piped());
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
        Ok(Proc {
            name: name.to_string(),
            flavor,
            child,
            ctl: self.ctl.clone(),
            tail,
            prog,
            readers,
            status: None,
            hosted: None,
            feeder: None,
            enough: None,
            unwanted: false,
            closing: None,
            #[cfg(windows)]
            scope: None,
        })
    }

    /// Waits for every process, reporting progress from `procs[main]`; `dur` is the length (s) the
    /// decoder's time is measured against.
    fn wait(&mut self, procs: &mut [&mut Proc], main: usize, dur: f64) -> R<()> {
        loop {
            let mut all = true;
            for p in procs.iter_mut() {
                match p.ended() {
                    Ok(e) => all &= e,
                    Err(e) => {
                        p.kill();
                        return Err(e);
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
            p.join();
        }
        self.check()
    }

    /// Decoder into encoder, through the filter script when there is one. Returns the decoder's final numbers,
    /// with the script's picture count.
    fn pipeline(&mut self, dec: (&Path, Vec<OsString>), mid: Option<&Script>, enc: (&Path, Vec<OsString>), out: &str, dur: f64) -> R<Prog> {
        let pipe = || make_pipe().map_err(|e| Fail::msg(format!("Cannot make a pipe: {e}")));
        let (mut r, w) = pipe()?;
        // the script's end of the decoder's pipe and its own pipe into the encoder
        let mut ends = None;
        if mid.is_some() {
            let (r2, w2) = pipe()?;
            ends = Some((std::mem::replace(&mut r, r2), w2));
        }
        let mut encp = self.start(&exe_name(enc.0), enc.0, &enc.1, Flavor::Plain, r, None)?;
        // an early return drops what was started, which kills it
        let mut midp = match (mid, ends) {
            (Some(m), Some((input, output))) => {
                let mut cmd = engine::engine_command(&m.engine.dir, &m.engine.python);
                cmd.arg(self.tmp.join(SCRIPT)).args(&m.args);
                if !m.engine.gpu && !m.engine.vulkan.is_empty() {
                    cmd.arg(format!("vulkan={}", m.engine.vulkan));
                }
                Some(self.launch("Filters", cmd, Flavor::Ffmpeg, input, Some(output))?)
            }
            _ => None,
        };
        // a kill scope of its own, as a task has: what the script leaves behind ends with this pipeline
        #[cfg(windows)]
        let _scope = match &midp {
            Some(p) => Some(winjob::Job::new().and_then(|j| j.assign(&p.child).map(|()| j)).map_err(|e| Fail::msg(format!("Cannot supervise Filters: {e}")))?),
            None => None,
        };
        let mut decp = match self.start("ffmpeg", dec.0, &dec.1, Flavor::Ffmpeg, Stdio::null(), Some(w)) {
            Ok(p) => p,
            Err(e) => {
                encp.kill();
                return Err(e);
            }
        };
        let mut procs = vec![&mut decp, &mut encp];
        procs.extend(midp.as_mut());
        let res = self.wait(&mut procs, 0, dur);
        if let Err(e) = res {
            decp.kill();
            encp.kill();
            if let Some(p) = &mut midp {
                p.kill();
            }
            return Err(e);
        }
        // the script failed or crashed; 1 (the encoder left) and 3 (bad input) are judged after the others
        if let Some(p) = midp.as_ref().filter(|p| !matches!(p.code(), Some(0 | 1 | 3))) {
            return Err(Fail::msg(match p.code() {
                Some(2) => p.last_line(),
                Some(c) => format!("{}: crashed with exit code {c}", p.name),
                None => format!("{}: stopped", p.name),
            }));
        }
        // a decoder that never produced a picture is the root cause; the encoder then only lacked input
        let produced = {
            let g = lock(&decp.prog);
            g.frames > 0 || g.out_us > 0
        };
        if !decp.ok() && !produced && encp.no_device().is_none() {
            return Err(Fail::msg(decp.error_line()));
        }
        if !encp.ok() {
            // no picture for the script is none for the encoder, which fails for that
            let empty = midp.as_ref().filter(|p| decp.ok() && p.code() == Some(3));
            return Err(Fail::msg(empty.map_or_else(|| encp.error_line(), |p| p.last_line())));
        }
        if !decp.ok() {
            return Err(Fail::msg(decp.error_line()));
        }
        if let Some(p) = midp.as_ref().filter(|p| !p.ok()) {
            return Err(Fail::msg(match p.code() {
                Some(3) => p.last_line(),
                _ => format!("{}: stopped before the end (exit code 1)", p.name),
            }));
        }
        self.check_written(out, &encp.name)?;
        let g = lock(&decp.prog);
        let mut frames = g.frames;
        if let (Some(m), Some(p)) = (mid, &midp) {
            frames = lock(&p.prog).frames;
            let expected = converted(m.start + g.frames, m.rates.0, m.rates.1) - converted(m.start, m.rates.0, m.rates.1);
            if frames != expected {
                return Err(Fail::msg(format!("The filters lost pictures ({frames} of {expected})")));
            }
        }
        self.note_damage(&decp, g.out_us, dur);
        Ok(Prog { out_us: g.out_us, fps: g.fps, frames, own_frames: false, dup: g.dup, drop: g.drop, pct: g.pct, peak: None, warnings: Vec::new() })
    }

    fn check_written(&self, out: &str, writer: &str) -> R<()> {
        let size = std::fs::metadata(self.tmp.join(out)).map(|m| m.len()).unwrap_or(0);
        if size == 0 {
            return Err(Fail::msg(format!("{writer} wrote nothing")));
        }
        Ok(())
    }

    /// Notes a source that ended short of `dur` or that its decoder complained about.
    fn note_damage(&mut self, dec: &Proc, out_us: i64, dur: f64) {
        let short = dur > 0.0 && (dur - out_us as f64 / 1e6) > 1.0;
        let n = DAMAGED.to_string();
        // the ffmpeg of an .avs also carries what the script prints
        // the FLAC encoder warns about layouts that the MKV keeps
        let said = dec.hosted.is_none() && lock(&dec.tail).iter().any(|l| !l.contains("Channel layout not supported by Flac"));
        if (short || said) && !self.notes.contains(&n) {
            self.notes.push(n);
        }
    }

    /// The gain Normalize needs for what comes out of `af`; None when there is nothing to change.
    fn measure_gain(&mut self, src: &Path, index: u32, af: &str, dur: f64) -> R<Option<f64>> {
        let ff = self.tools.ffmpeg.clone();
        let p = self.run_tool("ffmpeg", &ff, &encode::peak_args(src, index, af), Flavor::Ffmpeg, dur)?;
        if !p.ok() {
            return Err(Fail::msg(p.error_line()));
        }
        let peak = lock(&p.prog).peak;
        let peak = peak.ok_or_else(|| Fail::msg("Cannot measure the audio level"))?;
        Ok(encode::normalize_gain(peak))
    }

    /// The borders of the picture, judged by places all over the track.
    fn detect_crop(&mut self, s: &Source, dur: f64) -> R<Option<[u32; 4]>> {
        const PLACES: usize = 9;
        let ff = self.tools.ffmpeg.clone();
        let mut found = Vec::new();
        for i in 0..PLACES {
            let file = format!("crop{i}.txt");
            let at = dur * (0.08 + 0.84 * i as f64 / (PLACES - 1) as f64);
            self.span = (i as f32 / PLACES as f32, 1.0 / PLACES as f32);
            let p = self.run_tool("ffmpeg", &ff, &s.crop_args(at, &file), Flavor::Ffmpeg, 0.0);
            self.span = WHOLE;
            let path = self.tmp.join(&file);
            if p?.ok() {
                found.extend(std::fs::read_to_string(&path).ok().and_then(|t| filter::parse_crop(&t)));
            }
            let _ = std::fs::remove_file(&path);
        }
        Ok(filter::merge_crop(&found, s.info.width & !1, s.info.height & !1))
    }

    /// Auto quality on a filtered track: every sample goes through the filters once, into a lossless file that the
    /// search then reads like a source.
    fn find_filtered_quality(&mut self, s: &Source, script: &Script, plan: &filter::Plan, vo: &VideoOptions, exe: &Path, starts: &[f64]) -> R<Result<i32, String>> {
        let ff = self.tools.ffmpeg.clone();
        let name = |i: usize| format!("f{i}.mkv");
        let (from, to) = script.rates;
        let frames = quality::sample_frames(plan.fps.0 as f64 / plan.fps.1 as f64);
        // as many source pictures as give that many filtered ones
        let sources = converted(frames, to, from);
        let notes = self.notes.len();
        let mut made = Ok(());
        for (i, t) in starts.iter().enumerate() {
            self.span = (i as f32 / starts.len() as f32, 1.0 / starts.len() as f32);
            let (mut seek, mut args, mut start) = (Some(*t), script.args.clone(), 0);
            if self.o.filters.script.is_some() {
                // filter.py is told which picture the sample starts at, one that starts a group of the rate change
                let rate = from.0 as f64 / from.1 as f64;
                let group = filter::reduced(to.0 as u64 * from.1 as u64, to.1 as u64 * from.0 as u64).1 as u64;
                let first = (t * rate).round() as u64 / group * group;
                seek = chunk::seek_to(first, 0.0, rate);
                args.push(format!("start={first}"));
                start = first;
            }
            let dec = s.sample_args(seek, sources);
            let dur = sources as f64 * from.1 as f64 / from.0 as f64;
            let script = Script { engine: script.engine, args, rates: script.rates, start };
            made = self.pipeline((&ff, dec), Some(&script), (&ff, encode::ffv1_args(&name(i))), &name(i), dur).map(|_| ());
            if made.is_err() {
                break;
            }
        }
        self.span = WHOLE;
        self.notes.truncate(notes); // the whole encode judges the source
        self.begin("Finding quality");
        let found = match made {
            Ok(()) => {
                let files: Vec<PathBuf> = (0..starts.len()).map(|i| self.tmp.join(name(i))).collect();
                let sample = |i: usize| Source { path: &files[i], index: 0, info: &plan.info, ten_bit: s.ten_bit, fps: plan.fps };
                let decs = (0..files.len()).map(|i| sample(i).sample_args(None, frames)).collect();
                let r = self.search_quality(&sample(0), decs, vo, exe);
                self.measured(r)
            }
            Err(e) => self.measured(Err(Stop::Fail(e))),
        };
        for i in 0..starts.len() {
            let _ = std::fs::remove_file(self.tmp.join(name(i)));
        }
        found
    }

    /// Auto quality on a script: seeking in one runs it again, so every sample is read once into a lossless file that
    /// the search then reads like a source.
    fn find_script_quality(&mut self, s: &Source, vo: &VideoOptions, exe: &Path, starts: &[f64]) -> R<Result<i32, String>> {
        let ff = self.tools.ffmpeg.clone();
        let name = |i: usize| format!("f{i}.mkv");
        let frames = quality::sample_frames(s.fps.0 as f64 / s.fps.1 as f64);
        let notes = self.notes.len();
        let mut made = Ok(());
        for (i, t) in starts.iter().enumerate() {
            self.span = (i as f32 / starts.len() as f32, 1.0 / starts.len() as f32);
            let dur = frames as f64 * s.fps.1 as f64 / s.fps.0 as f64;
            made = self.pipeline((&ff, s.sample_args(Some(*t), frames)), None, (&ff, encode::ffv1_args(&name(i))), &name(i), dur).map(|_| ());
            if made.is_err() {
                break;
            }
        }
        self.span = WHOLE;
        self.notes.truncate(notes); // the whole encode judges the source
        self.begin("Finding quality");
        let found = match made {
            Ok(()) => {
                // what the sample holds needs no filters
                let info = VideoInfo {
                    width: s.info.width & !1,
                    height: s.info.height & !1,
                    interlaced: false,
                    bwdif: false,
                    unmark: false,
                    turn: Rotate::Off, // the sample is already turned
                    color: encode::effective_color(s.info),
                    ..s.info.clone()
                };
                let files: Vec<PathBuf> = (0..starts.len()).map(|i| self.tmp.join(name(i))).collect();
                let sample = |i: usize| Source { path: &files[i], index: 0, info: &info, ten_bit: s.ten_bit, fps: s.fps };
                let decs = (0..files.len()).map(|i| sample(i).sample_args(None, frames)).collect();
                let r = self.search_quality(&sample(0), decs, vo, exe);
                self.measured(r)
            }
            Err(e) => self.measured(Err(Stop::Fail(e))),
        };
        for i in 0..starts.len() {
            let _ = std::fs::remove_file(self.tmp.join(name(i)));
        }
        found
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
                    return Err(if dec_over && !x.dec.ok() && !produced && x.enc.no_device().is_none() {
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
                enc: encode::encoder_args(codec, self.program, vo, self.o.content, &color, s.fps, &share, &name(k)),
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
            // no other quality would do either: the file fails now
            Err(Stop::Encoder(m)) if m == NO_AMF || m == NO_QSV || m == NO_SVT || m.ends_with(BAD_CPU) => Err(Fail::Msg(m)),
            Err(Stop::Fail(Fail::Msg(m)) | Stop::Encoder(m) | Stop::Pictures(m)) => {
                self.check()?;
                Ok(Err(m))
            }
        }
    }

    /// The bytes of the track's packets, the seconds they cover and where the samples for its quality start (empty: no idea).
    fn packets(&mut self, s: &Source, dur: f64) -> Result<(u64, Option<f64>, Vec<f64>), Stop> {
        const LIST: &str = "packets.crc";
        if self.host.is_some() {
            // only copying them would run the whole script
            return Err(Stop::Pictures("a script has no packets".into()));
        }
        let ff = self.tools.ffmpeg.clone();
        let p = self.run_tool("ffmpeg", &ff, &s.packet_args(LIST), Flavor::Ffmpeg, dur)?;
        let list = self.tmp.join(LIST);
        let found = std::fs::File::open(&list).ok().and_then(|f| scenes::parse_packets(BufReader::new(f)));
        let _ = std::fs::remove_file(&list);
        match found {
            Some(v) if p.ok() => Ok((v.iter().map(|x| x.1).sum(), scenes::packet_span(&v), scenes::samples(&v, dur))),
            _ => Err(Stop::Pictures("the packets cannot be read".into())),
        }
    }

    /// The quality number to use, or why it could not be found.
    fn find_quality(&mut self, s: &Source, vo: &VideoOptions, exe: &Path, starts: &[f64]) -> R<Result<i32, String>> {
        let frames = quality::sample_frames(s.fps.0 as f64 / s.fps.1 as f64);
        let decs = starts.iter().map(|t| s.sample_args(Some(*t), frames)).collect();
        let r = self.search_quality(s, decs, vo, exe);
        self.measured(r)
    }

    /// `decs`: each sample's decoder arguments; `s` says what their pictures are.
    fn search_quality(&mut self, s: &Source, decs: Vec<Vec<OsString>>, vo: &VideoOptions, exe: &Path) -> Result<i32, Stop> {
        let codec = self.o.video;
        let frames = quality::sample_frames(s.fps.0 as f64 / s.fps.1 as f64);
        let workers = if codec.hardware() { 1 } else { chunk::workers(s.info.width, s.info.height, chunk::free_ram()) };
        let share = if codec.nvenc() {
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
                    enc: encode::encoder_args(codec, self.program, &vo, self.o.content, &color, s.fps, &share, &name(i)),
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

    /// Number, VMAF and banding (hardware encoders only, else 0) of a sample's pictures (None: the source's own) against those
    /// `dec` sends.
    fn score(&mut self, s: &Source, dec: &[OsString], sample: Option<&str>, frames: u64, span: (f32, f32)) -> Result<(u64, f64, f64), Stop> {
        let (sent, log) = self.compare(s, dec, sample, frames, span)?;
        match std::fs::read_to_string(&log).ok().and_then(|t| quality::parse_score(&t)) {
            Some((n, ..)) if n != sent => Err(Stop::Pictures("the samples' frame counts differ".into())),
            Some((_, _, None)) if self.o.video.hardware() => Err(Stop::Pictures("no banding score".into())),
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
            enc: quality::score_args(sample, (s.info.width, s.info.height), s.fps, cores(), self.o.video.hardware(), LOG),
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
        // ffmpeg cannot carry every chapter and cover of a non-Matroska source, so what its group will not
        // bring comes from a side file; chapters stay with remuxed tracks, to share their timeline
        let absent = !order.contains(&None);
        let remuxed = !absent && (force_mkv || copied.iter().any(|&i| media.tracks[i].file.is_none() && media.tracks[i].mkv_id.is_none()));
        let side_chapters = !media.matroska && want_chapters && absent;
        let side_attach = !media.matroska && want_attach && (absent || remuxed);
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
            if primary && want_attach && media.matroska {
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
            // an .avs may leave its ffmpeg in another folder
            args.push(if self.host.is_some() { self.tmp.join(&name).into_os_string() } else { os(&name) });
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
            let attachments = if primary && want_attach && media.matroska {
                probe::mkv_info(&self.tools, &a(&rm)).map(|m| m.attachments).unwrap_or_default()
            } else {
                Vec::new()
            };
            out.push(Group { path: a(&rm), primary, matroska: true, start: re.start, chapters: primary && want_chapters && re.chapters > 0, tids, attachments });
        }
        if side_chapters || side_attach {
            // mkvmerge may read the file and still list none of its tracks
            let readable = primary_readable || probe::mkv_info(&self.tools, &a(&media.path)).is_some();
            out.extend(self.side_group(side_chapters, side_attach, readable)?);
        }
        Ok(out)
    }

    /// The source's chapters and attachments in a Matroska file of their own, with no track to use.
    fn side_group(&mut self, chapters: bool, attach: bool, readable: bool) -> R<Option<Group>> {
        let src = a(&self.job.media.path);
        let side = a(&self.tmp.join("side.mkv"));
        if readable {
            let mut args: Vec<OsString> =
                ["--gui-mode", "--ui-language", "en", "-o", "side.mkv", "--no-audio", "--no-video", "--no-subtitles", "--no-buttons", "--no-track-tags", "--no-global-tags"]
                    .iter()
                    .map(|s| os(s))
                    .collect();
            if !chapters {
                args.push(os("--no-chapters"));
            }
            if !attach {
                args.push(os("--no-attachments"));
            }
            let mut input = os("=");
            input.push(&src);
            args.push(input);
            self.begin_hold("Muxing");
            let mm = self.tools.mkvmerge.clone();
            let p = self.run_tool("mkvmerge", &mm, &args, Flavor::Mkv, 0.0)?;
            if !matches!(p.code(), Some(0) | Some(1)) {
                return Err(Fail::msg(p.error_line()));
            }
        } else {
            if attach {
                self.notes.push("Attachments left out (they cannot be read from this file)".into());
            }
            if !chapters {
                return Ok(None);
            }
            // a moment of silence, because ffmpeg writes no file without a stream
            let mut args: Vec<OsString> =
                ["-hide_banner", "-loglevel", "error", "-nostdin", "-progress", "pipe:2", "-nostats", "-i"].iter().map(|s| os(s)).collect();
            args.push(src.into_os_string());
            args.extend(["-f", "lavfi", "-t", "0.1", "-i", "anullsrc", "-map", "1:a", "-map_chapters", "0", "-c", "copy", "side.mkv"].iter().map(|s| os(s)));
            self.begin_hold("Muxing");
            let ff = self.tools.ffmpeg.clone();
            let p = self.run_tool("ffmpeg", &ff, &args, Flavor::Ffmpeg, 0.0)?;
            if !p.ok() {
                return Err(Fail::msg(p.error_line()));
            }
        }
        let info = probe::mkv_info(&self.tools, &side).ok_or_else(|| Fail::msg("Cannot read the chapters and attachments"))?;
        let attachments = if attach { info.attachments } else { Vec::new() };
        Ok(Some(Group { path: side, primary: true, matroska: false, start: 0.0, chapters: chapters && info.chapters > 0, tids: Vec::new(), attachments }))
    }

    /// The installed engine, with the filter script written for it, and the user's own.
    fn load_engine(&self, f: &Filters) -> R<Engine> {
        let engine = Engine::find(&self.tools).ok_or_else(|| Fail::msg(NO_ENGINE))?;
        std::fs::write(self.tmp.join(SCRIPT), include_str!("../filters/filter.py")).map_err(|e| Fail::msg(format!("Cannot write the filter script: {e}")))?;
        if let Some(path) = &f.script {
            let text = f.script_text.as_deref().ok_or_else(|| Fail::msg(script_gone(path)))?;
            std::fs::write(self.tmp.join(OWN_SCRIPT), text).map_err(|e| Fail::msg(format!("Cannot write the filter script: {e}")))?;
        }
        Ok(engine)
    }

    /// What the filters make of a track. With a script, filter.py is asked first, without any picture.
    fn plan(&mut self, e: &Engine, v: &VideoInfo, fps: (u32, u32), f: &Filters, crop: Option<[u32; 4]>, ten_bit: bool) -> R<filter::Plan> {
        let Some(path) = &f.script else { return Ok(filter::plan(v, fps, f, crop, e.gpu, None, &mut self.notes)?) };
        let mut args = filter::plan(v, fps, f, crop, e.gpu, None, &mut Vec::new())?.args;
        args.push(format!("probe={}x{}@{}:{}:{}", v.width & !1, v.height & !1, fps.0, fps.1, if ten_bit { 10 } else { 8 }));
        let answer = self.probe(e, f.script_text.clone().unwrap_or_default(), path, args)?;
        let mut plan = filter::plan(v, fps, f, crop, e.gpu, Some(&answer), &mut self.notes)?;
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

    // ----- preview -----

    /// `Ok(Err(..))`: the picture before the filters failed, and the other one was stopped for that.
    fn preview(&mut self, req: &Request, kept: &Kept, before: &(dyn Fn(Before) + Sync)) -> R<Result<Shown, String>> {
        let path = a(&req.path);
        let v = &req.video;
        if v.dovi_profile == Some(5) {
            return Err(Fail::msg(DOVI_5));
        }
        if v.fps.is_none() {
            self.notes.push(FPS_ASSUMED.into());
        }
        let fps = v.fps.unwrap_or((25, 1));
        let rate = fps.0 as f64 / fps.1 as f64;
        if req.duration > 0.0 && req.frame >= preview::frames(req.duration, rate) {
            return Err(Fail::msg(preview::NO_PICTURE));
        }
        let engine = if req.filters.needs_engine() { Some(self.load_engine(&req.filters)?) } else { None };
        let seen = filter::decoded(v, &req.filters);
        let source = Source { path: &path, index: req.index, info: &seen, ten_bit: req.ten_bit, fps };
        let planned = |r: &mut Runner| -> R<(Option<filter::Plan>, Option<Option<[u32; 4]>>)> {
            let mut crop = req.crop;
            let Some(e) = &engine else { return Ok((None, crop)) };
            let mut found = None;
            if req.filters.crop == Crop::Auto {
                if crop.is_none() {
                    if req.duration > 0.0 {
                        crop = Some(r.detect_crop(&source, req.duration)?);
                    } else {
                        r.notes.push("Automatic crop skipped: the length is unknown".into());
                    }
                }
                found = crop.flatten();
            }
            Ok((Some(r.plan(e, v, fps, &req.filters, found, req.ten_bit)?), crop))
        };
        let ratio_of = |p: &filter::Plan| filter::reduced(p.fps.0 as u64 * fps.1 as u64, p.fps.1 as u64 * fps.0 as u64);
        // only a script's rate waits for the crop to be found
        let mut ready = None;
        let ratio = match &engine {
            Some(_) if req.filters.script.is_some() => ready.insert(planned(self)?).0.as_ref().map_or((1, 1), ratio_of),
            Some(e) => filter::plan(v, fps, &req.filters, None, e.gpu, None, &mut Vec::new()).map_or((1, 1), |p| ratio_of(&p)),
            None => (1, 1),
        };
        let matrix = preview::matrix(v);
        let turned = filter::turned(v, req.filters.rotate);
        let even = (turned.width & !1, turned.height & !1);
        let (first, count, offset) = preview::window(req.frame, ratio);

        let make_before = |r: &mut Runner| -> R<()> {
            if !req.before {
                return Ok(());
            }
            let info = VideoInfo { bwdif: false, ..turned.clone() };
            let untouched = Source { path: &path, index: req.index, info: &info, ten_bit: req.ten_bit, fps };
            // from the same seek as "after": another one can land on another source picture (late or VFR video)
            let (count, at) = (req.frame - first + 1, req.frame - first);
            let dec = untouched.sample_args(chunk::seek_to(first, 0.0, rate), count);
            let picture = r.picture(dec, None, (at, matrix), "before.raw", even, count as f64 / rate)?;
            before(Before { picture, dar: turned.dar });
            Ok(())
        };
        let make_after = |r: &mut Runner| -> R<Shown> {
            let (plan, crop) = match ready {
                Some(p) => p,
                None => planned(r)?,
            };
            // what the pipeline notes about a short window says nothing about the source
            let notes = r.notes.clone();
            let decoded = Source { info: plan.as_ref().map_or(&seen, |p| &p.decoded), ..source };
            let dec = decoded.sample_args(chunk::seek_to(first, 0.0, rate), count);
            let mut script = engine.as_ref().zip(plan.as_ref()).map(|(e, p)| Script { engine: e, args: p.args.clone(), rates: (fps, p.fps), start: 0 });
            if let Some(s) = script.as_mut().filter(|_| req.filters.script.is_some()) {
                s.args.push(format!("start={first}"));
                s.start = first;
            }
            let size = plan.as_ref().map_or(even, |p| (p.info.width, p.info.height));
            let mut after = None;
            if let Some(s) = script.as_ref().filter(|_| req.filters.script.is_none() && r.host.is_none()) {
                after = kept.picture(r, &dec, s, (offset, matrix), size)?;
            }
            let after = match after {
                Some(p) => p,
                None => r.picture(dec, script.as_ref(), (offset, matrix), "after.raw", size, count as f64 / rate)?,
            };
            Ok(Shown { after, kept: plan.as_ref().map_or([0; 4], |p| p.kept), crop, notes })
        };

        // a script as the source is read once at a time
        if self.host.is_some() {
            // nor does what it notes here say anything about the source
            let notes = self.notes.clone();
            make_before(self)?;
            self.notes = notes;
            return make_after(self).map(Ok);
        }
        let (tools, job, o, ctl, tmp) = (self.tools.clone(), self.job, self.o, self.ctl, self.tmp.clone());
        std::thread::scope(|s| {
            let other = s.spawn(move || {
                let mut report = |_: String, _: f32, _: f32| {};
                let mut r = Runner { tools, job, o, ctl, report: &mut report, tmp, notes: Vec::new(), stages: Stages::new(vec![1.0]), span: WHOLE, host: None, program: Program::Ffmpeg };
                match make_before(&mut r) {
                    // without it the other one is no use
                    Err(Fail::Msg(m)) if !ctl.cancelled() => {
                        ctl.cancel();
                        Some(m)
                    }
                    _ => None,
                }
            });
            let after = make_after(self);
            match other.join() {
                Ok(None) => after.map(Ok),
                Ok(Some(m)) => Ok(Err(m)),
                Err(_) => Err(Fail::msg("Internal error")),
            }
        })
    }

    /// Picture `offset` of what comes out of the pipeline, in BGRA.
    fn picture(
        &mut self,
        dec: Vec<OsString>,
        script: Option<&Script>,
        (offset, matrix): (u64, u8),
        out: &str,
        size: (u32, u32),
        dur: f64,
    ) -> R<Picture> {
        let ff = self.tools.ffmpeg.clone();
        if let Err(e) = self.pipeline((&ff, dec), script, (&ff, preview::bgra_args(offset, matrix, out)), out, dur) {
            return Err(match e {
                // the position lies past the last picture: nothing was selected
                Fail::Msg(m) if m.ends_with(" wrote nothing") || m.ends_with("no picture arrived") => Fail::msg(preview::NO_PICTURE),
                e => e,
            });
        }
        self.written(out, size)
    }

    fn written(&self, out: &str, (width, height): (u32, u32)) -> R<Picture> {
        let none = || Fail::msg(preview::NO_PICTURE);
        let bgra = std::fs::read(self.tmp.join(out)).map_err(|_| none())?;
        if bgra.len() as u64 != width as u64 * height as u64 * 4 {
            return Err(none());
        }
        Ok(Picture { width, height, bgra })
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
        let mut vo = o.vo().clone();
        vo.ten_bit &= o.video.ten_bit_ok();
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
                Kind::Audio if encode::audio_reencodes(&t.codec, t.channels, o.audio_for(t).codec, o.stereo, o.volume) => Act::Audio,
                // a FLAC of another depth than the one asked for
                Kind::Audio if matches!((o.audio_for(t).bits, t.bits16), (16, false) | (24, true)) => Act::Audio,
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
                c if c.ffmpeg_hw() => {
                    let rigaya = rigaya_exe(&tl, c);
                    match program_choice(&vo.extra, rigaya.exists()) {
                        Choice::Missing => {
                            let name = if rigaya == &tl.vceencc { "VCEEncC" } else { "QSVEncC" };
                            return Err(Fail::msg(format!("{name} not found")));
                        }
                        Choice::Rigaya => rigaya,
                        Choice::Ffmpeg | Choice::Trial => &tl.ffmpeg,
                    }
                }
                _ => &tl.nvencc,
            };
            if !exe.exists() {
                if o.video == VideoCodec::SvtAv1 && updates::cpu() != updates::Cpu::Avx2 {
                    return Err(Fail::msg(NO_SVT));
                }
                return Err(Fail::msg(format!("{} not found", exe.file_name().unwrap_or_default().to_string_lossy())));
            }
            for &i in &kept {
                if act[i] == Act::Video {
                    match media.tracks[i].video.as_ref().and_then(|v| v.dovi_profile) {
                        Some(5) => return Err(Fail::msg(DOVI_5)),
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
            for codec in [AudioCodec::Opus, AudioCodec::Aac] {
                if !kept.iter().any(|&i| act[i] == Act::Audio && o.audio_for(&media.tracks[i]).codec == codec) {
                    continue;
                }
                let exe = if codec == AudioCodec::Opus { &tl.opusenc } else { &tl.qaac };
                if !exe.exists() {
                    return Err(Fail::msg(format!("{} not found", exe.file_name().unwrap_or_default().to_string_lossy())));
                }
            }
            for &i in &kept {
                if act[i] == Act::Audio && encode::layout_for(encode::out_channels(media.tracks[i].channels, o.stereo)).is_none() {
                    return Err(Fail::msg("Audio with more than 8 channels cannot be re-encoded; set Channels to Stereo"));
                }
            }
        }

        // held for the whole job: its folder cannot be removed meanwhile
        let engine = if o.filters.needs_engine() && act.contains(&Act::Video) { Some(self.load_engine(&o.filters)?) } else { None };

        // stage weights: video 90, each audio 3 (and 1 to measure it), the remux steps 1, muxing 3, MP4 2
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
                    // every worker would load a script again
                    let scan = engine.is_none()
                        && self.host.is_none()
                        && !o.video.hardware()
                        && !v.interlaced
                        && !filter::decoded(&v, &o.filters).bwdif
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
                    if engine.is_some() && o.filters.crop == Crop::Auto {
                        w.push(left * 0.02);
                        left *= 0.98;
                    }
                    let capped = o.video.nvenc() && o.auto_quality && !quality::own_rate(o.video, &vo.extra);
                    if capped {
                        w.push(left * 0.01);
                        left *= 0.99;
                    }
                    if o.auto_quality && skip.is_none() {
                        let part = left * (60.0 / (60.0 + dur)) as f32;
                        if engine.is_some() || self.host.is_some() {
                            // the samples are filtered first (a script's: read first)
                            w.push(part * 0.3);
                            w.push(part * 0.7);
                        } else {
                            w.push(part);
                        }
                        left -= part;
                    }
                    w.push(left);
                    ways.push((scan, skip));
                }
                Act::Audio => {
                    if o.volume == Volume::Normalize {
                        w.push(1.0);
                    }
                    w.push(3.0);
                }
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
        let mut filtered: Vec<(usize, VideoInfo)> = Vec::new(); // what came out of the filters, by track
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
                        self.notes.push(FPS_ASSUMED.into());
                    }
                    let name = format!("v{vn}.{}", encode::video_ext(o.video));
                    let (scan, skip) = ways[vn];
                    vn += 1;
                    let dur = if t.duration > 0.0 { t.duration } else { media.duration };
                    let seen = filter::decoded(&v, &o.filters);
                    let source = Source { path: &src, index: t.index, info: &seen, ten_bit: vo.ten_bit, fps };
                    let plan = match &engine {
                        Some(e) => {
                            let mut crop = None;
                            if o.filters.crop == Crop::Auto {
                                self.begin("Analysing");
                                if dur > 0.0 {
                                    crop = self.detect_crop(&source, dur)?;
                                } else {
                                    self.notes.push("Automatic crop skipped: the length is unknown".into());
                                }
                            }
                            Some(self.plan(e, &v, fps, &o.filters, crop, vo.ten_bit)?)
                        }
                        None => None,
                    };
                    let script = engine.as_ref().zip(plan.as_ref()).map(|(e, p)| Script { engine: e, args: p.args.clone(), rates: (fps, p.fps), start: 0 });
                    let dec = encode::decoder_args(&src, t.index, plan.as_ref().map_or(&seen, |p| &p.decoded), vo.ten_bit, fps);
                    // what the encoder gets
                    let (out, out_fps) = plan.as_ref().map_or((&seen, fps), |p| (&p.info, p.fps));
                    let color = encode::effective_color(out);
                    let mut exe = match o.video {
                        VideoCodec::X264 => tl.x264.clone(),
                        VideoCodec::X265 => tl.x265.clone(),
                        VideoCodec::SvtAv1 => tl.svtav1.clone(),
                        c if c.ffmpeg_hw() => tl.ffmpeg.clone(),
                        _ => tl.nvencc.clone(),
                    };
                    let mut vo = vo.clone();
                    // one program for this track's samples and its encode
                    self.program = Program::Ffmpeg;
                    if o.video.ffmpeg_hw() {
                        let rigaya = rigaya_exe(&tl, o.video);
                        let used = match program_choice(&vo.extra, rigaya.exists()) {
                            Choice::Rigaya => true,
                            Choice::Trial => {
                                let works = rigaya_works(&tl, rigaya, o.video, &vo, o.content, &color, (out.width, out.height), out_fps, &self.tmp, self.ctl);
                                self.check()?;
                                works
                            }
                            Choice::Ffmpeg | Choice::Missing => false,
                        };
                        if used {
                            self.program = Program::Rigaya;
                            exe = rigaya.clone();
                        }
                    }
                    let scan = if scan {
                        self.begin("Analysing");
                        Some(self.scan(&source, dur)?)
                    } else {
                        None
                    };
                    let capped = o.video.nvenc() && o.auto_quality && !quality::own_rate(o.video, &vo.extra);
                    let mut starts = quality::starts(dur).to_vec();
                    let (mut source_bytes, mut source_span) = (0, None);
                    if capped {
                        self.begin("Analysing");
                        let r = self.packets(&source, dur);
                        if let Ok((bytes, span, hard)) = self.measured(r)? {
                            (source_bytes, source_span) = (bytes, span);
                            if !hard.is_empty() {
                                starts = hard;
                            }
                        }
                    }
                    let cap = capped.then(|| {
                        let most = scenes::max_bitrate(out.width, out.height, &vo.extra);
                        scenes::average_cap(out.width, out.height, source_bytes, source_span.unwrap_or(dur)).min(most).max(1)
                    });
                    let at_most = cap.map(|c| format!(", at most {c} kb/s on average")).unwrap_or_default();
                    if o.auto_quality {
                        let found = match skip {
                            Some(why) => Err(why.to_string()),
                            None => {
                                self.begin("Finding quality");
                                match (&script, &plan) {
                                    (Some(f), Some(p)) => self.find_filtered_quality(&source, f, p, &vo, &exe, &starts)?,
                                    _ if self.host.is_some() => self.find_script_quality(&source, &vo, &exe, &starts)?,
                                    _ => self.find_quality(&source, &vo, &exe, &starts)?,
                                }
                            }
                        };
                        let scale = quality::scale_name(o.video);
                        match found {
                            Ok(q) => {
                                vo.quality = q;
                                self.notes.push(format!("Auto quality: {scale} {q}{at_most}"));
                            }
                            Err(why) => self.notes.push(format!("Auto quality not used ({why}): {scale} {}{at_most}", vo.quality)),
                        }
                    }
                    self.begin("Video");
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
                    if !chunked {
                        let mut limits = if o.video.nvenc() {
                            scenes::max_bitrate_args(scenes::max_bitrate(out.width, out.height, &vo.extra))
                        } else {
                            Vec::new()
                        };
                        if let Some(c) = cap {
                            limits.extend(scenes::cap_args(c, vo.quality));
                        }
                        let enc = encode::encoder_args(o.video, self.program, &vo, o.content, &color, out_fps, &limits, &name);
                        p = self.pipeline((&tl.ffmpeg, dec), script.as_ref(), (&exe, enc), &name, dur)?;
                    }
                    if capped {
                        let size = std::fs::metadata(self.tmp.join(&name)).map_or(0, |m| m.len());
                        self.notes.extend(scenes::size_note(size, source_bytes));
                    }
                    // some AMD cards encode AV1 in fixed blocks and leave the filling in the picture
                    if o.video == VideoCodec::AmfAv1 {
                        let made = probe::probe_any(&tl, &self.tmp.join(&name)).ok();
                        if let Some(v) = made.as_ref().and_then(|m| m.tracks.first()?.video.as_ref()).filter(|v| v.width > out.width || v.height > out.height) {
                            self.notes.push(format!("The AMD encoder enlarged the picture to {}x{}", v.width, v.height));
                        }
                    }
                    if p.dup > 0 || p.drop > 0 {
                        self.notes.push(format!("Frame rate converted: {} frame(s) repeated, {} dropped", p.dup, p.drop));
                    }
                    frames.push((i, p.frames));
                    enc_files.push((i, name, Some(out_fps)));
                    filtered.push((i, plan.map_or(seen, |p| p.info)));
                }
                Act::Audio => {
                    an += 1;
                    let AudioPick { codec, rate, number, bits } = o.audio_for(&t);
                    let rate = rate.unwrap_or(RateMode::Vbr); // only Opus and AAC use it
                    let ext = encode::audio_ext(codec);
                    let name = format!("a{}.{ext}", an - 1);
                    let dur = if t.duration > 0.0 { t.duration } else { media.duration };
                    let count = if n_audio > 1 { format!(" {an}/{n_audio}") } else { String::new() };
                    let (gain, limit) = match o.volume {
                        Volume::Original => (None, false),
                        Volume::Gain(db) => (Some(db as f64), db > 0),
                        Volume::Normalize => {
                            self.begin(&format!("Measuring audio{count}"));
                            let af = encode::audio_chain(codec, t.channels, o.stereo, mp4, None, false);
                            (self.measure_gain(&src, t.index, &af, dur)?, false)
                        }
                    };
                    let af = encode::audio_chain(codec, t.channels, o.stereo, mp4, gain, limit);
                    let channels = encode::out_channels(t.channels, o.stereo);
                    self.begin(&format!("Audio{count}"));
                    if codec == AudioCodec::Flac {
                        let exact16 = t.bits16 && gain.is_none() && channels == t.channels;
                        let args = encode::flac_args(&src, t.index, &af, number, exact16, bits, &name);
                        let p = self.run_tool("ffmpeg", &tl.ffmpeg, &args, Flavor::Ffmpeg, dur)?;
                        if !p.ok() {
                            return Err(Fail::msg(p.error_line()));
                        }
                        self.check_written(&name, &p.name)?;
                        let out_us = lock(&p.prog).out_us;
                        self.note_damage(&p, out_us, dur);
                    } else {
                        let dec = encode::audio_decoder_args(&src, t.index, &af);
                        let kbps = encode::audio_bitrate(number, channels, codec);
                        let (exe, enc) = if codec == AudioCodec::Opus {
                            (tl.opusenc.clone(), encode::opus_args(rate, kbps, &o.opus_extra, &name))
                        } else {
                            // a -V level does not scale with the channels
                            let n = if rate == RateMode::Vbr { number } else { kbps };
                            (tl.qaac.clone(), encode::qaac_args(rate, n, &o.qaac_extra, &name))
                        };
                        self.pipeline((&tl.ffmpeg, dec), None, (&exe, enc), &name, dur)?;
                    }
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
                    let seen = filtered.iter().find(|(x, _)| x == i).map(|(_, v)| v.clone());
                    let v = seen.or_else(|| t.video.clone()).unwrap_or_default();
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
            return Err(Fail::msg(if self.notes.is_empty() { "Nothing to extract".to_string() } else { self.notes.join("; ") }));
        }
        self.stages = Stages::new(vec![1.0; steps.max(1)]);
        let stem = {
            let c = files::clean_name(&crate::media::model::stem(&media.path));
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
    let script = files::script_format(&job.media.path).is_some();
    let copies_video = o.mode == Mode::Extract || o.video == VideoCodec::Copy;
    if script && copies_video && job.media.tracks.iter().any(|t| t.keep && t.file.is_none() && t.kind == Kind::Video) {
        return Err(Fail::msg("A script's video cannot be copied: choose a video codec"));
    }
    let dir = a(&files::out_folder(job, o));
    std::fs::create_dir_all(&dir).map_err(|e| Fail::msg(format!("Cannot create the output folder: {e}")))?;
    let tmp = make_tmp(&dir).map_err(|e| Fail::msg(format!("Cannot make a temporary folder: {e}")))?;
    let host = match script.then(|| open_script(&tools, job, &tmp, ctl)).transpose() {
        Ok(h) => h,
        Err(e) => {
            remove_tmp(&tmp);
            return Err(if ctl.cancelled() { Fail::Cancelled } else { Fail::Msg(e) });
        }
    };
    let mut r = Runner { tools, job, o, ctl, report, tmp: tmp.clone(), notes: Vec::new(), stages: Stages::new(vec![1.0]), span: WHOLE, host, program: Program::Ffmpeg };
    let res = match o.mode {
        Mode::Convert => r.convert(taken),
        Mode::Extract => r.extract(),
    };
    remove_tmp(&tmp);
    res
}

/// What reads the script for a job, once it still gives what was listed.
fn open_script(tools: &Tools, job: &Job, tmp: &Path, ctl: &Control) -> Result<Host, String> {
    let host = Host::open(tools, &job.media.path, Some(tmp))?;
    let now = probe::script_media(&host, ctl)?;
    let own = |m: &Media| -> Vec<_> {
        let shape = |v: &VideoInfo| (v.width, v.height, v.fps);
        m.tracks.iter().filter(|t| t.file.is_none()).map(|t| (t.index, t.kind, t.video.as_ref().map(shape))).collect()
    };
    if own(&now) != own(&job.media) || (now.duration - job.media.duration).abs() >= 0.001 {
        return Err(script::CHANGED.into());
    }
    Ok(host)
}

/// Whether ffmpeg can encode with this encoder here: a few small pictures, thrown away.
pub fn encoder_works(tools: &Tools, name: &str, ctl: &Control) -> bool {
    capture_scoped(ctl, encoder_trial(&tools.ffmpeg, name)).is_ok_and(|r| r.code == 0)
}

pub(crate) fn encoder_trial(ffmpeg: &Path, name: &str) -> Command {
    let mut c = tools::command(ffmpeg);
    c.args(["-hide_banner", "-loglevel", "error", "-f", "lavfi", "-i", "color=black:s=1280x720:r=24", "-frames:v", "3"]);
    c.args(["-vf", "format=nv12", "-c:v", name, "-f", "null", "-"]);
    c
}

/// The hardware encoders this computer has. It runs programs: not for the UI thread.
pub fn hardware_encoders(tools: &Tools, ctl: &Control) -> Vec<VideoCodec> {
    let nvidia = nvenc_encoders(tools, engine::nvidia_driver(), ctl);
    let works = |c: &VideoCodec| c.ffmpeg_name().map_or_else(|| nvidia.contains(c), |n| encoder_works(tools, n, ctl) || rigaya_encodes(tools, *c, ctl));
    VideoCodec::ALL.into_iter().filter(works).collect()
}

/// VCEEncC for an AMD codec, QSVEncC for an Intel one.
fn rigaya_exe(tools: &Tools, codec: VideoCodec) -> &PathBuf {
    if matches!(codec, VideoCodec::AmfAv1 | VideoCodec::AmfHevc | VideoCodec::AmfH264) {
        &tools.vceencc
    } else {
        &tools.qsvencc
    }
}

/// What is to run an AMD or Intel encode.
#[derive(Debug, PartialEq)]
enum Choice {
    Ffmpeg,
    Rigaya,
    /// the rigaya program if it can encode this, else ffmpeg
    Trial,
    /// the extra arguments are for the rigaya program, which is not installed
    Missing,
}

fn program_choice(extra: &str, installed: bool) -> Choice {
    match quality::extra_style(extra) {
        quality::Style::Rigaya if installed => Choice::Rigaya,
        quality::Style::Rigaya => Choice::Missing,
        quality::Style::Neither if installed => Choice::Trial,
        _ => Choice::Ffmpeg,
    }
}

/// Whether the installed rigaya program of this codec encodes a few small pictures here.
fn rigaya_encodes(tools: &Tools, codec: VideoCodec, ctl: &Control) -> bool {
    let tools = tools.absolute();
    let exe = rigaya_exe(&tools, codec);
    if !exe.is_file() {
        return false;
    }
    let Ok(dir) = make_tmp(&std::env::temp_dir()) else { return false };
    let vo = VideoOptions { ten_bit: false, ..codec.defaults() };
    let works = rigaya_works(&tools, exe, codec, &vo, Content::Film, &Color::default(), (1280, 720), (24, 1), &dir, ctl);
    remove_tmp(&dir);
    works
}

/// Whether a rigaya program encodes black pictures of this kind with the line a job would give it. Its files go to
/// `dir` and are removed.
#[allow(clippy::too_many_arguments)]
fn rigaya_works(
    tools: &Tools,
    exe: &Path,
    codec: VideoCodec,
    vo: &VideoOptions,
    content: Content,
    color: &Color,
    size: (u32, u32),
    fps: (u32, u32),
    dir: &Path,
    ctl: &Control,
) -> bool {
    const LIMIT: Duration = Duration::from_secs(60);
    let (clip, out) = ("trial.y4m", format!("trial.{}", encode::video_ext(codec)));
    // even, as the decoder crops
    let black = format!("color=black:s={}x{}:r={}/{}", size.0 & !1, size.1 & !1, fps.0, fps.1);
    let pix = if vo.ten_bit { "yuv420p10le" } else { "yuv420p" };
    let mut make = tools::command(&tools.ffmpeg);
    make.current_dir(dir).args(["-hide_banner", "-loglevel", "error", "-nostdin", "-y", "-f", "lavfi", "-i", &black]);
    make.args(["-frames:v", "8", "-pix_fmt", pix, "-strict", "-1", "-f", "yuv4mpegpipe", clip]);
    let mut args = encode::encoder_args(codec, Program::Rigaya, vo, content, color, fps, &[], &out);
    // the pictures come from the file: nothing is piped in
    if let Some(a) = args.iter_mut().find(|a| a.to_str() == Some("-")) {
        *a = clip.into();
    }
    let mut enc = tools::command(exe);
    enc.current_dir(dir).args(&args);
    let works = [(make, false), (enc, true)].into_iter().all(|(c, rigaya)| capture_within(ctl, c, LIMIT, rigaya).is_ok_and(|r| r.code == 0))
        && std::fs::metadata(dir.join(&out)).is_ok_and(|m| m.len() > 0);
    let _ = std::fs::remove_file(dir.join(clip));
    let _ = std::fs::remove_file(dir.join(&out));
    works
}

/// The NVIDIA encoders the cards have. While NVEncC is missing the driver alone tells: all of them, or none.
pub fn nvenc_encoders(tools: &Tools, driver: bool, ctl: &Control) -> Vec<VideoCodec> {
    let all = VideoCodec::ALL.into_iter().filter(|c| c.nvenc());
    if !driver {
        return Vec::new();
    }
    if !tools.nvencc.is_file() {
        return all.collect();
    }
    let ask = |args: &[&str]| {
        let mut c = tools::command(&tools.nvencc);
        c.args(args);
        capture_scoped(ctl, c).ok().filter(|r| r.code == 0).map(|r| r.stdout).unwrap_or_default()
    };
    // it tells of one card at a time, and picks a fitting one by itself when it encodes
    let listed: String = card_ids(&ask(&["--check-device"])).iter().map(|id| ask(&["--check-features", id])).collect();
    all.filter(|c| lists_codec(&listed, *c)).collect()
}

/// The card numbers in NVEncC's list, from lines such as "DeviceId #0: NVIDIA GeForce RTX 4060".
fn card_ids(listed: &str) -> Vec<&str> {
    let ids = listed.lines().filter_map(|l| l.trim().strip_prefix("DeviceId #")?.split(':').next());
    ids.filter(|id| !id.is_empty() && id.bytes().all(|b| b.is_ascii_digit())).collect()
}

/// Whether NVEncC's list of features has a section for this encoder.
fn lists_codec(listed: &str, codec: VideoCodec) -> bool {
    let name = match codec {
        VideoCodec::NvencH264 => "Codec: H.264/AVC",
        VideoCodec::NvencHevc => "Codec: H.265/HEVC",
        VideoCodec::NvencAv1 => "Codec: AV1",
        _ => return false,
    };
    listed.lines().any(|l| l.trim() == name)
}

/// One picture of a source before and after the filters, on the calling thread; the first one goes to `before` as
/// soon as it is there. Writes nothing next to the source. `ctl` serves one call: a failure may use it to stop the rest.
pub fn preview(tools: &Tools, req: &Request, kept: &Kept, before: &(dyn Fn(Before) + Sync), ctl: &Control) -> Result<Shown, preview::Error> {
    let res = preview_inner(tools, req, kept, before, ctl);
    match res {
        Ok(Err(m)) => Err(preview::Error::Failed(m)),
        _ if ctl.cancelled() => Err(preview::Error::Cancelled),
        Ok(Ok(shown)) => Ok(shown),
        Err(Fail::Cancelled) => Err(preview::Error::Cancelled),
        Err(Fail::Msg(m)) => Err(preview::Error::Failed(m)),
    }
}

fn preview_inner(tools: &Tools, req: &Request, kept: &Kept, before: &(dyn Fn(Before) + Sync), ctl: &Control) -> R<Result<Shown, String>> {
    if !req.path.is_file() {
        return Err(Fail::msg("Source file not found"));
    }
    let tools = tools.absolute();
    if !tools.ffmpeg.exists() {
        return Err(Fail::msg("ffmpeg not found"));
    }
    let script = files::script_format(&req.path).is_some();
    if script && !script::as_listed(&req.path) {
        return Err(Fail::msg(script::CHANGED));
    }
    let tmp = make_tmp(&std::env::temp_dir()).map_err(|e| Fail::msg(format!("Cannot make a temporary folder: {e}")))?;
    let host = match script.then(|| Host::open(&tools, &req.path, Some(&tmp))).transpose() {
        Ok(h) => h,
        Err(e) => {
            remove_tmp(&tmp);
            return Err(Fail::Msg(e));
        }
    };
    // the runner wants a job and options; the preview reads neither
    let media = Media { path: req.path.clone(), matroska: false, duration: req.duration, start: 0.0, tracks: Vec::new(), attachments: 0, chapters: 0 };
    let job = Job { media, keep_chapters: false, keep_attachments: false };
    let o = Options::default();
    let mut report = |_: String, _: f32, _: f32| {};
    let mut r = Runner { tools, job: &job, o: &o, ctl, report: &mut report, tmp: tmp.clone(), notes: Vec::new(), stages: Stages::new(vec![1.0]), span: WHOLE, host, program: Program::Ffmpeg };
    let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| r.preview(req, kept, before)));
    remove_tmp(&tmp);
    res.unwrap_or_else(|_| Err(Fail::msg("Internal error")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_program_the_processor_cannot_run_is_told_by_its_exit_code() {
        let code = Some(-1073741795);
        assert_eq!(bad_cpu("SvtAv1EncApp", code).as_deref(), Some(NO_SVT));
        assert_eq!(bad_cpu("x265", code), Some(format!("x265 {BAD_CPU}")));
        assert_eq!(bad_cpu("x265", Some(1)), None);
        assert_eq!(bad_cpu("x265", None), None);
    }

    #[test]
    fn the_program_of_an_amd_or_intel_encode() {
        assert_eq!(program_choice("", true), Choice::Trial);
        assert_eq!(program_choice("", false), Choice::Ffmpeg);
        assert_eq!(program_choice("--pa", true), Choice::Rigaya);
        assert_eq!(program_choice("--pa", false), Choice::Missing);
        assert_eq!(program_choice("-g 48", true), Choice::Ffmpeg);
        assert_eq!(program_choice("-g 48 --pa", true), Choice::Rigaya);
    }

    #[test]
    fn the_formats_of_an_nvidia_card() {
        let old = "#0: NVIDIA GeForce GTX 960\r\nreader: raw, avhw [H.264/AVC, AV1]\r\nCodec: H.264/AVC\r\nMax Bframes 4\r\n\r\nCodec: H.265/HEVC\r\n  AV1:        nv12\r\n";
        let has = |text: &str| VideoCodec::ALL.into_iter().filter(|c| lists_codec(text, *c)).count();
        assert!(lists_codec(old, VideoCodec::NvencH264) && lists_codec(old, VideoCodec::NvencHevc));
        assert_eq!((has(old), has(&format!("{old}Codec: AV1\r\n")), has("")), (2, 3, 0));
        let two = "DeviceId #0: NVIDIA GeForce GTX 1060 (PCI Bus ID: 0000:01:00.0)\r\nDeviceId #1: NVIDIA GeForce RTX 4060\r\n";
        assert_eq!(card_ids(two), ["0", "1"]);
        assert!(card_ids("No device\nDeviceId #\n").is_empty());
    }

    #[test]
    fn ffmpegs_closing_lines_do_not_hide_the_cause() {
        let closing = [
            "[vost#0:0/av1_amf @ 0] Error while opening encoder - maybe incorrect parameters",
            "[vost#0:0/av1_amf @ 0] Error sending frames to consumers: Invalid argument",
            "[vost#0:0/av1_amf @ 0] Task finished with error code: -22 (Invalid argument)",
            "[vost#0:0/av1_amf @ 0] Terminating thread with error: Invalid argument",
        ];
        for cause in ["[av1_amf @ 0] CreateComponent(AMFVideoEncoderHW_AV1) failed with error 30", "[hevc_amf @ 0] 10-bit encoder is not supported by AMD GPU drivers versions lower than 23.30."] {
            assert_eq!(telling([cause].into_iter().chain(closing)), Some(cause));
        }
        assert_eq!(telling(closing.into_iter()), Some(closing[3]));
        assert_eq!(telling(["vce: failed to init", "Finished with error in VCEEncC."].into_iter()), Some("vce: failed to init"));
        assert_eq!(telling(["mfx: failed to init", "QSVEncC.exe finished with error!"].into_iter()), Some("mfx: failed to init"));
        assert_eq!(telling(["fine", "x265 [error]: bad", "done"].into_iter()), Some("x265 [error]: bad"));
        assert_eq!(telling(["fine"].into_iter()), None);
    }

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
    fn the_highest_measured_peak_counts() {
        let (tail, prog) = (Mutex::new(VecDeque::new()), Mutex::new(Prog::default()));
        for l in ["[Parsed_astats_2 @ 0] Peak level dB: -3.9", "[Parsed_astats_2 @ 1] Peak level dB: -37.6", "[Parsed_astats_2 @ 2] Peak level dB: -inf"] {
            handle_line(Flavor::Ffmpeg, l, &tail, &prog);
        }
        assert_eq!(lock(&prog).peak, Some(-3.9));
        assert!(lock(&tail).is_empty());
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
        drop(p);
        for l in ["synmux_frame=30", "frame=12"] {
            handle_line(Flavor::Ffmpeg, l, &tail, &prog);
        }
        assert_eq!(lock(&prog).frames, 30);
    }

    #[cfg(windows)]
    #[test]
    fn a_task_over_its_limit_ends_with_its_children() {
        let dir = make_tmp(&std::env::temp_dir()).unwrap();
        let mut cmd = tools::command(Path::new("cmd.exe"));
        cmd.args(["/c", "ping", "-n", "47", "127.0.0.1"]);
        let e = run_task(&Control::new(), cmd, &dir.join("answer.txt"), Duration::from_secs(1));
        assert!(matches!(&e, Err(Fail::Msg(m)) if m.contains("took longer than 1 s")), "{e:?}");
        let query = "Get-CimInstance Win32_Process -Filter \"Name='PING.EXE'\" | Where-Object CommandLine -like '*-n 47 *' | ForEach-Object Name";
        let left = Command::new("powershell").args(["-NoProfile", "-Command", query]).output().unwrap();
        assert!(left.status.success() && left.stdout.is_empty(), "{}", String::from_utf8_lossy(&left.stdout));
        remove_tmp(&dir);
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
