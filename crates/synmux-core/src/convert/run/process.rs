// Starting, watching and cancelling the programs.
use super::*;

/// Calls `f` in a thread of its own each time the system or the user asks the program to end. Before any other thread
/// starts: the signals are blocked in the ones that come after.
#[cfg(not(windows))]
pub fn on_end_signals(f: impl Fn() + Send + 'static) {
    // SAFETY: a mask made here. Blocked before any other thread starts, the signals wait for the one below.
    let set = unsafe {
        let mut set: libc::sigset_t = std::mem::zeroed();
        libc::sigemptyset(&mut set);
        for s in [libc::SIGINT, libc::SIGTERM, libc::SIGHUP] {
            let mut now: libc::sigaction = std::mem::zeroed();
            // one that whoever started this has ignored (nohup) stays ignored
            if libc::sigaction(s, std::ptr::null(), &mut now) == 0 && now.sa_sigaction != libc::SIG_IGN {
                libc::sigaddset(&mut set, s);
            }
        }
        libc::pthread_sigmask(libc::SIG_BLOCK, &set, std::ptr::null_mut());
        set
    };
    std::thread::spawn(move || {
        let mut signal = 0;
        // SAFETY: the same mask, and a number that the call fills
        while unsafe { libc::sigwait(&set, &mut signal) } == 0 {
            f();
        }
    });
}

/// A Windows Job Object that kills what is in it when its handle is closed.
#[cfg(windows)]
pub(super) mod winjob {
    use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
    use windows_sys::Win32::System::JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, JobObjectExtendedLimitInformation, SetInformationJobObject, TerminateJobObject,
        QueryInformationJobObject, JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JOB_OBJECT_LIMIT_JOB_MEMORY, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
        IsProcessInJob, JobObjectBasicProcessIdList, JOBOBJECT_BASIC_PROCESS_ID_LIST,
    };
    use windows_sys::Win32::Foundation::{ERROR_INVALID_PARAMETER, HANDLE};
    use windows_sys::Win32::System::Threading::{OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SUSPEND_RESUME};

    const STATUS_PROCESS_IS_TERMINATING: i32 = 0xC000_010A_u32 as i32;

    #[link(name = "ntdll")]
    unsafe extern "system" {
        fn NtSuspendProcess(process: HANDLE) -> i32;
        fn NtResumeProcess(process: HANDLE) -> i32;
    }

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
                job.limit(0)?;
                Ok(job)
            }
        }

        /// Kill on close, and at most `memory` bytes committed by all its processes; 0: no limit.
        pub fn limit(&self, memory: usize) -> Result<(), std::io::Error> {
            // SAFETY: the job's own handle; the struct is zeroed, as the API wants.
            unsafe {
                let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = std::mem::zeroed();
                info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
                if memory > 0 {
                    info.BasicLimitInformation.LimitFlags |= JOB_OBJECT_LIMIT_JOB_MEMORY;
                    info.JobMemoryLimit = memory;
                }
                let ok = SetInformationJobObject(
                    self.0.as_raw_handle() as _,
                    JobObjectExtendedLimitInformation,
                    &info as *const _ as *const _,
                    std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
                );
                if ok == 0 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            }
        }

        /// The most memory its processes had committed at once.
        pub fn peak_memory(&self) -> usize {
            // SAFETY: the job's own handle, and a zeroed struct of the size given.
            unsafe {
                let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = std::mem::zeroed();
                let ok = QueryInformationJobObject(
                    self.0.as_raw_handle() as _,
                    JobObjectExtendedLimitInformation,
                    &mut info as *mut _ as *mut _,
                    std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
                    std::ptr::null_mut(),
                );
                if ok == 0 { 0 } else { info.PeakJobMemoryUsed }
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

        /// The ids of the processes in it, those of the jobs nested in it too.
        fn pids(&self) -> Result<Vec<u32>, std::io::Error> {
            // words, for the alignment; far more room than a job's processes need
            let mut buf = vec![0usize; 1024];
            // SAFETY: the job's own handle and a buffer of the size given; the ids lie within it, as many as it says.
            unsafe {
                let ok = QueryInformationJobObject(
                    self.0.as_raw_handle() as _,
                    JobObjectBasicProcessIdList,
                    buf.as_mut_ptr() as *mut _,
                    std::mem::size_of_val(&buf[..]) as u32,
                    std::ptr::null_mut(),
                );
                if ok == 0 {
                    return Err(std::io::Error::last_os_error());
                }
                let list = buf.as_ptr() as *const JOBOBJECT_BASIC_PROCESS_ID_LIST;
                let first = std::ptr::addr_of!((*list).ProcessIdList) as *const usize;
                Ok(std::slice::from_raw_parts(first, (*list).NumberOfProcessIdsInList as usize).iter().map(|p| *p as u32).collect())
            }
        }

        /// Suspends every process in it, those started meanwhile too, and returns what resumes them. When one
        /// cannot be suspended, the others go on.
        pub fn suspend(&self) -> Result<Vec<OwnedHandle>, std::io::Error> {
            let (mut seen, mut held) = (Vec::new(), Vec::new());
            loop {
                let new: Vec<u32> = match self.pids() {
                    Ok(p) => p.into_iter().filter(|p| !seen.contains(p)).collect(),
                    Err(e) => {
                        resume(&mut held);
                        return Err(e);
                    }
                };
                if new.is_empty() {
                    return Ok(held);
                }
                for pid in new {
                    seen.push(pid);
                    // SAFETY: plain Win32 calls on a handle opened here, which OwnedHandle closes.
                    unsafe {
                        let h = OpenProcess(PROCESS_SUSPEND_RESUME | PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
                        if h.is_null() {
                            let e = std::io::Error::last_os_error();
                            // it is gone already
                            if e.raw_os_error() == Some(ERROR_INVALID_PARAMETER as i32) {
                                continue;
                            }
                            resume(&mut held);
                            return Err(e);
                        }
                        let process = OwnedHandle::from_raw_handle(h as _);
                        let mut inside = 0;
                        // the id may be another process's by now
                        if IsProcessInJob(h, self.0.as_raw_handle() as _, &mut inside) == 0 || inside == 0 {
                            continue;
                        }
                        let status = NtSuspendProcess(h);
                        if status == STATUS_PROCESS_IS_TERMINATING {
                            continue;
                        }
                        if status < 0 {
                            resume(&mut held);
                            return Err(std::io::Error::other(format!("status {status:#010x}")));
                        }
                        held.push(process);
                    }
                }
            }
        }
    }

    pub fn resume(held: &mut Vec<OwnedHandle>) {
        for h in held.drain(..) {
            // SAFETY: a handle opened for this, still owned.
            unsafe {
                NtResumeProcess(h.as_raw_handle() as _);
            }
        }
    }
}

/// Children where there are no job objects: each leads a process group, signalled as one, and dies with this program.
#[cfg(not(windows))]
mod group {
    use std::os::unix::process::CommandExt;
    use std::process::{Child, Command};
    use std::sync::{mpsc, Mutex, OnceLock};
    #[cfg(target_os = "macos")]
    use std::{io::Write, process::ChildStdin, process::Stdio, sync::MutexGuard};

    type Order = (Command, mpsc::Sender<std::io::Result<Child>>);

    /// macOS has no death signal: a shell reads `+ PID` and `- PID` lines from a pipe that this program holds, and
    /// kills the groups still listed when the pipe closes, which it does at a normal end too.
    #[cfg(any(target_os = "macos", all(test, unix)))]
    pub const WATCH: &str = r#"trap '' INT TERM HUP; live=' '
while read -r op g; do
    case $g in ''|0*|1|*[!0-9]*) continue;; esac
    case $op in
        +) live="$live$g ";;
        -) case "$live" in *" $g "*) live="${live%% $g *} ${live#* $g }";; esac;;
    esac
