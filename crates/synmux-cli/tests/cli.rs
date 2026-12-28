// Runs synmux-cli itself on small clips made with the project's ffmpeg. A test is skipped (with a
// message) when a tool it needs is missing. Its settings are always its own, never the user's.
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, Instant};

use synmux_core::tools::Tools;

static LOCK: Mutex<()> = Mutex::new(());

const CLI: &str = env!("CARGO_BIN_EXE_synmux-cli");
const COPY: &str = "video=copy\naudio=copy\n";

/// A folder of its own, removed at its end, with settings.txt in it.
struct Ctx {
    t: Tools,
    dir: PathBuf,
    _g: MutexGuard<'static, ()>,
}

impl Drop for Ctx {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn ctx(name: &str) -> Option<Ctx> {
    let g = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let t = Tools::find();
    let miss = t.missing_required();
    if !miss.is_empty() {
        eprintln!("SKIP {name}: missing {miss:?}");
        return None;
    }
    let dir = std::env::temp_dir().join(format!("synmux-cli-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    // macOS' temporary folder is behind a link, and the program names the real one
    #[cfg(not(windows))]
    let dir = dir.canonicalize().unwrap();
    let c = Ctx { t, dir, _g: g };
    c.write("settings.txt", COPY);
    Some(c)
}

impl Ctx {
    fn path(&self, name: &str) -> PathBuf {
        name.split('/').fold(self.dir.clone(), |p, n| p.join(n))
    }

    fn text(&self, name: &str) -> String {
        self.path(name).to_string_lossy().into_owned()
    }

    fn write(&self, name: &str, text: &str) -> PathBuf {
        let p = self.path(name);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(&p, text).unwrap();
        p
    }

    fn srt(&self, name: &str, word: &str) {
        self.write(name, &format!("1\n00:00:00,100 --> 00:00:00,900\n{word}\n"));
    }

    fn ffmpeg(&self, args: &[&str]) {
        let o = Command::new(&self.t.ffmpeg).args(["-y", "-hide_banner", "-loglevel", "error", "-nostdin"]).args(args).output().unwrap();
        assert!(o.status.success(), "ffmpeg failed: {}", String::from_utf8_lossy(&o.stderr));
    }

    /// testsrc2 with a tone, x264 and aac.
    fn clip(&self, name: &str, size: &str, seconds: &str) -> PathBuf {
        let p = self.path(name);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        let video = format!("testsrc2=size={size}:rate=24:duration={seconds}");
        let audio = format!("sine=frequency=1000:sample_rate=48000:duration={seconds}");
        self.ffmpeg(&[
            "-f", "lavfi", "-i", &video, "-f", "lavfi", "-i", &audio, "-c:v", "libx264", "-preset", "ultrafast", "-pix_fmt", "yuv420p", "-c:a", "aac",
            &p.to_string_lossy(),
        ]);
        p
    }

    fn small(&self, name: &str) -> PathBuf {
        self.clip(name, "160x90", "1")
    }

    /// What `ffmpeg -i` says about a file.
    fn info(&self, name: &str) -> String {
        let o = Command::new(&self.t.ffmpeg).args(["-hide_banner", "-i"]).arg(self.path(name)).output().unwrap();
        String::from_utf8_lossy(&o.stderr).into_owned()
    }

    fn command(&self, args: &[&str]) -> Command {
        let mut c = Command::new(CLI);
        c.args(args)
            .current_dir(&self.dir)
            .env("SYNMUX_SETTINGS", self.path("settings.txt"))
            .env("SYNMUX_TOOLS", self.t.dir())
            .stdin(Stdio::null());
        c
    }

    /// The exit code, stdout and stderr.
    fn run(&self, args: &[&str]) -> (i32, String, String) {
        said(self.command(args).output().unwrap())
    }

    fn ok(&self, args: &[&str]) -> (String, String) {
        let (code, out, err) = self.run(args);
        assert_eq!(code, 0, "{args:?}: {err}");
        (out, err)
    }

    /// Nothing is started: exit 2, nothing on stdout.
    fn refused(&self, args: &[&str], says: &str) {
        let (code, out, err) = self.run(args);
        assert_eq!((code, out.as_str()), (2, ""), "{args:?}: {err}");
        assert!(err.contains(says), "{args:?}: {err}");
    }

    /// Every file and folder under one, sorted.
    fn files(&self, name: &str) -> Vec<String> {
        fn walk(root: &Path, dir: &Path, to: &mut Vec<String>) {
            for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
                to.push(e.path().strip_prefix(root).unwrap().to_string_lossy().replace('\\', "/"));
                walk(root, &e.path(), to);
            }
        }
        let (root, mut to) = (self.path(name), vec![]);
        walk(&root, &root, &mut to);
        to.sort();
        to
    }
}

fn said(o: Output) -> (i32, String, String) {
    let text = |b: Vec<u8>| String::from_utf8(b).unwrap().replace('\r', "");
    (o.status.code().unwrap_or(-1), text(o.stdout), text(o.stderr))
}

fn lines(paths: &[PathBuf]) -> String {
    paths.iter().map(|p| format!("{}\n", p.display())).collect()
}

#[test]
fn a_file_and_a_folder_with_their_subtitles() {
    let Some(c) = ctx("folder") else { return };
    // two folders with the same names: each video gets its own folder's subtitles
    for (d, word) in [("a", "Alpha"), ("b", "Bravo")] {
        c.small(&format!("{d}/{d}1.mkv"));
        c.small(&format!("{d}/01.mkv"));
        c.srt(&format!("{d}/01.srt"), word);
    }
    c.srt("b/stray.srt", "Stray");
    c.small("one.mkv");
    let (out, err) = c.ok(&["one.mkv", "-o", "out"]);
    assert_eq!(out, lines(&[c.path("out/one.mkv")]));
    assert!(err.starts_with("Convert with last used options\nVideo: copied\nOutput: "), "{err}");
    assert!(err.contains("[1/1] one.mkv\nDone in 0:") && err.ends_with("1 done, 0 failed\n"), "{err}");
    let (out, err) = c.ok(&["a", "b", "--out", "res"]);
    // the second 01 does not replace the first
    let want = ["res/01.mkv", "res/a1.mkv", "res/01 (2).mkv", "res/b1.mkv"].map(|n| c.path(n));
    assert_eq!(out, lines(&want), "{err}");
    assert!(err.contains("no video matches") && err.contains("stray.srt: left out"), "{err}");
    for (file, word) in [("res/01.mkv", "Alpha"), ("res/01 (2).mkv", "Bravo")] {
        c.ffmpeg(&["-i", &c.text(file), "-map", "0:s", "-f", "srt", &c.text("sub.srt")]);
        let text = std::fs::read_to_string(c.path("sub.srt")).unwrap();
        assert!(text.contains(word) && !text.contains("Stray"), "{file}: {text}");
    }
    assert!(!c.info("res/b1.mkv").contains("Subtitle"));
    assert_eq!(c.files("res"), ["01 (2).mkv", "01.mkv", "a1.mkv", "b1.mkv"]);
    // with names the same, --skip-existing would hide one of them
    c.refused(&["a", "b", "-o", "res2", "--skip-existing"], "the same result name");
    assert!(!c.path("res2").exists());
}

#[test]
fn a_second_run_and_a_dry_run() {
    let Some(c) = ctx("again") else { return };
    c.small("in/e1.mkv");
    c.srt("in/e1.en.srt", "Hi");
    let (out, err) = c.ok(&["in", "-o", "out", "--dry-run"]);
    assert_eq!(out, "");
    let line = format!("{} -> {}\n  + {}\n", c.text("in/e1.mkv"), c.text("out/e1.mkv"), c.text("in/e1.en.srt"));
    assert!(err.contains(&line), "{err}");
    assert!(!c.path("out").exists());
    let args = ["in", "-o", "out", "--skip-existing"];
    assert_eq!(c.ok(&args).0, lines(&[c.path("out/e1.mkv")]));
    let (out, err) = c.ok(&args);
    assert_eq!(out, "");
    assert!(err.contains("skipped") && err.ends_with("0 done, 0 failed, 1 skipped\n"), "{err}");
    assert!(c.ok(&["in", "-o", "out", "--skip-existing", "--dry-run"]).1.contains("skip "));
    assert_eq!(c.ok(&["in", "-o", "out", "-q"]).0, lines(&[c.path("out/e1 (2).mkv")]));
    assert_eq!(c.files("out"), ["e1 (2).mkv", "e1.mkv"]);
}

#[test]
fn a_profile_and_what_starts_nothing() {
    let Some(c) = ctx("profile") else { return };
    c.small("in/x.mkv");
    c.write("profiles.txt", "[To MP4]\nvideo=copy\naudio=copy\ncontainer=mp4\n[Other]\nvideo=copy\n");
    c.write("settings.txt", "mode=extract\nvideo=copy\n");
    // the profile alone: Convert, beside the source, whatever the window was left at
    let (out, err) = c.ok(&["-p", "to mp4", "in/x.mkv"]);
    assert_eq!(out, lines(&[c.path("in/x.mp4")]));
    assert!(err.starts_with("Convert with profile \"To MP4\"\n") && err.contains("Output: beside each source"), "{err}");
    assert_eq!(c.ok(&["--profiles"]).0, "To MP4\nOther\n");
    c.refused(&["-p", "nope", "in/x.mkv"], "there are: To MP4, Other");
    c.refused(&["-p", "Other", "gone.mkv"], "does not exist");
    c.refused(&["-p", "Other", "in/x.mkv", "gone.mkv"], "does not exist");
    c.refused(&["-p", "Other", "in"], "give --out");
    c.refused(&["-p", "Other", "in", "-o", "in"], "give --out");
    c.refused(&["-p", "Other", "--out", "  ", "in/x.mkv"], "--out is not a folder");
    c.refused(&["-p", "Other", "-o", "in/x.mkv", "in/x.mkv"], "--out is a file");
    c.refused(&["--skip-existing", "-o", "res", "in/x.mkv"], "converting only");
    c.refused(&["--nope"], "synmux-cli --help");
    c.write("settings.txt", "");
    c.refused(&["in/x.mkv"], "settings.txt is empty");
    std::fs::remove_file(c.path("settings.txt")).unwrap();
    c.refused(&["in/x.mkv"], "there is no settings.txt");
    assert!(!c.path("res").exists() && !c.path("settings.txt").exists());
    assert_eq!(c.files("in"), ["x.mkv", "x.mp4"]);
    // a folder with nothing in it is normal for a scheduled run
    std::fs::create_dir(c.path("empty")).unwrap();
    let (out, err) = c.ok(&["-p", "Other", "empty", "-o", "res"]);
    assert!(out.is_empty() && err.ends_with("nothing to convert\n"), "{err}");
    // Extract prints the folder
    c.write("settings.txt", "mode=extract\nvideo=copy\n");
    assert_eq!(c.ok(&["in/x.mkv", "-o", "tracks"]).0, lines(&[c.path("tracks")]));
    assert!(!c.files("tracks").is_empty());
    assert!(c.ok(&["--help"]).0.contains("--skip-existing"));
    assert!(c.ok(&["-V"]).0.starts_with("synmux-cli "));
}

#[test]
fn one_bad_source_does_not_stop_the_others() {
    let Some(c) = ctx("bad") else { return };
    c.write("in/1.mkv", "not a video");
    c.small("in/2.mkv");
    c.small("in/3.mkv");
    c.write("in/3.srt", "not subtitles");
    let busy = c.small("in/4.mkv");
    c.small("in/5.mkv");
    // open for writing, as a program still copying it would
    let held = cfg!(windows).then(|| std::fs::OpenOptions::new().write(true).open(&busy).unwrap());
    let (code, out, err) = c.run(&["in", "-o", "out"]);
    drop(held);
    assert_eq!(code, 1, "{err}");
    let mut want = vec![c.path("out/2.mkv"), c.path("out/5.mkv")];
    if cfg!(windows) {
        assert!(err.contains("4.mkv is still being written"), "{err}");
    } else {
        want.insert(1, c.path("out/4.mkv"));
    }
    assert_eq!(out, lines(&want), "{err}");
    assert!(err.contains("Failed: 3.srt: "), "{err}");
    assert!(err.contains(&format!("{} done, {} failed", want.len(), 5 - want.len())), "{err}");
}

/// The console events need a console that this process shares with synmux-cli: the test starts itself
/// again with a hidden one (no window shows), and that copy starts synmux-cli in a group of its own.
#[cfg(windows)]
#[test]
fn ctrl_break_stops_and_leaves_no_temporary_folder() {
    use std::os::windows::process::CommandExt;
    use windows_sys::Win32::System::Console::{GenerateConsoleCtrlEvent, CTRL_BREAK_EVENT};
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    const CREATE_NEW_PROCESS_GROUP: u32 = 0x200;
    const INNER: &str = "SYNMUX_CLI_TEST_BREAK";
    let Some(dir) = std::env::var_os(INNER).map(PathBuf::from) else {
        let Some(c) = ctx("break") else { return };
        if !c.t.svtav1.exists() {
            eprintln!("SKIP break: no SVT-AV1");
            return;
        }
        // the slowest preset, so that it is still at work when the event comes
        c.write("settings.txt", "video=svtav1\naudio=copy\nsvtav1.preset=0\nauto_quality=0\n");
        c.clip("in/1.mkv", "640x360", "2");
        c.clip("in/2.mkv", "640x360", "2");
        let o = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "ctrl_break_stops_and_leaves_no_temporary_folder", "--nocapture"])
            .env(INNER, &c.dir)
            .creation_flags(CREATE_NO_WINDOW)
            .output()
            .unwrap();
        let (code, out, err) = said(o);
        assert_eq!(code, 0, "{out}\n{err}");
        assert!(out.contains("1 passed"), "{out}");
        assert!(c.files("out").is_empty(), "{:?}", c.files("out"));
        return;
    };
    let mut cli = Command::new(CLI)
        .args(["in", "-o", "out"])
        .current_dir(&dir)
        .env("SYNMUX_SETTINGS", dir.join("settings.txt"))
        .env("SYNMUX_TOOLS", Tools::find().dir())
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .creation_flags(CREATE_NEW_PROCESS_GROUP)
        .spawn()
        .unwrap();
    let working = || std::fs::read_dir(dir.join("out")).into_iter().flatten().flatten().any(|e| e.file_name().to_string_lossy().starts_with(".synmux-"));
    let start = Instant::now();
    while !working() && start.elapsed() < Duration::from_secs(30) && cli.try_wait().unwrap().is_none() {
        std::thread::sleep(Duration::from_millis(50));
    }
    std::thread::sleep(Duration::from_millis(500));
    let at_work = working() && cli.try_wait().unwrap().is_none();
    let sent = unsafe { GenerateConsoleCtrlEvent(CTRL_BREAK_EVENT, cli.id()) };
    let stop = Instant::now();
    while cli.try_wait().unwrap().is_none() && stop.elapsed() < Duration::from_secs(30) {
        std::thread::sleep(Duration::from_millis(50));
    }
    if cli.try_wait().unwrap().is_none() {
        let _ = cli.kill();
    }
    let (code, out, err) = said(cli.wait_with_output().unwrap());
    assert!(at_work && sent != 0, "not at work or not sent: {err}");
    assert_eq!((code, out.as_str()), (130, ""), "{err}");
    assert!(err.ends_with("Cancelled: 0 done, 0 failed, 2 not done\n"), "{err}");
}

