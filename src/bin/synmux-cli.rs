// synmux-cli: the window's conversions from a script or a scheduled task. stdout has only the results,
// one path per line; everything else goes to stderr. Nothing here downloads, updates or installs.
use std::io::{IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use synmux::batch::args::{self, Args, Parsed};
use synmux::batch::plan::{self, file_name, read, Source};
use synmux::batch::profiles::Profiles;
use synmux::batch::settings;
use synmux::batch::watch::{self, End, Watch};
use synmux::convert::run::{self, Control};
use synmux::media::files;
use synmux::media::model::{Job, Mode, Options, State, VideoCodec};
use synmux::tools::{engine::Engine, Tools};

const HELP: &str = "synmux-cli [options] <file or folder>...
synmux-cli [options] --watch FOLDER
synmux-cli --join -o RESULT.mkv <file> <file>...
  -p, --profile NAME     use a saved profile
  -o, --out FOLDER       where the results go (made if missing)
      --skip-existing    leave out a source whose result is already there
      --dry-run          say what would be done, do nothing
      --watch FOLDER     convert the videos that appear in the folder, until Ctrl+C
      --profiles         list the saved profiles
      --join             join matching files into one MKV, in the order given, without re-encoding
  -q, --quiet            no progress
  -h, --help
  -V, --version
--  ends the options.

Without --profile: the options the window last saved. With it: the profile alone, on top of the
defaults, and the results beside each source unless --out. A folder needs an output folder.
--watch converts, needs an output folder other than the watched one, and skips existing results.
--join takes files that match (codecs, size, frame rate, tracks); -o is the result, a .mkv file;
an existing name gets \" (2)\". Only -q goes with it.
Exit code: 0 done, 1 a source failed, 2 nothing was started, 130 cancelled.";

static CONTROL: OnceLock<Control> = OnceLock::new();
/// Whether there is something a cancel has to wait for: a job, or a script being read.
static RUNNING: AtomicBool = AtomicBool::new(false);

/// Errors are ignored: a closed pipe must not stop a run.
fn out(line: impl std::fmt::Display) {
    let _ = writeln!(std::io::stdout(), "{line}");
}

/// The text on stderr, with the progress line over which it may be written.
struct Screen {
    console: bool,
    drawn: usize, // columns of the progress line on screen
    at: Option<Instant>,
}

impl Screen {
    fn clear(&mut self) {
        if self.drawn > 0 {
            let _ = write!(std::io::stderr(), "\r{:1$}\r", "", self.drawn);
            self.drawn = 0;
        }
    }

    fn say(&mut self, line: impl std::fmt::Display) {
        self.clear();
        let _ = writeln!(std::io::stderr(), "{line}");
    }

    /// Rewrites the progress line, about 4 times a second at most.
    fn progress(&mut self, line: impl FnOnce() -> String) {
        if !self.console || self.at.is_some_and(|t| t.elapsed() < Duration::from_millis(250)) {
            return;
        }
        self.at = Some(Instant::now());
        let room = width() - 1;
        let (mut cut, mut n) = (String::new(), 0);
        for c in line().chars() {
            if n + columns(c) > room {
                break;
            }
            n += columns(c);
            cut.push(c);
        }
        let _ = write!(std::io::stderr(), "\r{cut}{:1$}", "", self.drawn.saturating_sub(n));
        let _ = std::io::stderr().flush();
        self.drawn = n; // what was beyond is blank now
    }
}

/// The columns a character takes: 2 for East Asian wide ones and emoji, by plain ranges.
fn columns(c: char) -> usize {
    match u32::from(c) {
        0x1100..=0x115F | 0x2E80..=0x303E | 0x3041..=0x33FF | 0x3400..=0x4DBF | 0x4E00..=0x9FFF | 0xA000..=0xA4CF => 2,
        0xAC00..=0xD7A3 | 0xF900..=0xFAFF | 0xFE30..=0xFE4F | 0xFF00..=0xFF60 | 0xFFE0..=0xFFE6 => 2,
        0x1F300..=0x1F64F | 0x1F680..=0x1F6FF | 0x1F900..=0x1F9FF | 0x20000..=0x3FFFD => 2,
        _ => 1,
    }
}

#[cfg(windows)]
fn width() -> usize {
    use windows_sys::Win32::System::Console::{GetConsoleScreenBufferInfo, GetStdHandle, CONSOLE_SCREEN_BUFFER_INFO, STD_ERROR_HANDLE};
    // SAFETY: plain data that the call fills
    let mut info: CONSOLE_SCREEN_BUFFER_INFO = unsafe { std::mem::zeroed() };
    if unsafe { GetConsoleScreenBufferInfo(GetStdHandle(STD_ERROR_HANDLE), &mut info) } == 0 {
        return 80;
    }
    (i32::from(info.srWindow.Right) - i32::from(info.srWindow.Left) + 1).max(1) as usize
}

#[cfg(not(windows))]
fn width() -> usize {
    // SAFETY: a zeroed struct that the call fills
    unsafe {
        let mut size: libc::winsize = std::mem::zeroed();
        match libc::ioctl(libc::STDERR_FILENO, libc::TIOCGWINSZ, &mut size) {
            0 if size.ws_col > 0 => size.ws_col.into(),
            _ => 80,
        }
    }
}

/// Ctrl+C, Ctrl+Break and the console's end cancel the run. With no job to end, the keys leave at once.
#[cfg(windows)]
fn handle_ctrl() {
    use windows_sys::Win32::System::Console::{SetConsoleCtrlHandler, CTRL_BREAK_EVENT, CTRL_C_EVENT};
    unsafe extern "system" fn handler(event: u32) -> i32 {
        let key = matches!(event, CTRL_C_EVENT | CTRL_BREAK_EVENT);
        if key && !RUNNING.load(Ordering::SeqCst) {
            let _ = writeln!(std::io::stderr(), "Cancelled");
            std::process::exit(130);
        }
        if let Some(c) = CONTROL.get() {
            c.cancel();
        }
        if !key {
            // the process ends when this returns, or when main does; Windows gives 5 s
            std::thread::sleep(Duration::from_secs(4));
        }
        1
    }
    // SAFETY: the handler only uses what is safe to use from another thread
    unsafe { SetConsoleCtrlHandler(Some(handler), 1) };
}

#[cfg(not(windows))]
fn handle_ctrl() {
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
            if !RUNNING.load(Ordering::SeqCst) {
                let _ = writeln!(std::io::stderr(), "Cancelled");
                std::process::exit(130);
            }
            if let Some(c) = CONTROL.get() {
                c.cancel();
            }
        }
    });
}