done
for g in $live; do kill -9 "-$g"; done"#;

    /// The watcher's stdin; None when it could not be started.
    #[cfg(target_os = "macos")]
    static WATCHER: OnceLock<Option<Mutex<ChildStdin>>> = OnceLock::new();

    #[cfg(target_os = "macos")]
    fn watcher() -> Option<Mutex<ChildStdin>> {
        let _held = hold_pipes();
        let mut cmd = Command::new("/bin/sh");
        cmd.args(["-c", WATCH]).stdin(Stdio::piped()).stdout(Stdio::null()).stderr(Stdio::null()).current_dir("/").process_group(0);
        cmd.spawn().ok()?.stdin.take().map(Mutex::new)
    }

    /// macOS makes a pipe and marks it close-on-exec in two calls: a child started in between would keep it open. Held
    /// while pipes are made and children started; nothing else is waited for under it.
    #[cfg(target_os = "macos")]
    pub fn hold_pipes() -> MutexGuard<'static, ()> {
        static PIPES: Mutex<()> = Mutex::new(());
        PIPES.lock().unwrap_or_else(|e| e.into_inner())
    }

    #[cfg(target_os = "macos")]
    fn tell(op: char, leader: u32) {
        if let Some(Some(to)) = WATCHER.get() {
            let line = format!("{op} {leader}\n");
            let _ = to.lock().unwrap_or_else(|e| e.into_inner()).write_all(line.as_bytes());
        }
    }

    /// Takes `leader` off the watcher's list. Only before it is waited for, as `signal`.
    pub fn forget(leader: u32) {
        #[cfg(target_os = "macos")]
        tell('-', leader);
        #[cfg(not(target_os = "macos"))]
        let _ = leader;
    }

    /// Starts `cmd` as the leader of a group. Linux kills it when the thread that started it ends, so one that
    /// lasts as long as the program starts them all. `cmd` is dropped by the time this returns.
    pub fn spawn(mut cmd: Command) -> std::io::Result<Child> {
        static STARTER: OnceLock<Mutex<mpsc::Sender<Order>>> = OnceLock::new();
        let starter = STARTER.get_or_init(|| {
            let (tx, rx) = mpsc::channel::<Order>();
            std::thread::spawn(move || {
                for (mut cmd, answer) in rx {
                    #[cfg(target_os = "macos")]
                    WATCHER.get_or_init(watcher);
                    #[cfg(target_os = "macos")]
                    let held = hold_pipes();
                    let child = cmd.spawn();
                    #[cfg(target_os = "macos")]
                    drop(held);
                    drop(cmd);
                    // listed before anyone can wait for it
                    #[cfg(target_os = "macos")]
                    if let Ok(c) = &child {
                        tell('+', c.id());
                    }
                    let _ = answer.send(child);
                }
            });
            Mutex::new(tx)
        });
        #[cfg(target_os = "linux")]
        let parent = std::process::id();
        cmd.process_group(0);
        // SAFETY: only system calls that are allowed between fork and exec.
        #[cfg(target_os = "linux")]
        unsafe {
            cmd.pre_exec(move || {
                if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL) != 0 {
                    return Err(std::io::Error::last_os_error());
                }
                // the program ended before that
                if libc::getppid() as u32 != parent {
                    libc::_exit(1);
                }
                Ok(())
            });
        }
        let gone = || std::io::Error::other("the thread that starts programs ended");
        let (tx, rx) = mpsc::channel();
        starter.lock().unwrap_or_else(|e| e.into_inner()).send((cmd, tx)).map_err(|_| gone())?;
        rx.recv().map_err(|_| gone())?
    }

    /// `leader` must not have been waited for: until then nothing else gets its number.
    pub fn signal(leader: u32, signal: i32) {
        // SAFETY: a plain call.
        unsafe {
            libc::kill(-(leader as i32), signal);
        }
    }

    /// Whether the child ended; it is not waited for yet.
    pub fn ended(leader: u32) -> bool {
        // SAFETY: a zeroed struct that the call fills; its pid stays 0 when nothing ended.
        unsafe {
            let mut info: libc::siginfo_t = std::mem::zeroed();
            let asked = libc::waitid(libc::P_PID, leader, &mut info, libc::WEXITED | libc::WNOHANG | libc::WNOWAIT) == 0;
            // macOS answers for a stopped one too
            asked && info.si_pid() != 0 && matches!(info.si_code, libc::CLD_EXITED | libc::CLD_KILLED | libc::CLD_DUMPED)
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

/// A job's temporary folder and the token its marker file holds: what a later start needs to know it is ours.
#[derive(Clone, Debug, PartialEq)]
pub struct Temp {
    pub dir: PathBuf, // the output folder it was made in
    pub path: PathBuf,
    pub token: String,
}

struct Guard {
    cancelled: bool,
    #[cfg(windows)]
    job: Option<winjob::Job>,
    #[cfg(not(windows))]
    pids: Vec<u32>, // the children not waited for yet, each the leader of its group
    paused: Option<Instant>, // since when
    lost: Duration,          // the pauses that are over
    #[cfg(windows)]
    held: Vec<std::os::windows::io::OwnedHandle>, // the suspended processes
    current: Option<(u64, Control)>, // of a run: the job it is at, and its source
    stop_after: bool,         // of a run: no other job is taken
    no_memory: bool,          // a job ended with Fail::Memory: no other one is taken
    aside: bool,              // nothing it finds is kept for later
    temp: Option<Temp>,       // of a job
}

/// Cancels and pauses from another thread. One per queue run, and one per job of it; clones share it.
#[derive(Clone)]
pub struct Control(Arc<(Mutex<Guard>, Condvar)>);

impl Default for Control {
    fn default() -> Self {
        Self::new()
    }
}

impl Control {
    pub fn new() -> Control {
        Control(Arc::new((
            Mutex::new(Guard {
                cancelled: false,
                #[cfg(windows)]
                job: winjob::Job::new().ok(),
                #[cfg(not(windows))]
                pids: Vec::new(),
                paused: None,
                lost: Duration::ZERO,
                #[cfg(windows)]
                held: Vec::new(),
                current: None,
                stop_after: false,
                no_memory: false,
                aside: false,
                temp: None,
            }),
            Condvar::new(),
        )))
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Guard> {
        self.0 .0.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Waits on `g` until there is no pause, or a cancel.
    fn unpaused<'a>(&self, g: std::sync::MutexGuard<'a, Guard>) -> std::sync::MutexGuard<'a, Guard> {
        self.0 .1.wait_while(g, |g| g.paused.is_some() && !g.cancelled).unwrap_or_else(|e| e.into_inner())
    }

    /// Sets the flag and kills every child, under the lock that also guards spawning: a child cannot slip
    /// in between the two. The job a run is at is cancelled with it.
    pub fn cancel(&self) {
        let mut g = self.lock();
        g.cancelled = true;
        if let Some((_, c)) = &g.current {
            c.cancel();
        }
        #[cfg(windows)]
        if let Some(j) = &g.job {
            j.terminate();
        }
        #[cfg(not(windows))]
        for p in &g.pids {
            group::signal(*p, libc::SIGKILL);
        }
        #[cfg(windows)]
        g.held.clear();
        if let Some(since) = g.paused.take() {
            g.lost += since.elapsed();
        }
        self.0 .1.notify_all();
    }

    /// The Control of a run's next job, of source `id`: cancelled or paused already when the run is, and its clock is
    /// the run's. None: the run stops after the job before, asked to or after a Fail::Memory. The run's lock is held: a cancel
    /// cannot fall between two jobs.
    pub fn job(&self, id: u64) -> Option<Control> {
        let mut g = self.lock();
        if g.stop_after || g.no_memory {
            return None;
        }
        let job = Control::new();
        {
            let mut j = job.lock();
            (j.cancelled, j.paused, j.lost) = (g.cancelled, g.paused, g.lost);
        }
        g.current = Some((id, job.clone()));
        Some(job)
    }

    /// Cancels the job a run is at, if it is source `id`'s; the run goes on.
    pub fn skip(&self, id: u64) {
        let g = self.lock();
        if let Some((_, c)) = g.current.as_ref().filter(|c| c.0 == id) {
            c.cancel();
        }
    }

    /// The temporary folder of the job a run is at.
    pub fn temp(&self) -> Option<Temp> {
        let g = self.lock();
        g.current.as_ref().and_then(|c| c.1.lock().temp.clone())
    }

    pub(crate) fn set_temp(&self, temp: Option<Temp>) {
        self.lock().temp = temp;
    }

    /// No other job is taken: asked to, or a job ended with a Fail::Memory.
    pub fn stop_after(&self) -> bool {
        let g = self.lock();
        g.stop_after || g.no_memory
    }

    /// A job ended with a Fail::Memory: the AI model ran out of memory, crashed or took too long.
    pub fn memory_failed(&self) -> bool {
        self.lock().no_memory
    }

    /// Stops the run after a Fail::Memory; nothing takes it back.
    pub fn set_memory_failed(&self) {
        self.lock().no_memory = true;
    }

    /// Turns "stop after this job" on or off, if the run is still at source `id`'s.
    pub fn toggle_stop_after(&self, id: u64) {
        let mut g = self.lock();
        if g.current.as_ref().is_some_and(|c| c.0 == id) {
            g.stop_after = !g.stop_after;
        }
    }

    pub fn is_aside(&self) -> bool {
        self.lock().aside
    }

    pub fn set_aside(&self) {
        self.lock().aside = true;
    }

    pub fn paused(&self) -> bool {
        self.lock().paused.is_some()
    }

    /// Suspends the children and stops the clock; new children wait. An error leaves all as it was.
    pub fn pause(&self) -> Result<(), String> {
        let mut g = self.lock();
        if g.cancelled || g.paused.is_some() {
            return Ok(());
        }
        let at = Instant::now();
        if let Some((_, c)) = &g.current {
            c.pause()?;
        }
        #[cfg(windows)]
        if let Some(j) = &g.job {
            let held = j.suspend().map_err(|e| e.to_string());
            match held {
                Ok(held) => g.held = held,
                Err(e) => {
                    if let Some((_, c)) = &g.current {
                        c.resume();
                    }
                    return Err(e);
                }
            }
        }
        #[cfg(not(windows))]
        for p in &g.pids {
            group::signal(*p, libc::SIGSTOP);
        }
        g.paused = Some(at);
        Ok(())
    }

    pub fn resume(&self) {
        let mut g = self.lock();
        let Some(since) = g.paused.take() else { return };
        if let Some((_, c)) = &g.current {
            c.resume();
        }
        #[cfg(windows)]
        winjob::resume(&mut g.held);
        #[cfg(not(windows))]
        for p in &g.pids {
            group::signal(*p, libc::SIGCONT);
        }
        g.lost += since.elapsed();
        self.0 .1.notify_all();
    }

    /// The time without the pauses: it stands still while paused. For what is timed while a job runs.
    pub fn now(&self) -> Instant {
        let g = self.lock();
        g.paused.unwrap_or_else(Instant::now) - g.lost
    }

    /// How long the pauses took, the one that is on included.
    pub(crate) fn lost(&self) -> Duration {
        let g = self.lock();
        g.lost + g.paused.map_or(Duration::ZERO, |since| since.elapsed())
    }

    /// Work of our own waits here while paused.
    pub(crate) fn wait_unpaused(&self) {
        drop(self.unpaused(self.lock()));
    }

    /// try_wait under the lock, so a pid leaves the list before cancel() could see it reused.
    pub(crate) fn try_wait(&self, child: &mut Child) -> std::io::Result<Option<ExitStatus>> {
        #[allow(unused_mut, unused_variables)]
        let mut g = self.lock();
        // what it left behind ends with it
        #[cfg(not(windows))]
        if g.pids.contains(&child.id()) {
            // one that ends from here on is for the next call, with its group
            if !group::ended(child.id()) {
                return Ok(None);
            }
            group::signal(child.id(), libc::SIGKILL);
            group::forget(child.id());
        }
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
        #[cfg(not(windows))]
        if g.pids.contains(&child.id()) {
            group::signal(child.id(), libc::SIGKILL);
            group::forget(child.id());
        }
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
    pub(crate) fn spawn(&self, #[allow(unused_mut)] mut cmd: Command, name: &str) -> Result<Child, Fail> {
        #[allow(unused_mut)]
        let mut g = self.unpaused(self.lock());
        if g.cancelled {
            return Err(Fail::Cancelled);
        }
        #[cfg(windows)]
        let spawned = cmd.spawn();
        #[cfg(windows)]
        drop(cmd);
        #[cfg(not(windows))]
        let spawned = group::spawn(cmd);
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
    /// A failure after which the AI model must not be tried again by itself (too little memory, its engine
    /// crashed): no retry may catch it, but for the fit's with ONNX Runtime after OpenVINO.
    Memory(String),
}

impl Fail {
    pub(super) fn msg(s: impl Into<String>) -> Fail {
        Fail::Msg(s.into())
    }
}

impl From<String> for Fail {
    fn from(s: String) -> Fail {
        Fail::Msg(s)
    }
}

pub(super) type R<T> = Result<T, Fail>;

// ---------- the pipe between decoder and encoder ----------

/// A pipe with a 4 MB buffer (std's own relay for ChildStdout is small on Windows). (read end, write end)
#[cfg(windows)]
pub(super) fn make_pipe() -> std::io::Result<(Stdio, Stdio)> {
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
pub(super) fn make_pipe() -> std::io::Result<(Stdio, Stdio)> {
    #[cfg(target_os = "macos")]
    let _held = group::hold_pipes();
    let (r, w) = std::io::pipe()?;
    Ok((Stdio::from(r), Stdio::from(w)))
}

// ---------- one child ----------

#[derive(Clone, Copy, PartialEq)]
pub(super) enum Flavor {
    Ffmpeg,
    Mkv,
    Plain,
}

#[derive(Default)]
pub(super) struct Prog {
    pub(super) out_us: i64,
    pub(super) fps: f32,
    pub(super) frames: u64,
    /// The filter script's own count arrived, so `frame=` is not looked at.
    pub(super) own_frames: bool,
    pub(super) dup: u64,
    pub(super) drop: u64,
    pub(super) pct: f32,
    /// The highest peak astats measured, in dB. It prints one each time the sound changes its format.
    pub(super) peak: Option<f64>,
    pub(super) warnings: Vec<String>,
    /// (asked for, used): the font libass first took for each name.
    pub(super) fonts: Vec<(String, String)>,
    /// SVT-AV1 said that its rate control broke; it goes on and exits with 0.
    pub(super) rate_error: bool,
}

const TAIL: usize = 40;

const NO_SOUND: &str = "No sound could be read from an audio track; leave that track out";
pub(super) const NO_AMF: &str = "No AMD graphics card or driver that can encode was found";
pub(super) const NO_QSV: &str = "No Intel graphics chip or driver that can encode was found";
pub(super) const NO_APPLE: &str = "No Apple chip that can encode this was found";
pub(super) const BAD_CPU: &str = "does not run on this processor. Delete its folder in tools and install it again.";
/// The same for an x265 that Settings offers to replace.
pub(super) const UPDATE_CPU: &str = "does not run on this processor. Update it in Settings.";

pub(super) struct Proc {
    pub(super) name: String,
    pub(super) flavor: Flavor,
    pub(super) child: Child,
    pub(super) ctl: Control,
    /// When it was started, by `ctl.now()`, and what the pauses had taken by then.
    pub(super) began: (Instant, Duration),
    pub(super) tail: Arc<Mutex<VecDeque<String>>>,
    pub(super) prog: Arc<Mutex<Prog>>,
    pub(super) readers: Vec<JoinHandle<()>>,
    pub(super) status: Option<ExitStatus>,
    /// The wrapper, when this is the ffmpeg of an .avs.
    pub(super) hosted: Option<PathBuf>,
    /// What reads a .vpy into this ffmpeg.
    pub(super) feeder: Option<Box<Proc>>,
    /// When this process ended before its feeder did.
    pub(super) enough: Option<Instant>,
    /// A feeder that was stopped because its pictures were no longer wanted.
    pub(super) unwanted: bool,
    /// When VCEEncC or QSVEncC was first seen to have said its closing error.
    pub(super) closing: Option<Instant>,
    /// An x265 that Settings offers to replace on this processor.
    pub(super) offers_update: bool,
    #[cfg(windows)]
    pub(super) scope: Option<winjob::Job>,
}

pub(super) fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

fn is_progress_key(k: &str) -> bool {
    matches!(
        k,
        "frame" | "synmux_frame" | "fps" | "bitrate" | "total_size" | "out_time_us" | "out_time_ms" | "out_time" | "dup_frames" | "drop_frames" | "speed" | "progress"
    ) || k.starts_with("stream_")
}

/// The name asked for and the font used, of libass's "fontselect: (name, weight, italic) -> path, index, name".
fn parse_font(line: &str) -> Option<(&str, &str)> {
    let said = line.strip_prefix("[Parsed_ass").or_else(|| line.strip_prefix("[Parsed_subtitles"))?.split_once("fontselect: (")?.1;
    let (asked, used) = said.rsplit_once(") -> ")?;
    Some((asked.rsplitn(3, ',').nth(2)?, used.rsplit(", ").next()?))
}

/// Whether libass fell back on Arial: the font asked for is not there.
pub(super) fn missing_font(asked: &str, used: &str) -> bool {
    let bare = |s: &str| s.chars().filter(|c| c.is_alphanumeric()).collect::<String>().to_lowercase();
    bare(used).starts_with("arial") && !bare(used).starts_with(&bare(asked))
}

fn handle_line(flavor: Flavor, line: &str, tail: &Mutex<VecDeque<String>>, prog: &Mutex<Prog>) {
    let line = tools::without_colours(line);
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
            if let Some((asked, used)) = parse_font(line) {
                let mut p = lock(prog);
                if !p.fonts.iter().any(|f| f.0 == asked) {
                    p.fonts.push((asked.to_string(), used.to_string()));
                }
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
        Flavor::Plain => {
            // hundreds of these would push the useful lines out of the tail
            if line.contains("Svt[error]") && line.contains("balancing qstep") {
                lock(prog).rate_error = true;
                return;
            }
        }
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

pub(super) fn reader<S: Read + Send + 'static>(mut s: S, flavor: Flavor, tail: Arc<Mutex<VecDeque<String>>>, prog: Arc<Mutex<Prog>>) -> JoinHandle<()> {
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
    // VCEEncC without AMD's own driver goes on with VA-API: not what went wrong
    let mut told = lines.clone().rev().filter(|l| !has(l, CLOSING) && !has(l, &["falling back to va-api"]));
    told.find(|l| has(l, KEY) || has(l, &["is not supported by"]) || has(l, &["does not support"]) && has(l, &["encoding"])).or_else(|| lines.rev().find(|l| has(l, KEY)))
}

/// The closing line of a failed VCEEncC or QSVEncC (ffmpeg has one like it: ask only for those two).
fn closing_error(line: &str) -> bool {
    line.to_lowercase().contains("finished with error")
}

/// They can say it and then never exit: true once it has stood for 2 s.
fn hung(seen: &mut Option<Instant>, said: bool, now: Instant) -> bool {
    said && now.duration_since(*seen.get_or_insert(now)) >= Duration::from_secs(2)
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
    pub(super) fn error_line(&self) -> String {
        if let Some(m) = self.feeder.as_ref().and_then(|f| f.feeding_failed()) {
            return m;
        }
        if let Some(m) = self.no_device() {
            return m;
        }
        let t = lock(&self.tail);
        // H.264 with B pictures in WMV: nothing there says when they are shown
        if t.iter().any(|l| l.contains("Can't write packet with unknown timestamp")) {
            return "The file does not say when its pictures are shown, so the video cannot be copied; re-encode it".into();
        }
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

    /// The plain sentence when an AMF, QSV or VideoToolbox encoder found no device to run on, or the processor cannot
    /// run the program at all.
    pub(super) fn no_device(&self) -> Option<String> {
        if let Some(m) = bad_cpu(&self.name, self.code()) {
            return Some(if self.offers_update { format!("x265 {UPDATE_CPU}") } else { m });
        }
        const AMF: &[&str] = &["Failed to load amfrt64.dll.", "Failed to initialize VCE factory"];
        const QSV: &[&str] = &["Error creating a MFX session", "Failed to init session", "failed to initialize session"];
        lock(&self.tail).iter().find_map(|l| {
            if AMF.iter().any(|k| l.contains(k)) {
                Some(NO_AMF)
            } else if l.contains("Cannot create compression session") {
                Some(NO_APPLE)
            } else {
                QSV.iter().any(|k| l.contains(k)).then_some(NO_QSV)
            }
        })
        .map(str::to_string)
    }

    /// The last line it wrote: the filter script's says why it failed.
    pub(super) fn last_line(&self) -> String {
        match lock(&self.tail).back() {
            Some(l) => l.chars().take(240).collect(),
            None => format!("{}: exit code {}", self.name, self.code().unwrap_or(-1)),
        }
    }

    /// The pictures a second to show: `said`, its own, is an average over wall time, so after a pause it is worked
    /// out from `frames` instead.
    pub(super) fn fps(&self, said: f32, frames: u64) -> f32 {
        let (at, lost) = self.began;
        if frames == 0 || self.ctl.lost() == lost {
            return said;
        }
        (frames as f64 / self.ctl.now().duration_since(at).as_secs_f64().max(0.001)) as f32
    }

    pub(super) fn ok(&self) -> bool {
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
            Some(4) if cfg!(target_os = "linux") && self.last_line().starts_with(SOURCE_AI) => Some(self.last_line()),
            Some(c) => Some(format!("Script: crashed with exit code {c}")),
            None => Some("Script: stopped".into()),
        }
    }

    pub(super) fn code(&self) -> Option<i32> {
        self.status.and_then(|s| s.code())
    }

    pub(super) fn kill(&mut self) {
        if let Some(f) = &mut self.feeder {
            f.kill();
        }
        self.ctl.kill_wait(&mut self.child);
        self.close_scope();
        join_readers(&mut self.readers);
    }

    /// A kill scope of its own.
    pub(super) fn supervise(&mut self) -> R<()> {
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
    pub(super) fn ended(&mut self) -> R<bool> {
        let fed = match &mut self.feeder {
            Some(f) => f.ended()?,
            None => true,
        };
        if self.status.is_none() {
            // "VCEEncC64" on Windows, "vceencc" on Linux
            let name = self.name.to_lowercase();
            let rigaya = name.starts_with("vceencc") || name.starts_with("qsvencc");
            if rigaya && hung(&mut self.closing, lock(&self.tail).iter().any(|l| closing_error(l)), self.ctl.now()) {
                self.ctl.kill_wait(&mut self.child);
            }
            self.status = self.ctl.try_wait(&mut self.child).map_err(|e| Fail::msg(format!("{}: {e}", self.name)))?;
            if self.status.is_some() {
                self.close_scope();
            }
        }
        // ffmpeg ended without waiting for the pictures' end; the script may be long at the next one
        if let (false, true, Some(f)) = (fed, self.status.is_some(), &mut self.feeder) {
            let now = self.ctl.now();
            if now.duration_since(*self.enough.get_or_insert(now)) < Duration::from_secs(2) {
                return Ok(false);
            }
            f.kill();
            f.unwanted = true;
            return f.ended();
        }
        Ok(fed && self.status.is_some())
    }

    /// The rest of the output of a child that ended.
    pub(super) fn join(&mut self) {
        if let Some(f) = &mut self.feeder {
            f.join();
        }
        join_readers(&mut self.readers);
    }

    pub(super) fn poll(&mut self) -> R<bool> {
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

/// Linux: the signal that ended the process.
pub(super) fn signal(status: ExitStatus) -> Option<i32> {
    #[cfg(target_os = "linux")]
    return std::os::unix::process::ExitStatusExt::signal(&status);
    #[cfg(not(target_os = "linux"))]
    {
        let _ = status;
        None
    }
}

/// Runs a task of filter.py that takes no pictures to its end: exit code, standard output (through the file
/// `answer`) and the last line of standard error. What it started ends with it. Linux: a signal's code is minus it.
pub(super) fn run_task(ctl: &Control, cmd: Command, answer: &Path, limit: Duration) -> R<(Option<i32>, String, Option<String>)> {
    run_task_with(ctl, cmd, answer, limit, &mut || {})
}

/// `run_task` that calls `tick` while it waits.
pub(super) fn run_task_with(ctl: &Control, cmd: Command, answer: &Path, limit: Duration, tick: &mut dyn FnMut()) -> R<(Option<i32>, String, Option<String>)> {
    run_task_limited(ctl, cmd, answer, limit, 0, tick).map(|(code, out, said, _)| (code, out, said))
}

/// `run_task_with` whose processes get at most `memory` bytes (0: no limit; only Windows holds them to it, elsewhere
/// the program does); also whether they came close to it, off Windows whether a signal of too little memory ended it.
pub(super) fn run_task_limited(ctl: &Control, mut cmd: Command, answer: &Path, limit: Duration, memory: usize, tick: &mut dyn FnMut()) -> R<(Option<i32>, String, Option<String>, bool)> {
    let out = std::fs::File::create(answer).map_err(|e| Fail::msg(format!("Filters: {e}")))?;
    cmd.stdin(Stdio::null()).stdout(out).stderr(Stdio::piped());
    let mut child = ctl.spawn(cmd, "Filters")?;
    // a kill scope of its own, inside the job's
    #[cfg(windows)]
    let scope = match winjob::Job::new().and_then(|j| j.limit(memory).and_then(|()| j.assign(&child)).map(|()| j)) {
        Ok(j) => j,
        Err(e) => {
            ctl.kill_wait(&mut child);
            // cancelled as it started: it was gone before it could be supervised
            if ctl.cancelled() {
                return Err(Fail::Cancelled);
            }
            return Err(Fail::msg(format!("Cannot supervise Filters: {e}")));
        }
    };
    let tail = Arc::new(Mutex::new(VecDeque::new()));
    let mut readers: Vec<_> = child.stderr.take().map(|e| reader(e, Flavor::Ffmpeg, tail.clone(), Default::default())).into_iter().collect();
    let started = ctl.now();
    let status = loop {
        match ctl.try_wait(&mut child) {
            Ok(Some(s)) => break Ok(s),
            Ok(None) if ctl.cancelled() => break Err(Fail::Cancelled),
            Ok(None) if ctl.now().duration_since(started) >= limit => break Err(Fail::msg(format!("Filters: script: took longer than {} s and was stopped", limit.as_secs()))),
            Ok(None) => {
                tick();
                std::thread::sleep(Duration::from_millis(30));
            }
            Err(e) => break Err(Fail::msg(format!("Filters: {e}"))),
        }
    };
    #[cfg(windows)]
    let full = memory > 0 && scope.peak_memory() >= memory / 10 * 9;
    // the kernel's OOM killer, or a library that gave up at its limit
    #[cfg(not(windows))]
    let full = memory > 0 && status.as_ref().ok().and_then(|&s| signal(s)).is_some_and(|s| [libc::SIGKILL, libc::SIGABRT, libc::SIGSEGV].contains(&s));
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
    let code = status.code().or(signal(status).map(|s| -s));
    Ok((code, std::fs::read_to_string(answer).unwrap_or_default(), said, full))
}

/// Runs what reads a script to its end, in a kill scope of its own, keeping what it wrote.
pub(crate) fn capture_scoped(ctl: &Control, cmd: Command) -> Result<probe::Captured, String> {
    capture_within(ctl, cmd, Duration::MAX, false)
}

/// `capture_scoped` that stops what has not ended after `limit`; `rigaya`: also what hangs on its closing error.
pub(super) fn capture_within(ctl: &Control, mut cmd: Command, limit: Duration, rigaya: bool) -> Result<probe::Captured, String> {
    // the end of it: a script that prints for ever must not fill the memory
    fn drain(mut s: impl Read + Send + 'static, closing: Arc<AtomicBool>) -> (Arc<Mutex<Vec<u8>>>, JoinHandle<()>) {
        let all = Arc::new(Mutex::new(Vec::new()));
        let kept = all.clone();
        let reader = std::thread::spawn(move || {
            let mut buf = [0u8; 8192];
            while let Ok(n @ 1..) = s.read(&mut buf) {
                let mut kept = lock(&kept);
                kept.extend_from_slice(&buf[..n]);
                // the line may come in two reads
                if closing_error(&String::from_utf8_lossy(&kept[kept.len().saturating_sub(n + 64)..])) {
                    closing.store(true, Ordering::Relaxed);
                }
                if kept.len() > 2 << 20 {
                    let over = kept.len() - (1 << 20);
                    kept.drain(..over);
                }
            }
        });
        (all, reader)
    }
    cmd.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
    let cancelled = || "Cancelled".to_string();
    let mut child = match ctl.spawn(cmd, "Script") {
        Ok(c) => c,
        Err(Fail::Cancelled) => return Err(cancelled()),
        Err(Fail::Msg(m) | Fail::Memory(m)) => return Err(m),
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
    let (started, mut seen) = (ctl.now(), None);
    let status = loop {
        match ctl.try_wait(&mut child) {
            Ok(Some(s)) => break Ok(s),
            Ok(None) if ctl.cancelled() => break Err(cancelled()),
            Ok(None) if ctl.now().duration_since(started) >= limit => break Err("took too long".to_string()),
            Ok(None) if rigaya && hung(&mut seen, closing.load(Ordering::Relaxed), ctl.now()) => ctl.kill_wait(&mut child),
            Ok(None) => std::thread::sleep(Duration::from_millis(30)),
            Err(e) => break Err(format!("Script: {e}")),
        }
    };
    #[cfg(windows)]
    drop(scope);
    if status.is_err() {
        ctl.kill_wait(&mut child);
    }
    // the scope closed every copy of the pipes; a group does not hold what left it (setsid), so that is not waited for
    let ended = Instant::now();
    let said = |t: Option<(Arc<Mutex<Vec<u8>>>, JoinHandle<()>)>| {
        t.map_or_else(String::new, |(kept, reader)| {
            while !cfg!(windows) && !reader.is_finished() && ended.elapsed() < Duration::from_secs(2) {
                std::thread::sleep(Duration::from_millis(5));
            }
            if cfg!(windows) || reader.is_finished() {
                let _ = reader.join();
            }
            let kept = lock(&kept);
            String::from_utf8_lossy(&kept).into_owned()
        })
    };
    let (stdout, stderr) = (said(out), said(err));
    let status = status?;
    if ctl.cancelled() {
        return Err(cancelled());
    }
    Ok(probe::Captured { stdout, stderr, code: status.code().unwrap_or(-1), signal: signal(status) })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_lack_of_memory_stops_the_run_for_good() {
        let run = Control::new();
        run.job(1).unwrap();
        run.set_memory_failed();
        assert!(run.memory_failed() && run.stop_after() && run.job(2).is_none());
        // on and off again
        run.toggle_stop_after(1);
        run.toggle_stop_after(1);
        assert!(run.stop_after() && run.job(2).is_none());
    }

    #[test]
    fn a_program_the_processor_cannot_run_is_told_by_its_exit_code() {
        let code = Some(-1073741795);
        assert_eq!(bad_cpu("SvtAv1EncApp", code).as_deref(), Some(NO_SVT));
        assert_eq!(bad_cpu("x265", code), Some(format!("x265 {BAD_CPU}")));
        assert_eq!(bad_cpu("x265", Some(1)), None);
        assert_eq!(bad_cpu("x265", None), None);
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
        let av1 = "GPU #0 (AMD Radeon Graphics) does not support AV1 encoding.";
        let vaapi = ["Failed to load libamfrt64.so.1.", "AMF initialization failed; falling back to VA-API.", av1, "Finished with error in VCEEncC."];
        assert_eq!(telling(vaapi.into_iter()), Some(av1));
        assert_eq!(telling(["fine"].into_iter()), None);
    }

    #[test]
    fn the_font_libass_took_is_kept_and_a_missing_one_told() {
        let (tail, prog) = (Mutex::new(VecDeque::new()), Mutex::new(Prog::default()));
        for l in [
            "[Parsed_ass_3 @ 0000] fontselect: (No Such Font, 400, 0) -> ArialMT, 0, ArialMT",
            "[Parsed_ass_3 @ 0000] fontselect: (A, (B), 700, 100) -> C:\\f, x\\a.ttf, 0, A-Bold",
            "[Parsed_ass_3 @ 0000] fontselect: (No Such Font, 700, 0) -> Arial-BoldMT, 0, Arial-BoldMT",
            "[Parsed_subtitles_3 @ 0000] fontselect: (Other, 400, 0) -> ArialMT, 0, ArialMT",
        ] {
            handle_line(Flavor::Ffmpeg, l, &tail, &prog);
        }
        let got = [("No Such Font", "ArialMT"), ("A, (B)", "A-Bold"), ("Other", "ArialMT")].map(|(a, u)| (a.to_string(), u.to_string()));
        assert_eq!(lock(&prog).fonts, got);
        assert!(lock(&tail).is_empty());
        assert!(missing_font("No Such Font", "ArialMT"));
        assert!(missing_font("Arial Narrow", "ArialMT") && missing_font("Arial Bold", "ArialMT"));
        for (asked, used) in [("Segoe UI", "SegoeUI"), ("Arial", "ArialMT"), ("Arial Black", "Arial-Black"), ("Arial Bold", "Arial-BoldMT"), ("A", "A-Bold")] {
            assert!(!missing_font(asked, used), "{asked}");
        }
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

    /// How many processes have `word` in their command line.
    #[cfg(not(any(windows, target_os = "macos")))]
    fn running(word: &str) -> usize {
        let lines = std::fs::read_dir("/proc").unwrap().flatten().filter_map(|e| std::fs::read(e.path().join("cmdline")).ok());
        lines.filter(|l| l.split(|b| *b == 0).any(|a| a == word.as_bytes())).count()
    }

    #[cfg(target_os = "macos")]
    fn running(word: &str) -> usize {
        let ps = Command::new("ps").args(["-axww", "-o", "command="]).output().unwrap();
        String::from_utf8_lossy(&ps.stdout).lines().filter(|l| l.split_whitespace().any(|a| a == word)).count()
    }

    #[cfg(unix)]
    #[test]
    fn the_watcher_kills_only_the_groups_still_listed() {
        use std::os::unix::process::CommandExt;
        let sleeper = || Command::new("sleep").arg("30").process_group(0).spawn().unwrap();
        let (mut forgotten, mut listed) = (sleeper(), sleeper());
        let mut sh = Command::new("/bin/sh").args(["-c", group::WATCH]).stdin(Stdio::piped()).process_group(0).spawn().unwrap();
        let lines = format!("+ {0}\n+ {1}\n- {0}\n", forgotten.id(), listed.id());
        // closed when written
        sh.stdin.take().unwrap().write_all(lines.as_bytes()).unwrap();
        sh.wait().unwrap();
        let began = Instant::now();
        while listed.try_wait().unwrap().is_none() && began.elapsed() < Duration::from_secs(5) {
            std::thread::sleep(Duration::from_millis(10));
        }
        let (dead, alive) = (listed.try_wait().unwrap(), forgotten.try_wait().unwrap());
        for c in [&mut forgotten, &mut listed] {
            let _ = c.kill();
            let _ = c.wait();
        }
        assert!(dead.is_some() && alive.is_none(), "{dead:?} {alive:?}");
    }

    #[cfg(not(windows))]
    #[test]
    fn a_task_over_its_limit_ends_with_its_children() {
        let dir = make_tmp(&std::env::temp_dir()).unwrap();
        let task = |script: &str, limit| {
            let mut cmd = tools::command(Path::new("sh"));
            cmd.args(["-c", script]);
            run_task(&Control::new(), cmd, &dir.join("answer.txt"), Duration::from_millis(limit))
        };
        let e = task("sleep 4711 & sleep 4711", 500);
        assert!(matches!(&e, Err(Fail::Msg(m)) if m.contains("took longer than")), "{e:?}");
        // and what a task that ends leaves behind
        let e = task("sleep 4711 & echo done", 5000);
        assert!(matches!(&e, Ok((Some(0), said, _)) if said == "done\n"), "{e:?}");
        std::thread::sleep(Duration::from_millis(200));
        assert_eq!(running("4711"), 0);
        remove_tmp(&dir);
    }

    /// What leaves the group and keeps the pipe is not waited for.
    #[cfg(not(windows))]
    #[test]
    fn a_script_s_daemon_does_not_hold_its_answer() {
        let mut cmd = tools::command(Path::new("sh"));
        // macOS has no setsid program
        let daemon = if cfg!(target_os = "macos") { "perl -e 'use POSIX; POSIX::setsid(); exec @ARGV' sleep 6" } else { "setsid sleep 6" };
        cmd.args(["-c", &format!("echo said; {daemon} & sleep 0.2")]);
        let began = Instant::now();
        let c = capture_scoped(&Control::new(), cmd).unwrap();
        assert_eq!((c.stdout.as_str(), c.code), ("said\n", 0));
        assert!(began.elapsed() < Duration::from_secs(5));
    }

    /// A stopped group goes on where it was, whatever ended in it in the meantime.
    #[cfg(not(windows))]
    #[test]
    fn a_stopped_group_goes_on() {
        let mut seen = Vec::new();
        for trap in ["", "trap '' HUP; "] {
            for stop in [100, 130, 160, 190] {
                let mut cmd = Command::new("sh");
                cmd.args(["-c", &format!("{trap}for i in 1 2 3 4 5; do sleep 0.1; done")]);
                let began = Instant::now();
                let mut child = group::spawn(cmd).unwrap();
                std::thread::sleep(Duration::from_millis(stop));
                group::signal(child.id(), libc::SIGSTOP);
                std::thread::sleep(Duration::from_millis(400));
                let early = group::ended(child.id());
                group::signal(child.id(), libc::SIGCONT);
                while !group::ended(child.id()) {
                    std::thread::sleep(Duration::from_millis(10));
                }
                group::forget(child.id());
                seen.push((trap, stop, early, child.wait().unwrap(), began.elapsed()));
            }
        }
        assert!(seen.iter().all(|(_, _, early, status, _)| !early && status.success()), "{seen:#?}");
    }

    #[cfg(not(windows))]
    #[test]
    fn a_paused_task_does_not_run_out_of_time() {
        let dir = make_tmp(&std::env::temp_dir()).unwrap();
        let mut cmd = tools::command(Path::new("sh"));
        cmd.args(["-c", "for i in 1 2 3 4 5 6 7 8; do sleep 0.1; done"]);
        let ctl = Control::new();
        let other = ctl.clone();
        let began = Instant::now();
        let held = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(300));
            other.pause().unwrap();
            std::thread::sleep(Duration::from_millis(2500));
            other.resume();
        });
        let e = run_task(&ctl, cmd, &dir.join("answer.txt"), Duration::from_secs(2));
        held.join().unwrap();
        assert!(matches!(&e, Ok((Some(0), ..))), "{e:?}");
        assert!(began.elapsed() > Duration::from_secs(3), "it went on during the pause");
        remove_tmp(&dir);
    }

    #[test]
    fn a_pause_is_left_out_of_the_clock() {
        let run = Control::new();
        let job = run.job(1).unwrap();
        let wall = Instant::now();
        let before = run.now();
        run.pause().unwrap();
        let at = (run.now(), job.now());
        assert!(job.paused());
        std::thread::sleep(Duration::from_millis(200));
        assert_eq!((run.now(), job.now()), at);
        run.resume();
        assert!(!run.paused() && !job.paused());
        // a job started afterwards reads the same clock
        let next = run.job(2).unwrap();
        for c in [&run, &job, &next] {
            // the 200 ms of the pause are not in it, however slow the machine is
            assert!(c.now().duration_since(before) + Duration::from_millis(200) <= wall.elapsed());
        }
        // a cancel reaches the job at hand and every later one
        run.pause().unwrap();
        run.cancel();
        assert!(next.cancelled() && !next.paused() && run.job(3).unwrap().cancelled());
    }

    #[cfg(windows)]
    #[test]
    fn a_paused_task_does_not_run_out_of_time() {
        let dir = make_tmp(&std::env::temp_dir()).unwrap();
        let mut cmd = tools::command(Path::new("cmd.exe"));
        cmd.args(["/c", "ping", "-n", "4", "127.0.0.1"]);
        let ctl = Control::new();
        let other = ctl.clone();
        let held = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_secs(1));
            other.pause().unwrap();
            std::thread::sleep(Duration::from_secs(5));
            other.resume();
        });
        let e = run_task(&ctl, cmd, &dir.join("answer.txt"), Duration::from_secs(6));
        held.join().unwrap();
        assert!(matches!(&e, Ok((Some(0), ..))), "{e:?}");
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
    fn svt_rate_control_errors_are_noted_and_stay_out_of_the_tail() {
        let tail = Mutex::new(VecDeque::new());
        let prog = Mutex::new(Prog::default());
        handle_line(Flavor::Plain, "Svt[error]: balancing qstep based RC / Frame   3 / Supposedly unreachable code reached (!use_qstep_based_q_calc)", &tail, &prog);
        assert!(lock(&prog).rate_error);
        assert!(lock(&tail).is_empty());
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