/// Ctrl+C or a request to end cancels as Ctrl+Break does; killed, it takes the encoders with it.
#[cfg(not(windows))]
#[test]
fn a_signal_stops_and_no_encoder_outlives_it() {
    let Some(c) = ctx("signal") else { return };
    c.write("settings.txt", "video=x265\naudio=copy\nx265.preset=9\nauto_quality=0\n");
    c.clip("in/1.mkv", "1280x720", "20");
    // no other test runs an encoder now; one dead that nobody waited for is not at work
    let encoders = || {
        let o = Command::new("ps").args(["-axo", "stat=,comm="]).output().unwrap();
        String::from_utf8_lossy(&o.stdout).lines().filter(|l| !l.starts_with('Z') && l.trim_end().rsplit([' ', '/']).next() == Some("x265")).count()
    };
    for (signal, code) in [("-INT", Some(130)), ("-TERM", Some(130)), ("-KILL", None)] {
        let mut cli = c.command(&["in", "-o", "out"]).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
        let start = Instant::now();
        while encoders() == 0 && start.elapsed() < Duration::from_secs(30) && cli.try_wait().unwrap().is_none() {
            std::thread::sleep(Duration::from_millis(50));
        }
        let at_work = encoders() > 0;
        assert!(Command::new("kill").args([signal, &cli.id().to_string()]).status().unwrap().success());
        let o = cli.wait_with_output().unwrap();
        assert!(at_work, "{signal}: not at work");
        std::thread::sleep(Duration::from_millis(300));
        assert_eq!((o.status.code(), encoders()), (code, 0), "{signal}: {}", String::from_utf8_lossy(&o.stderr));
        if code.is_some() {
            assert!(c.files("out").is_empty(), "{signal}: {:?}", c.files("out"));
        }
    }
}