fn clock(seconds: u64) -> String {
    match seconds / 3600 {
        0 => format!("{}:{:02}", seconds / 60, seconds % 60),
        h => format!("{h}:{:02}:{:02}", seconds / 60 % 60, seconds % 60),
    }
}

/// Says when a folder the results go to has temporary folders of an earlier run; they are left alone.
fn warn_left_over(screen: &mut Screen, sources: &[Source], o: &Options) {
    let out = o.out_dir.trim();
    let mut folders: Vec<&Path> = match out.is_empty() {
        true => sources.iter().filter_map(|s| s.path.parent()).collect(),
        false => vec![Path::new(out)],
    };
    folders.sort();
    folders.dedup();
    for f in folders {
        let entries = std::fs::read_dir(f).into_iter().flatten().flatten();
        if entries.into_iter().any(|e| e.file_name().to_string_lossy().starts_with(".synmux-") && e.path().is_dir()) {
            screen.say(format_args!("warning: {} has .synmux-* folders left over", f.display()));
        }
    }
}

fn list_profiles(screen: &mut Screen) -> Result<i32, String> {
    let file = settings::read_paths().1.ok_or("there is no place for profiles.txt")?;
    let profiles = Profiles::load(&file)?;
    if profiles.names().is_empty() {
        screen.say("no profiles saved");
    }
    profiles.names().into_iter().for_each(out);
    Ok(0)
}

