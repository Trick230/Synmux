// Runs synmux-cli itself on small clips made with the project's ffmpeg. A test is skipped (with a
// message) when a tool it needs is missing. Its settings are always its own, never the user's.
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, Instant};

use synmux::tools::Tools;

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