#[test]
fn what_a_watch_refuses() {
    let Some(c) = ctx("refused") else { return };
    std::fs::create_dir(c.path("in")).unwrap();
    c.write("one.mkv", "x");
    c.refused(&["--watch", "in"], "needs an output folder");
    c.refused(&["--watch", "in", "-o", "in"], "the watched folder itself");
    // the quote cmd leaves at the end of "D:\In\"
    c.refused(&["--watch", "in\"", "-o", "in"], "the watched folder itself");
    c.refused(&["--watch", "none", "-o", "out"], "cannot list");
    c.refused(&["--watch", "in", "-o", "out", "--dry-run"], "cannot be used with --dry-run");
    c.refused(&["--watch", "in", "-o", "out", "one.mkv"], "takes no files or other folders");
    c.refused(&["--watch", "in", "-o", "out", "in"], "takes no files or other folders");
    c.refused(&["--watch", "in", "--watch", "in", "-o", "out"], "given twice");
    assert!(!c.path("out").exists());
    c.write("settings.txt", "mode=extract\nvideo=copy\n");
    c.refused(&["--watch", "in", "-o", "out"], "converting only");
}

/// synmux-cli --watch in a hidden console of its own (see the Ctrl+Break test): this test started
/// again, which sends Ctrl+Break once the file `stop` is there. Its output goes to files.
#[cfg(windows)]
struct Watcher<'a> {
    c: &'a Ctx,
    inner: Option<std::process::Child>,
}