/// Err: nothing was started.
fn run(a: Args, screen: &mut Screen) -> Result<i32, String> {
    if a.profiles {
        return list_profiles(screen);
    }
    let tools = Tools::find();
    let missing = tools.missing_required();
    if !missing.is_empty() {
        return Err(format!("missing tools: {}", missing.join(", ")));
    }
    if a.join {
        return join(&tools, &a, screen);
    }
    let (settings_file, profiles_file) = settings::read_paths();
    let (mut options, named) = plan::options(a.profile.as_deref(), settings_file.as_deref(), profiles_file.as_deref())?;
    options.out_dir = plan::out_dir(a.out.as_deref(), &options.out_dir)?;
    let folder = Some(PathBuf::from(&options.out_dir)).filter(|_| !options.out_dir.is_empty());
    let mode = if options.mode == Mode::Extract { "Extract" } else { "Convert" };
    screen.say(format_args!("{mode} with {named}"));
    if options.mode == Mode::Convert {
        let video = if options.video == VideoCodec::Copy { "copied" } else { options.video.label() };
        screen.say(format_args!("Video: {video}"));
    }
    match &folder {
        Some(f) => screen.say(format_args!("Output: {}", f.display())),
        None => screen.say("Output: beside each source"),
    }
    let found = plan::sources(&a.paths, folder.as_deref())?;
    for w in &found.warnings {
        screen.say(format_args!("warning: {w}"));
    }
    let sources = found.sources;
    if a.skip_existing {
        plan::check_skip(&sources, &options)?;
    }
    let engine = Engine::find(&tools).map(|e| e.ort);
    run::make_ready(&tools, &mut options, engine).map_err(|e| e.message())?;
    if let Some(dir) = &a.watch {
        let watch = Watch::new(Path::new(plan::unquoted(dir)), &options)?;
        warn_left_over(screen, &[], &options);
        return Ok(watch_folder(&tools, watch, &options, a.quiet, screen));
    }
    if sources.is_empty() {
        screen.say("nothing to convert");
        return Ok(0);
    }
    if let Some(f) = &folder {
        if !a.dry_run {
            std::fs::create_dir_all(f).map_err(|e| format!("cannot make the output folder: {e}"))?;
        }
    }
    warn_left_over(screen, &sources, &options);
    if a.dry_run {
        plan::dry_run(&sources, &options, a.skip_existing).iter().for_each(|l| screen.say(l));
        return Ok(0);
    }
    Ok(convert(&tools, &sources, &options, &a, screen))
}

/// Runs a job with its progress line.
#[allow(clippy::too_many_arguments)]
fn run_shown(tools: &Tools, job: &Job, options: &Options, taken: &[PathBuf], control: &Control, head: &str, quiet: bool, screen: &mut Screen) -> State {
    run::run_job(tools, job, options, taken, control, &mut |stage, progress, run::Speed { fps, left }| {
        if quiet {
            return;
        }
        screen.progress(|| {
            let mut line = format!("{head}  {stage}  {}%", (progress * 100.) as u32);
            if fps > 0. {
                line += &format!("  {fps:.0} fps");
            }
            if let Some(left) = left {
                line += &format!("  {} left", clock(left as u64));
            }
            line
        });
    })
}

fn say_done(screen: &mut Screen, quiet: bool, of: &str, seconds: u64, note: &str, output: &Path) {
    screen.clear();
    if !quiet {
        screen.say(format_args!("Done in {}", clock(seconds)));
    }
    if !note.is_empty() {
        screen.say(format_args!("{of}{note}"));
    }
    out(output.display());
}