#[cfg(windows)]
impl<'a> Watcher<'a> {
    fn start(c: &'a Ctx) -> Watcher<'a> {
        use std::os::windows::process::CommandExt;
        for f in ["stop", "stdout.txt", "stderr.txt"] {
            let _ = std::fs::remove_file(c.path(f));
        }
        let inner = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "a_watch_converts_what_appears", "--nocapture"])
            .env(WATCH_INNER, &c.dir)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .creation_flags(0x0800_0000) // CREATE_NO_WINDOW
            .spawn()
            .unwrap();
        Watcher { c, inner: Some(inner) }
    }

    fn text(&self, name: &str) -> String {
        std::fs::read_to_string(self.c.path(name)).unwrap_or_default().replace('\r', "")
    }

    fn wait_for(&self, says: &str) {
        let start = Instant::now();
        while !self.text("stderr.txt").contains(says) {
            assert!(start.elapsed() < Duration::from_secs(60), "no \"{says}\": {}", self.text("stderr.txt"));
            std::thread::sleep(Duration::from_millis(100));
        }
    }

    /// Ends it: stdout and stderr.
    fn stop(mut self) -> (String, String) {
        self.c.write("stop", "");
        let (code, out, err) = said(self.inner.take().unwrap().wait_with_output().unwrap());
        assert!(code == 0 && out.contains("1 passed"), "{out}\n{err}\n{}", self.text("stderr.txt"));
        (self.text("stdout.txt"), self.text("stderr.txt"))
    }
}

#[cfg(windows)]
impl Drop for Watcher<'_> {
    fn drop(&mut self) {
        if let Some(mut inner) = self.inner.take() {
            self.c.write("stop", "");
            let _ = inner.wait();
        }
    }
}

#[cfg(windows)]
const WATCH_INNER: &str = "SYNMUX_CLI_TEST_WATCH";

#[cfg(windows)]
fn watch_inner(dir: &Path) {
    use std::os::windows::process::CommandExt;
    use windows_sys::Win32::System::Console::{GenerateConsoleCtrlEvent, CTRL_BREAK_EVENT};
    let file = |n: &str| std::fs::File::create(dir.join(n)).unwrap();
    let mut cli = Command::new(CLI)
        .args(["--watch", "in", "-o", "out"])
        .current_dir(dir)
        .env("SYNMUX_SETTINGS", dir.join("settings.txt"))
        .env("SYNMUX_TOOLS", Tools::find().dir())
        .stdin(Stdio::null())
        .stdout(file("stdout.txt"))
        .stderr(file("stderr.txt"))
        .creation_flags(0x200) // CREATE_NEW_PROCESS_GROUP
        .spawn()
        .unwrap();
    let start = Instant::now();
    while !dir.join("stop").exists() && start.elapsed() < Duration::from_secs(150) && cli.try_wait().unwrap().is_none() {
        std::thread::sleep(Duration::from_millis(50));
    }
    let running = cli.try_wait().unwrap().is_none();
    let sent = unsafe { GenerateConsoleCtrlEvent(CTRL_BREAK_EVENT, cli.id()) };
    let stop = Instant::now();
    while cli.try_wait().unwrap().is_none() && stop.elapsed() < Duration::from_secs(10) {
        std::thread::sleep(Duration::from_millis(50));
    }
    if cli.try_wait().unwrap().is_none() {
        let _ = cli.kill();
    }
    let code = cli.wait().unwrap().code();
    assert!(running && sent != 0, "ended by itself or not sent");
    assert_eq!(code, Some(130));
}

/// Takes about a minute: the watch lists every 5 s and waits 10 s for a file to stay the same.
#[cfg(windows)]
#[test]
fn a_watch_converts_what_appears() {
    use std::io::Write;
    if let Some(dir) = std::env::var_os(WATCH_INNER) {
        return watch_inner(Path::new(&dir));
    }
    let Some(c) = ctx("watch") else { return };
    let a = c.small("in/a.mkv");
    c.srt("in/a.srt", "Hi");
    let whole = std::fs::read(c.clip("whole.mkv", "160x90", "3")).unwrap();
    let originals = [std::fs::read(&a).unwrap(), std::fs::read(c.path("in/a.srt")).unwrap()];
    let w = Watcher::start(&c);
    w.wait_for("Watching ");
    // a copy in progress: it grows every 3 s, closed in between
    for part in whole.chunks(whole.len() / 6 + 1) {
        std::fs::OpenOptions::new().create(true).append(true).open(c.path("in/b.mkv")).unwrap().write_all(part).unwrap();
        assert!(!c.path("out/b.mkv").exists());
        std::thread::sleep(Duration::from_secs(3));
    }
    assert!(!c.path("out/b.mkv").exists(), "{}", w.text("stderr.txt"));
    w.wait_for("[2] b.mkv\nDone in");
    w.wait_for("waiting for new videos");
    let (out, err) = w.stop();
    assert_eq!(out, lines(&[c.path("out/a.mkv"), c.path("out/b.mkv")]), "{err}");
    assert!(err.contains("[1] a.mkv\n  + a.srt\nDone in") && err.ends_with("Cancelled: 2 done, 0 failed\n"), "{err}");
    assert!(c.info("out/a.mkv").contains("Subtitle") && c.info("out/b.mkv").contains("Duration: 00:00:03"));
    assert_eq!(originals, [std::fs::read(&a).unwrap(), std::fs::read(c.path("in/a.srt")).unwrap()]);
    assert_eq!(std::fs::read(c.path("in/b.mkv")).unwrap(), whole);
    assert_eq!(c.files("in"), ["a.mkv", "a.srt", "b.mkv"]);
    assert_eq!(c.files("out"), ["a.mkv", "b.mkv"]);
    // again over the same folders: nothing to do
    let w = Watcher::start(&c);
    w.wait_for("waiting for new videos");
    std::thread::sleep(Duration::from_secs(17));
    let (out, err) = w.stop();
    assert_eq!(out, "", "{err}");
    assert!(err.contains("2 already done\n") && err.ends_with("Cancelled: 0 done, 0 failed\n"), "{err}");
    assert_eq!(c.files("out"), ["a.mkv", "b.mkv"]);
}

// ---------- joining ----------

impl Ctx {
    /// 2 s of a test source at 320x240, 24000/1001, with a tone; `video`: the codec's own options.
    fn part(&self, name: &str, source: &str, video: &[&str]) -> PathBuf {
        let p = self.path(name);
        let picture = format!("{source}=size=320x240:rate=24000/1001:duration=2.002");
        let text = p.to_string_lossy().into_owned();
        let mut args = vec!["-f", "lavfi", "-i", &picture, "-f", "lavfi", "-i", "sine=frequency=500:sample_rate=48000:duration=2", "-threads", "2", "-pix_fmt", "yuv420p"];
        args.extend_from_slice(video);
        args.extend(["-c:a", "aac", &text]);
        self.ffmpeg(&args);
        p
    }

    /// `seconds` of a test source at 320x240 and 25 fps with a tone; `codecs`: both codecs' options.
    fn make(&self, name: &str, source: &str, seconds: &str, codecs: &[&str]) {
        let picture = format!("{source}=size=320x240:rate=25:duration={seconds}");
        let sound = format!("sine=frequency=500:sample_rate=48000:duration={seconds}");
        let text = self.text(name);
        let mut args = vec!["-f", "lavfi", "-i", &picture, "-f", "lavfi", "-i", &sound, "-threads", "2", "-pix_fmt", "yuv420p"];
        args.extend_from_slice(codecs);
        args.push(&text);
        self.ffmpeg(&args);
    }

    /// The hash of every decoded picture.
    fn pictures(&self, name: &str) -> Vec<String> {
        let o = Command::new(&self.t.ffmpeg)
            .args(["-hide_banner", "-loglevel", "error", "-nostdin", "-threads", "2", "-i"])
            .arg(self.path(name))
            .args(["-map", "0:v:0", "-fps_mode", "passthrough", "-f", "framemd5", "-"])
            .output()
            .unwrap();
        let text = String::from_utf8_lossy(&o.stdout).into_owned();
        text.lines().filter(|l| !l.starts_with('#')).filter_map(|l| Some(l.rsplit(',').next()?.trim().to_string())).collect()
    }

    /// The times in seconds of the video's packets, in order of showing.
    fn times(&self, name: &str) -> Vec<f64> {
        let o = Command::new(&self.t.ffmpeg)
            .args(["-hide_banner", "-loglevel", "error", "-nostdin", "-copyts", "-i"])
            .arg(self.path(name))
            .args(["-map", "0:v:0", "-c", "copy", "-f", "framecrc", "-"])
            .output()
            .unwrap();
        let p = synmux_core::convert::trim::parse_packets(&o.stdout[..]);
        let mut t: Vec<f64> = p.iter().map(|p| p.time).collect();
        t.sort_by(f64::total_cmp);
        t
    }

    /// Joins into out/joined.mkv. A result has exactly the parts' pictures; a refusal leaves nothing.
    fn join_is_safe(&self, parts: &[&str]) -> (i32, String) {
        let mut args = vec!["--join", "-o", "out/joined.mkv"];
        args.extend_from_slice(parts);
        let (code, out, err) = self.run(&args);
        if code == 0 {
            assert_eq!(out, lines(&[self.path("out/joined.mkv")]), "{err}");
            let want: Vec<String> = parts.iter().flat_map(|p| self.pictures(p)).collect();
            assert_eq!(self.pictures("out/joined.mkv"), want, "{parts:?}: {err}");
            assert_eq!(self.files("out"), ["joined.mkv"]);
        } else {
            assert_eq!((code, out.as_str()), (1, ""), "{err}");
            assert!(self.files("out").is_empty(), "{:?}", self.files("out"));
        }
        eprintln!("{parts:?}: exit {code}\n{err}");
        (code, err)
    }