/// Converts what the watch finds, one source at a time, until a cancel. The exit code.
fn watch_folder(tools: &Tools, mut watch: Watch, options: &Options, quiet: bool, screen: &mut Screen) -> i32 {
    let control = CONTROL.get_or_init(Control::new);
    let (dir, output) = watch.folders();
    let (dir, output) = (dir.to_path_buf(), output.to_path_buf());
    screen.say(format_args!("Watching {}, Ctrl+C ends it", dir.display()));
    let (mut done, mut failed, mut noted) = (0, 0, 0);
    let mut said = String::new(); // the last state
    let mut counted = false;
    while !control.cancelled() {
        let began = Instant::now();
        let listing = watch::list(&dir, &output);
        let now = Instant::now();
        let step = watch.step(listing, began, now, &watch::free);
        if !counted && step.already_done > 0 {
            counted = true;
            if !quiet {
                screen.say(format_args!("{} already done", step.already_done));
            }
        }
        step.notes.iter().for_each(|n| screen.say(n));
        let state = match (&step.unreadable, step.copying) {
            (Some(e), _) => format!("{e}: trying again"),
            (None, 0) => "waiting for new videos".into(),
            (None, n) => format!("{n} still being copied"),
        };
        if step.ready.is_empty() && state != said {
            if !quiet || step.unreadable.is_some() {
                screen.say(&state);
            }
            said = state;
        }
        for r in step.ready {
            if control.cancelled() {
                break;
            }
            // one that changed since it was found goes back to the watch
            if !r.unchanged() || !watch.readable() {
                watch.ended(&r, End::Again);
                continue;
            }
            let head = format!("[{}] {}", done + failed + 1, file_name(&r.source.path));
            if !quiet {
                screen.say(&head);
            }
            // as in a run: else a cancel leaves at once, also while a folder that is gone blocks
            RUNNING.store(files::script_format(&r.source.path).is_some(), Ordering::SeqCst);
            let job = read(tools, &r.source, control);
            if control.cancelled() {
                break;
            }
            let (state, how) = match job {
                Ok(job) => {
                    if !quiet {
                        r.source.extras.iter().for_each(|e| screen.say(format_args!("  + {}", file_name(e))));
                    }
                    RUNNING.store(true, Ordering::SeqCst);
                    let state = run_shown(tools, &job, options, &[], control, &head, quiet, screen);
                    RUNNING.store(false, Ordering::SeqCst);
                    watch::settle(state, || r.changed(), || watch.readable())
                }
                Err(error) => {
                    RUNNING.store(false, Ordering::SeqCst);
                    let how = if !r.unchanged() || !watch.readable() { End::Again } else { End::Failed };
                    (State::Failed { error }, Some(how))
                }
            };
            screen.clear();
            let of = if quiet { format!("{head}: ") } else { String::new() };
            if matches!(how, Some(End::Again)) {
                let why = match &state {
                    State::Failed { error } => format!(": {error}"),
                    _ => String::new(),
                };
                screen.say(format_args!("{of}not converted, will be tried again{why}"));
            } else {
                match state {
                    State::Done { output, seconds, note } => {
                        done += 1;
                        noted += usize::from(!note.is_empty());
                        say_done(screen, quiet, &of, seconds.into(), &note, &output);
                    }
                    State::Failed { error } => {
                        failed += 1;
                        screen.say(format_args!("{of}Failed: {error}"));
                    }
                    _ => break,
                }
            }
            if let Some(how) = how {
                watch.ended(&r, how);
            }
        }
        // while idle a cancel is waited for, so that the totals are said
        RUNNING.store(true, Ordering::SeqCst);
        let next = Instant::now() + Duration::from_secs(5);
        while !control.cancelled() && Instant::now() < next {
            std::thread::sleep(Duration::from_millis(100));
        }
        RUNNING.store(false, Ordering::SeqCst);
    }
    let mut last = format!("Cancelled: {done} done, {failed} failed");
    if noted > 0 {
        last += &format!(", {noted} with notes");
    }
    screen.say(last);
    130
}

/// Joins the files, in the order given. Err: nothing was started; else the exit code.
fn join(tools: &Tools, a: &Args, screen: &mut Screen) -> Result<i32, String> {
    let paths: Vec<&Path> = a.paths.iter().map(Path::new).collect();
    for p in &paths {
        if !p.is_file() {
            return Err(format!("{} is not a file", p.display()));
        }
        if files::script_format(p).is_some() {
            return Err(format!("{}: a script cannot be joined", p.display()));
        }
    }
    let result = PathBuf::from(a.out.clone().unwrap_or_default());
    if result.is_dir() {
        return Err("with --join, -o is a file, not a folder".into());
    }
    let control = CONTROL.get_or_init(Control::new);
    let ended = |screen: &mut Screen, code: i32, why: String| {
        screen.clear();
        screen.say(why);
        code
    };
    let mut parts = Vec::new();
    for p in &paths {
        let read = synmux::media::probe::probe(tools, p);
        if control.cancelled() {
            return Ok(ended(screen, 130, "Cancelled".into()));
        }
        match read {
            Ok(media) => parts.push(media),
            Err(error) => return Ok(ended(screen, 1, format!("Failed: {}: {error}", file_name(p)))),
        }
    }
    RUNNING.store(true, Ordering::SeqCst);
    let state = run::join(tools, &parts, &result, control, &mut |stage, progress, _| {
        if !a.quiet {
            screen.progress(|| format!("Joining  {stage}  {}%", (progress * 100.) as u32));
        }
    });
    RUNNING.store(false, Ordering::SeqCst);
    Ok(match state {
        State::Done { output, seconds, note } => {
            say_done(screen, a.quiet, "", seconds.into(), &note, &output);
            0
        }
        State::Failed { error } => ended(screen, 1, format!("Failed: {error}")),
        _ => ended(screen, 130, "Cancelled".into()),
    })
}