    /// The video's times as the MKV has them, in seconds; ffmpeg would mend ones out of order.
    fn stamps(&self, name: &str) -> Vec<f64> {
        let list = self.path("stamps.txt");
        let o = synmux_core::tools::command(&self.t.mkvextract).arg(self.path(name)).arg("timestamps_v2").arg(format!("0:{}", list.display())).output().unwrap();
        assert!(o.status.success());
        let mut t: Vec<f64> = std::fs::read_to_string(&list).unwrap().lines().filter_map(|l| l.parse::<f64>().ok()).map(|ms| ms / 1000.0).collect();
        t.sort_by(f64::total_cmp);
        t
    }

    /// Every picture one frame after the last.
    fn regular(&self, name: &str, frame: f64) {
        let t = self.stamps(name);
        let steps: Vec<f64> = t.windows(2).map(|w| w[1] - w[0]).collect();
        assert!(steps.iter().all(|s| (s - frame).abs() < 0.0025), "{name}: {steps:?}");
    }
}

const X264: &[&str] = &["-c:v", "libx264", "-preset", "ultrafast"];
const X264_AAC: &[&str] = &["-c:v", "libx264", "-preset", "ultrafast", "-c:a", "aac"];

#[test]
fn a_join_keeps_every_picture_and_moves_subtitles_and_chapters() {
    let Some(c) = ctx("join") else { return };
    c.write("meta.txt", ";FFMETADATA1\ntitle=Show\n[CHAPTER]\nTIMEBASE=1/1000\nSTART=0\nEND=2000\ntitle=Start\n");
    for (name, source, word) in [("a.mkv", "testsrc2", "Alpha"), ("b.mkv", "testsrc", "Bravo")] {
        c.srt("s.srt", word);
        c.part("plain.mkv", source, X264);
        c.ffmpeg(&["-i", &c.text("plain.mkv"), "-i", &c.text("s.srt"), "-i", &c.text("meta.txt"), "-map", "0", "-map", "1", "-map_metadata", "2", "-map_chapters", "2", "-c", "copy", &c.text(name)]);
    }
    let before = [std::fs::read(c.path("a.mkv")).unwrap(), std::fs::read(c.path("b.mkv")).unwrap()];
    let (code, err) = c.join_is_safe(&["a.mkv", "b.mkv", "a.mkv"]);
    assert_eq!(code, 0, "{err}");
    c.regular("out/joined.mkv", 1001.0 / 24000.0);
    assert_eq!(c.times("out/joined.mkv").len(), 144);
    c.ffmpeg(&["-i", &c.text("out/joined.mkv"), "-map", "0:s", "-f", "srt", &c.text("all.srt")]);
    let srt = std::fs::read_to_string(c.path("all.srt")).unwrap().replace('\r', "");
    for (at, word) in [("00:00:00,1", "Alpha"), ("00:00:02,1", "Bravo"), ("00:00:04,1", "Alpha")] {
        assert!(srt.lines().zip(srt.lines().skip(1)).any(|(time, text)| time.starts_with(at) && text == word), "{at} {word}: {srt}");
    }
    let o = synmux_core::tools::command(&c.t.mkvextract).arg(c.path("out/joined.mkv")).args(["chapters", "-"]).output().unwrap();
    let xml = String::from_utf8_lossy(&o.stdout).into_owned();
    assert_eq!(xml.matches("<ChapterAtom>").count(), 3, "{xml}");
    for at in ["00:00:00.0", "00:00:02.0", "00:00:04.0"] {
        assert!(xml.contains(&format!("<ChapterTimeStart>{at}")), "{at}: {xml}");
    }
    assert!(c.info("out/joined.mkv").contains("title           : Show"));
    // the name taken: the next one, and the first is untouched
    let first = std::fs::read(c.path("out/joined.mkv")).unwrap();
    let (out, _) = c.ok(&["--join", "-o", "out/joined.mkv", "a.mkv", "b.mkv"]);
    assert_eq!(out, lines(&[c.path("out/joined (2).mkv")]));
    assert_eq!(std::fs::read(c.path("out/joined.mkv")).unwrap(), first);
    assert_eq!(c.files("out"), ["joined (2).mkv", "joined.mkv"]);
    assert_eq!(before, [std::fs::read(c.path("a.mkv")).unwrap(), std::fs::read(c.path("b.mkv")).unwrap()]);
}

#[test]
fn what_a_join_refuses() {
    let Some(c) = ctx("join-refused") else { return };
    c.part("a.mkv", "testsrc2", X264);
    c.small("small.mkv");
    c.refused(&["--join", "-o", "out/j.mkv", "a.mkv"], "at least 2 files");
    c.refused(&["--join", "-o", "out/j.mp4", "a.mkv", "a.mkv"], "ending in .mkv");
    c.refused(&["--join", "-o", "out/j.mkv", "a.mkv", "gone.mkv"], "is not a file");
    c.write("s.vpy", "x");
    c.refused(&["--join", "-o", "out/j.mkv", "a.mkv", "s.vpy"], "a script cannot be joined");
    let (code, err) = c.join_is_safe(&["a.mkv", "small.mkv"]);
    assert!(code == 1 && err.contains("small.mkv: 160x90, the first is 320x240"), "{err}");
    // a file cut off: its header still says 2 s
    let whole = std::fs::read(c.path("a.mkv")).unwrap();
    std::fs::write(c.path("cut.mkv"), &whole[..whole.len() * 2 / 5]).unwrap();
    let (code, err) = c.join_is_safe(&["a.mkv", "cut.mkv"]);
    assert!(code == 1 && err.contains("cut.mkv"), "{err}");
    // ASS with styles of its own
    for (name, size) in [("x.mkv", "20"), ("y.mkv", "30")] {
        let ass = format!("[Script Info]\nScriptType: v4.00+\n\n[V4+ Styles]\nFormat: Name, Fontname, Fontsize\nStyle: Default,Arial,{size}\n\n[Events]\nFormat: Layer, Start, End, Style, Text\nDialogue: 0,0:00:00.10,0:00:00.90,Default,Hi\n");
        c.write("s.ass", &ass);
        c.ffmpeg(&["-i", &c.text("a.mkv"), "-i", &c.text("s.ass"), "-map", "0", "-map", "1", "-c", "copy", &c.text(name)]);
    }
    let (code, err) = c.join_is_safe(&["x.mkv", "y.mkv"]);
    assert!(code == 1 && err.contains("different subtitle styles"), "{err}");
}

#[test]
fn a_join_of_parts_with_headers_of_their_own() {
    let Some(c) = ctx("join-headers") else { return };
    let one = ["-c:v", "libx264", "-preset", "ultrafast", "-x264-params", "repeat-headers=1"];
    let other = ["-c:v", "libx264", "-preset", "ultrafast", "-qp", "30", "-x264-params", "repeat-headers=1:ref=4"];
    c.part("a.mkv", "testsrc2", &one);
    c.part("b.mkv", "testsrc", &other);
    let (code, err) = c.join_is_safe(&["a.mkv", "b.mkv", "a.mkv"]);
    assert_eq!(code, 0, "{err}");
    // without them in band the second part cannot be decoded after the first
    std::fs::remove_dir_all(c.path("out")).unwrap();
    let plain = ["-c:v", "libx264", "-preset", "ultrafast", "-qp", "30", "-x264-params", "ref=4"];
    c.part("c.mkv", "testsrc", &plain);
    let (code, err) = c.join_is_safe(&["a.mkv", "c.mkv"]);
    assert!(code == 1 && err.contains("decoding at the join fails"), "{err}");
}

#[test]
fn a_join_of_hevc_with_different_settings() {
    let Some(c) = ctx("join-hevc") else { return };
    c.part("a.mkv", "testsrc2", &["-c:v", "libx265", "-preset", "ultrafast", "-x265-params", "log-level=error"]);
    c.part("b.mkv", "testsrc", &["-c:v", "libx265", "-preset", "veryfast", "-x265-params", "log-level=error:ref=4:bframes=6:ctu=32"]);
    assert_eq!(c.join_is_safe(&["a.mkv", "b.mkv"]).0, 1);
    let _ = std::fs::remove_dir_all(c.path("out"));
    // the same settings join; different ones too when their headers are in band
    let (code, err) = c.join_is_safe(&["a.mkv", "a.mkv"]);
    assert_eq!(code, 0, "{err}");
    std::fs::remove_dir_all(c.path("out")).unwrap();
    c.part("c.mkv", "testsrc2", &["-c:v", "libx265", "-preset", "ultrafast", "-x265-params", "log-level=error:repeat-headers=1"]);
    c.part("d.mkv", "testsrc", &["-c:v", "libx265", "-preset", "veryfast", "-x265-params", "log-level=error:repeat-headers=1:ref=4:ctu=32"]);
    let (code, err) = c.join_is_safe(&["c.mkv", "d.mkv"]);
    assert_eq!(code, 0, "{err}");
}

#[test]
fn a_join_of_an_open_gop_piece_after_another_part() {
    let Some(c) = ctx("join-gop") else { return };
    let gop = ["-c:v", "libx264", "-preset", "veryfast", "-x264-params", "open-gop=1:keyint=12:min-keyint=12:bframes=3:scenecut=0"];
    c.part("a.mkv", "testsrc", &gop);
    c.part("long.mkv", "testsrc2", &gop);
    c.ffmpeg(&["-ss", "0.5", "-i", &c.text("long.mkv"), "-c", "copy", &c.text("piece.mkv")]);
    let (code, err) = c.join_is_safe(&["a.mkv", "piece.mkv"]);
    assert_eq!(code, 0, "{err}");
}

#[test]
fn a_join_past_a_long_subtitle_and_of_mp4_parts() {
    let Some(c) = ctx("join-ends") else { return };
    c.part("a.mkv", "testsrc2", X264);
    c.write("s.srt", "1\n00:00:01,000 --> 00:00:04,000\nlong\n");
    c.ffmpeg(&["-i", &c.text("a.mkv"), "-i", &c.text("s.srt"), "-map", "0", "-map", "1", "-c", "copy", &c.text("long.mkv")]);
    let (code, err) = c.join_is_safe(&["long.mkv", "long.mkv"]);
    assert_eq!(code, 0, "{err}");
    c.regular("out/joined.mkv", 1001.0 / 24000.0);
    std::fs::remove_dir_all(c.path("out")).unwrap();
    c.part("1.mp4", "testsrc2", X264);
    c.part("2.mp4", "testsrc", X264);
    let (code, err) = c.join_is_safe(&["1.mp4", "2.mp4"]);
    assert_eq!(code, 0, "{err}");
    c.regular("out/joined.mkv", 1001.0 / 24000.0);
}

/// Long GOPs: a TS is sought to any packet, and an AVI's pictures have no times.
#[test]
fn a_join_of_ts_and_xvid_parts_with_long_gops() {
    let Some(c) = ctx("join-long-gop") else { return };
    let x264 = ["-c:v", "libx264", "-preset", "veryfast", "-g", "125", "-c:a", "aac"];
    // macOS' FFmpeg has neither Xvid nor LAME
    let (video, sound) = if cfg!(target_os = "macos") { ("mpeg4", "ac3") } else { ("libxvid", "libmp3lame") };
    let xvid = ["-c:v", video, "-bf", "2", "-g", "250", "-c:a", sound];
    for (ext, codec) in [("ts", &x264[..]), ("avi", &xvid[..])] {
        let parts = [format!("1.{ext}"), format!("2.{ext}")];
        c.make(&parts[0], "testsrc2", "24", codec);
        c.make(&parts[1], "testsrc", "12", codec);
        let (code, err) = c.join_is_safe(&[&parts[0], &parts[1]]);
        assert_eq!(code, 0, "{err}");
        std::fs::remove_dir_all(c.path("out")).unwrap();
    }
}