/// One source at a time, each read right before its turn. The exit code.
fn convert(tools: &Tools, sources: &[Source], options: &Options, a: &Args, screen: &mut Screen) -> i32 {
    let control = CONTROL.get_or_init(Control::new);
    let total = sources.len();
    let (mut done, mut failed, mut skipped, mut noted) = (0, 0, 0, 0);
    let mut taken: Vec<PathBuf> = vec![];
    for (i, source) in sources.iter().enumerate() {
        if control.cancelled() {
            break;
        }
        let name = file_name(&source.path);
        let head = format!("[{}/{total}] {name}", i + 1);
        if let Some(there) = a.skip_existing.then(|| plan::existing(&source.path, options)).flatten() {
            screen.say(format_args!("{head}: skipped, {} is there", there.display()));
            skipped += 1;
            continue;
        }
        if !a.quiet {
            screen.say(&head);
        }
        // reading a script runs it, with files of its own to remove
        RUNNING.store(files::script_format(&source.path).is_some(), Ordering::SeqCst);
        let job = read(tools, source, control);
        // a probe does not hear a cancel: whatever it gave, this source was not done
        if control.cancelled() {
            break;
        }
        let state = match job {
            Ok(job) => {
                if !a.quiet {
                    source.extras.iter().for_each(|e| screen.say(format_args!("  + {}", file_name(e))));
                }
                RUNNING.store(true, Ordering::SeqCst);
                run_shown(tools, &job, options, &taken, control, &head, a.quiet, screen)
            }
            Err(error) => State::Failed { error },
        };
        RUNNING.store(false, Ordering::SeqCst);
        // with no start line, what is said has to name its source
        let of = if a.quiet { format!("{head}: ") } else { String::new() };
        match state {
            State::Done { output, seconds, note } => {
                done += 1;
                noted += usize::from(!note.is_empty());
                say_done(screen, a.quiet, &of, seconds.into(), &note, &output);
                taken.push(output);
            }
            State::Failed { error } => {
                failed += 1;
                screen.say(format_args!("{of}Failed: {error}"));
            }
            _ => break,
        }
    }
    let cancelled = control.cancelled();
    let mut last = format!("{done} done, {failed} failed");
    for (n, what) in [(skipped, "skipped"), (noted, "with notes"), (total - done - failed - skipped, "not done")] {
        if n > 0 {
            last += &format!(", {n} {what}");
        }
    }
    screen.say(if cancelled { format!("Cancelled: {last}") } else { last });
    match (cancelled, failed) {
        (true, _) => 130,
        (false, 0) => 0,
        _ => 1,
    }
}

fn main() {
    let mut screen = Screen { console: std::io::stderr().is_terminal(), drawn: 0, at: None };
    let code = match args::parse(std::env::args_os().skip(1)) {
        Ok(Parsed::Help) => {
            out(HELP);
            0
        }
        Ok(Parsed::Version) => {
            out(concat!("synmux-cli ", env!("CARGO_PKG_VERSION")));
            0
        }
        Ok(Parsed::Run(a)) => {
            // before anything that takes time; a cancel then stops at the first source
            CONTROL.get_or_init(Control::new);
            handle_ctrl();
            run(a, &mut screen).unwrap_or_else(|e| {
                screen.say(format_args!("synmux-cli: {e}"));
                2
            })
        }
        Err(e) => {
            screen.say(format_args!("synmux-cli: {e}\nsynmux-cli --help"));
            2
        }
    };
    std::process::exit(code);
}