#[test]
fn a_join_where_reordering_sound_or_tags_differ() {
    let Some(c) = ctx("join-differ") else { return };
    // no B pictures, then B pictures, each with its headers in band
    c.make("b0.mkv", "testsrc2", "2", &["-c:v", "libx264", "-preset", "veryfast", "-bf", "0", "-x264-params", "repeat-headers=1", "-c:a", "aac"]);
    c.make("b3.mkv", "testsrc", "2", &["-c:v", "libx264", "-preset", "veryfast", "-bf", "3", "-x264-params", "repeat-headers=1", "-c:a", "aac"]);
    let (code, err) = c.join_is_safe(&["b0.mkv", "b3.mkv"]);
    assert_eq!(code, 0, "{err}");
    c.regular("out/joined.mkv", 0.04);
    std::fs::remove_dir_all(c.path("out")).unwrap();
    for (name, bits) in [("16.mkv", "s16p"), ("24.mkv", "s32p")] {
        c.make(name, "testsrc2", "2", &["-c:v", "libx264", "-preset", "ultrafast", "-c:a", "alac", "-sample_fmt", bits]);
    }
    let (code, err) = c.join_is_safe(&["16.mkv", "24.mkv"]);
    assert!(code == 1 && err.contains("24.mkv: its sound settings"), "{err}");
    // sound starting 0.8 s before the picture: the picture waits, so the sounds do not overlap
    c.ffmpeg(&["-itsoffset", "0.8", "-f", "lavfi", "-i", "testsrc2=size=320x240:rate=25:duration=2", "-f", "lavfi", "-i", "sine=duration=2.8", "-threads", "2", "-pix_fmt", "yuv420p", "-c:v", "libx264", "-preset", "ultrafast", "-c:a", "aac", &c.text("early.mkv")]);
    let (code, err) = c.join_is_safe(&["early.mkv", "early.mkv"]);
    assert_eq!(code, 0, "{err}");
    let t = c.stamps("out/joined.mkv");
    let longest = t.windows(2).map(|w| w[1] - w[0]).fold(0.0, f64::max);
    assert!((longest - 0.84).abs() < 0.05, "{longest}");
    std::fs::remove_dir_all(c.path("out")).unwrap();
    // a header that says more pictures than there are
    c.make("whole.mkv", "testsrc2", "2", X264_AAC);
    let o = synmux_core::tools::command(&c.t.mkvmerge).args(["-q", "-o"]).arg(c.path("tagged.mkv")).arg(c.path("whole.mkv")).output().unwrap();
    assert!(o.status.success());
    c.ffmpeg(&["-i", &c.text("tagged.mkv"), "-t", "1.5", "-map", "0", "-c", "copy", &c.text("stale.mkv")]);
    let (code, err) = c.join_is_safe(&["stale.mkv", "whole.mkv"]);
    assert!(code == 0 && err.contains("may be damaged or cut"), "{err}");
}

#[cfg(windows)]
#[test]
fn ctrl_break_during_a_join_leaves_nothing() {
    use std::os::windows::process::CommandExt;
    use windows_sys::Win32::System::Console::{GenerateConsoleCtrlEvent, CTRL_BREAK_EVENT};
    const INNER: &str = "SYNMUX_CLI_TEST_JOIN_BREAK";
    let Some(dir) = std::env::var_os(INNER).map(PathBuf::from) else {
        let Some(c) = ctx("join-break") else { return };
        c.clip("in/1.mkv", "320x240", "4");
        let o = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "ctrl_break_during_a_join_leaves_nothing", "--nocapture"])
            .env(INNER, &c.dir)
            .creation_flags(0x0800_0000) // CREATE_NO_WINDOW
            .output()
            .unwrap();
        let (code, out, err) = said(o);
        assert_eq!(code, 0, "{out}\n{err}");
        assert!(out.contains("1 passed"), "{out}");
        assert!(c.files("out").is_empty(), "{:?}", c.files("out"));
        return;
    };
    let mut args = vec!["--join", "-o", "out/j.mkv"];
    args.extend(["in/1.mkv"; 40]);
    let mut cli = Command::new(CLI)
        .args(args)
        .current_dir(&dir)
        .env("SYNMUX_TOOLS", Tools::find().dir())
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .creation_flags(0x200) // CREATE_NEW_PROCESS_GROUP
        .spawn()
        .unwrap();
    let working = || std::fs::read_dir(dir.join("out")).into_iter().flatten().flatten().any(|e| e.file_name().to_string_lossy().starts_with(".synmux-"));
    let start = Instant::now();
    while !working() && start.elapsed() < Duration::from_secs(60) && cli.try_wait().unwrap().is_none() {
        std::thread::sleep(Duration::from_millis(20));
    }
    std::thread::sleep(Duration::from_millis(500));
    let at_work = working() && cli.try_wait().unwrap().is_none();
    let sent = unsafe { GenerateConsoleCtrlEvent(CTRL_BREAK_EVENT, cli.id()) };
    let stop = Instant::now();
    while cli.try_wait().unwrap().is_none() && stop.elapsed() < Duration::from_secs(30) {
        std::thread::sleep(Duration::from_millis(50));
    }
    if cli.try_wait().unwrap().is_none() {
        let _ = cli.kill();
    }
    let (code, out, err) = said(cli.wait_with_output().unwrap());
    assert!(at_work && sent != 0, "not at work or not sent: {err}");
    assert_eq!((code, out.as_str()), (130, ""), "{err}");
    assert!(err.ends_with("Cancelled\n"), "{err}");
}
