// PyTorch models' install with a fake curl, unpacking (tar, or pytorch.py off Windows) and self-test: no network. The ignored test at the end does the real
// one, with the wheels kept in build/test/exp/pth/dl (the missing ones are downloaded).
#![cfg(any(windows, all(target_os = "linux", target_arch = "x86_64")))]
use std::cell::{Cell, RefCell};
use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant};

use synmux_core::convert::run::Control;
use synmux_core::tools::engine::*;
use synmux_core::tools::pytorch::*;
use synmux_core::tools::pytorch::status;
use synmux_core::tools::Tools;

static N: AtomicU32 = AtomicU32::new(0);

const WHEEL: &[u8] = b"fake wheel";
const MARKER: &str = "synmux-pytorch.txt";

#[derive(Clone, Copy, PartialEq, Debug)]
enum Stage {
    Download,
    Check,
    Unpack,
    Test,
}

struct Fake {
    space: Cell<u64>,
    /// what curl saves instead of the first wheel
    first: Cell<Option<&'static [u8]>>,
    test_ok: Cell<bool>,
    cancel: Cell<Option<Stage>>,
    calls: RefCell<Vec<String>>,
}

impl Fake {
    fn new() -> Fake {
        Fake {
            space: Cell::new(u64::MAX),
            first: Cell::new(None),
            test_ok: Cell::new(true),
            cancel: Cell::new(None),
            calls: RefCell::new(Vec::new()),
        }
    }

    fn count(&self, what: &str) -> usize {
        self.calls.borrow().iter().filter(|c| *c == what).count()
    }

    fn step(&self, stage: Stage, ctl: &Control) -> Result<(), Error> {
        self.calls.borrow_mut().push(format!("{stage:?}"));
        if self.cancel.get() == Some(stage) {
            ctl.cancel();
            return Err(Error::Cancelled);
        }
        Ok(())
    }
}

fn done(code: i32, stdout: &str) -> Result<Done, Error> {
    Ok(Done { code: Some(code), stdout: stdout.into(), stderr: String::new() })
}

impl Steps for Fake {
    fn free_space(&self, _: &Path) -> Option<u64> {
        Some(self.space.get())
    }

    fn pytorch_pins(&self) -> Vec<(u64, String)> {
        vec![(WHEEL.len() as u64, sha256_hex(WHEEL)); pins().len()]
    }

    fn run(&self, cmd: Command, _: &str, _: Duration, ctl: &Control) -> Result<Done, Error> {
        let exe = PathBuf::from(cmd.get_program());
        // off Windows the system's curl is found in the PATH
        assert!(exe.is_absolute() || !cfg!(windows) && exe == Path::new("curl"), "{exe:?}");
        let args: Vec<String> = cmd.get_args().map(|a| a.to_string_lossy().into_owned()).collect();
        let cwd = cmd.get_current_dir().unwrap().to_path_buf();
        match exe.file_stem().and_then(OsStr::to_str).unwrap() {
            "curl" => {
                let first = self.count("Download") == 0;
                self.step(Stage::Download, ctl)?;
                let after = |a: &str| args[args.iter().position(|x| x == a).unwrap() + 1].clone();
                let url = args.last().unwrap();
                let torch = !cfg!(windows) && url.starts_with("https://download-r2.pytorch.org/whl/cpu/torch");
                assert!((url.starts_with("https://files.pythonhosted.org/") || torch) && url.ends_with(".whl"), "{url}");
                assert_eq!(after("--max-filesize"), WHEEL.len().to_string());
                assert_eq!(Path::new(&after("-o")).file_name().unwrap(), url.rsplit('/').next().unwrap());
                std::fs::write(after("-o"), self.first.get().filter(|_| first).unwrap_or(WHEEL)).unwrap();
                done(0, "")
            }
            "tar" => {
                self.step(Stage::Unpack, ctl)?;
                assert_eq!(args[0], "-xf");
                assert!(cwd.join(&args[1]).is_file(), "{args:?}");
                let out = ["--exclude", "torch/include/*", "--exclude", "torch/lib/*.lib", "--exclude", "torch/bin/*", "--exclude", "*.data/*"];
                assert_eq!(args[2..], out);
                std::fs::write(cwd.join("unpacked"), "x").unwrap();
                done(0, "")
            }
            "python" => {
                // off Windows the engine's command isolates it: no ._pth file does there
                let isolated: &[&str] = if cfg!(windows) { &["-X", "utf8", "-I", "-B"] } else { &["-I", "-X", "utf8", "-I", "-B"] };
                let (first, args) = args.split_at(isolated.len());
                assert_eq!(first, isolated);
                assert!(cmd.get_envs().any(|(k, v)| k.eq_ignore_ascii_case("TORCH_SYNMUX_T") && v.is_none()));
                assert!(Path::new(&args[0]).is_file(), "{args:?}");
                if !cfg!(windows) {
                    let env = |name: &str| cmd.get_envs().find(|e| e.0 == name).map(|e| e.1.map(OsStr::to_os_string));
                    assert_eq!(env("OPENBLAS_NUM_THREADS"), Some(Some("1".into())));
                    assert_eq!(env("LD_LIBRARY_PATH"), Some(None));
                    assert_eq!(env("TMPDIR"), Some(Some(cwd.join("tmp").into_os_string())));
                }
                if !cfg!(windows) && args[1] == "unpack" {
                    self.step(Stage::Unpack, ctl)?;
                    assert!(cwd.join("tmp").join(&args[2]).is_file(), "{args:?}");
                    std::fs::write(cwd.join("unpacked"), "x").unwrap();
                    return done(0, "SYNMUX-RESULT ok");
                }
                assert_eq!(args[1..], ["test"]);
                self.step(Stage::Test, ctl)?;
                // no wheel is left
                assert_eq!(std::fs::read_dir(cwd.join("tmp")).unwrap().count(), 0);
                if self.test_ok.get() {
                    done(0, "SYNMUX-RESULT ok")
                } else {
                    done(0, "SYNMUX-RESULT fail convert: RuntimeError: broken")
                }
            }
            other => panic!("unexpected {other}"),
        }
    }
}

fn new_folder(name: &str) -> PathBuf {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).ancestors().nth(2).unwrap()
        .join("build")
        .join("test")
        .join(format!("pth-{name}-{}-{}", std::process::id(), N.fetch_add(1, Ordering::Relaxed)));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// An installed filter engine, as far as Engine::find looks.
fn engine(dir: &Path, passed: &str) -> PathBuf {
    let engine = dir.join("filters").join("20260101-000000");
    std::fs::create_dir_all(&engine).unwrap();
    std::fs::write(engine.join("synmux-engine.txt"), "").unwrap();
    std::fs::write(engine.join("passed"), passed).unwrap();
    engine
}

/// A fake engine in `dir`, with Python 3.14 and the plugin for AI models.
fn fake_engine(dir: &Path) {
    let py = engine(dir, "version=82\nort=1\n").join("py");
    std::fs::create_dir_all(&py).unwrap();
    if cfg!(windows) {
        std::fs::write(py.join("python.exe"), "x").unwrap();
        std::fs::write(py.join("python314.dll"), "x").unwrap();
    } else {
        std::fs::create_dir_all(py.join("bin")).unwrap();
        std::fs::write(py.join("bin").join("python"), "x").unwrap();
        std::fs::create_dir_all(py.join("lib").join("python3.14")).unwrap();
    }
}

/// A tools folder with a fake engine; and its pytorch folder.
fn tools(name: &str) -> (Tools, PathBuf) {
    std::env::set_var("TORCH_SYNMUX_T", "1");
    let dir = new_folder(name);
    fake_engine(&dir);
    (Tools::at(&dir), dir.join("pytorch"))
}

fn install(f: &Fake, t: &Tools) -> Result<Outcome, Error> {
    install_with(f, t, &Control::new(), &mut |_, _| {})
}

/// The folders in `root` but the scripts'.
fn folders(root: &Path) -> Vec<String> {
    let mut v: Vec<String> = std::fs::read_dir(root)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.path().is_dir())
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| n != "scripts")
        .collect();
    v.sort();
    v
}

fn folder(root: &Path, name: &str, passed: &str) {
    std::fs::create_dir_all(root.join(name)).unwrap();
    std::fs::write(root.join(name).join(MARKER), "").unwrap();
    std::fs::write(root.join(name).join("passed"), passed).unwrap();
}

#[test]
fn install_use_and_remove() {
    let (t, root) = tools("ok");
    let f = Fake::new();
    assert_eq!(status(&t), Some(State::Absent));
    assert!(find(&t).is_none());
    let mut seen = Vec::new();
    let r = install_with(&f, &t, &Control::new(), &mut |s, p| seen.push((s, p)));
    assert!(matches!(r, Ok(Outcome::Installed { .. })), "{r:?}");
    assert!(seen.windows(2).all(|w| w[0].1 <= w[1].1), "{seen:?}");
    assert_eq!((f.count("Download"), f.count("Unpack"), f.count("Test")), (19, 19, 1));
    assert_eq!(status(&t), Some(State::Installed));
    let used = find(&t).unwrap();
    assert!(!used.dir.join("tmp").exists());
    assert_eq!(std::fs::read_to_string(used.dir.join("passed")).unwrap(), format!("version={VERSION}\npython=cp314\n"));
    // in use: it stays whole
    assert!(remove(&t).unwrap_err().to_string().contains("in use"));
    assert!(used.dir.join("passed").is_file() && used.dir.join("unpacked").is_file());
    drop(used);
    assert_eq!(remove(&t), Ok(Outcome::UpToDate));
    assert!(folders(&root).is_empty());
    assert_eq!(status(&t), Some(State::Absent));
}

#[test]
fn no_space_or_too_long_a_path_stops_before_the_download() {
    let (t, root) = tools("space");
    let f = Fake::new();
    f.space.set(1 << 30);
    assert!(install(&f, &t).unwrap_err().to_string().contains("1.5 GB"));
    assert_eq!(f.count("Download"), 0);
    assert!(folders(&root).is_empty());

    // only Windows has a short limit for a path
    if !cfg!(windows) {
        return;
    }
    let dir = new_folder("long").join("x".repeat(120));
    fake_engine(&dir);
    let f = Fake::new();
    assert!(install(&f, &Tools::at(&dir)).unwrap_err().to_string().contains("too long"));
    assert!(f.calls.borrow().is_empty() && !dir.join("pytorch").exists());
}

#[test]
fn a_bad_download_or_self_test_keeps_what_was_there() {
    let (t, root) = tools("bad");
    install(&Fake::new(), &t).unwrap();
    let old = folders(&root);
    for (first, why) in [(b"fake wheeZ".as_slice(), "sha256"), (b"short", "expected size")] {
        let f = Fake::new();
        f.first.set(Some(first));
        let e = install(&f, &t).unwrap_err().to_string();
        assert!(e.contains(why), "{e}");
        assert_eq!(f.count("Unpack"), 0);
    }
    let f = Fake::new();
    f.test_ok.set(false);
    assert!(install(&f, &t).unwrap_err().to_string().contains("failed at convert"));
    assert_eq!(folders(&root), old);
    assert_eq!(status(&t), Some(State::Installed));
}

#[test]
fn cancel_at_each_stage_leaves_nothing() {
    let (t, root) = tools("cancel");
    for stage in [Stage::Download, Stage::Check, Stage::Unpack, Stage::Test] {
        let f = Fake::new();
        f.cancel.set(Some(stage));
        let ctl = Control::new();
        let r = install_with(&f, &t, &ctl, &mut |s, _| {
            // the hashing runs no child: cancelled when it starts
            if stage == Stage::Check && s == "Checking the download" {
                ctl.cancel();
            }
        });
        assert_eq!(r, Err(Error::Cancelled), "{stage:?}");
        assert!(folders(&root).is_empty(), "{stage:?}");
    }
}

#[test]
fn another_version_or_engine() {
    let (t, root) = tools("outdated");
    folder(&root, "20260101-000000", "version=1\npython=cp314\n");
    assert_eq!(status(&t), Some(State::Outdated));
    assert!(find(&t).is_none());
    install(&Fake::new(), &t).unwrap();
    assert_eq!(folders(&root).len(), 1);
    assert_eq!(status(&t), Some(State::Installed));
    let engine_dir = t.dir().join("filters").join("20260101-000000");
    if cfg!(windows) {
        std::fs::remove_file(engine_dir.join("py").join("python314.dll")).unwrap();
    } else {
        std::fs::remove_dir(engine_dir.join("py").join("lib").join("python3.14")).unwrap();
    }
    assert_eq!(status(&t), Some(State::Unusable));
    assert!(install(&Fake::new(), &t).unwrap_err().to_string().contains("Python 3.14"));
    std::fs::write(engine_dir.join("passed"), "version=82\n").unwrap();
    assert_eq!(status(&t), Some(State::Unusable));
    remove(&t).unwrap();
    assert_eq!(status(&t), None);
}

#[test]
fn another_operation_makes_it_busy() {
    let (t, root) = tools("busy");
    std::fs::create_dir_all(&root).unwrap();
    let lock = std::fs::File::create(root.join("busy")).unwrap();
    lock.try_lock().unwrap();
    let f = Fake::new();
    assert_eq!(install(&f, &t), Ok(Outcome::Busy));
    assert_eq!(remove(&t), Ok(Outcome::Busy));
    assert!(f.calls.borrow().is_empty());
}

/// Real everything, but a wheel already kept is taken from disk, as a hard link; a downloaded one is kept.
struct Kept(PathBuf);

impl Steps for Kept {
    fn run(&self, cmd: Command, name: &str, timeout: Duration, ctl: &Control) -> Result<Done, Error> {
        if Path::new(cmd.get_program()).file_stem() != Some(OsStr::new("curl")) {
            return Real.run(cmd, name, timeout, ctl);
        }
        let args: Vec<&OsStr> = cmd.get_args().collect();
        let to = PathBuf::from(args[args.iter().position(|a| *a == "-o").unwrap() + 1]);
        let kept = self.0.join(to.file_name().unwrap());
        if kept.is_file() {
            std::fs::hard_link(kept, to).map_err(|e| Error::Failed(e.to_string()))?;
            return done(0, "");
        }
        let r = Real.run(cmd, name, timeout, ctl)?;
        if r.code == Some(0) {
            std::fs::hard_link(to, kept).map_err(|e| Error::Failed(e.to_string()))?;
        }
        Ok(r)
    }
}

/// Bytes and longest path below `base`.
fn size(dir: &Path, base: &Path) -> (u64, usize) {
    std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| match e.metadata() {
            Ok(m) if m.is_dir() => size(&e.path(), base),
            Ok(m) => (m.len(), e.path().strip_prefix(base).unwrap().as_os_str().len()),
            Err(_) => (0, 0),
        })
        .fold((0, 0), |a, b| (a.0 + b.0, a.1.max(b.1)))
}

#[test]
#[ignore = "needs the installed engine, and the network unless the wheels are in build/test/exp/pth/dl"]
fn real_install_and_self_test() {
    let repo = Path::new(env!("CARGO_MANIFEST_DIR")).ancestors().nth(2).unwrap();
    let wheels = repo.join("build").join("test").join("exp").join("pth").join("dl");
    let tools = std::env::var_os("SYNMUX_TOOLS").map(PathBuf::from).unwrap_or_else(|| repo.join("runtime").join("tools"));
    let real = Engine::find(&Tools::at(&tools)).expect("no filter engine");
    let dir = wheels.with_file_name("install");
    std::fs::create_dir_all(&wheels).unwrap();
    // the installed engine's Python, through a junction (a link off Windows): nothing of it is copied or written
    let link = engine(&dir, "version=82\nort=1\n").join("py");
    let target = real.dir.join("py");
    #[cfg(windows)]
    {
        let ok = Command::new("cmd").args(["/c", "mklink", "/J"]).arg(&link).arg(&target).output().unwrap();
        assert!(ok.status.success());
    }
    #[cfg(not(windows))]
    {
        // fake_engine's folders are not there in a fresh engine()
        let _ = std::fs::remove_file(&link);
        std::os::unix::fs::symlink(&target, &link).unwrap();
    }
    let t = Tools::at(&dir);

    let started = Instant::now();
    let mut last = String::new();
    let r = install_with(&Kept(wheels), &t, &Control::new(), &mut |s, _| {
        if s != last {
            println!("{:>7.1}s {s}", started.elapsed().as_secs_f32());
            last = s;
        }
    });
    let state = status(&t);
    let used = find(&t);
    if let Some(u) = &used {
        let (bytes, longest) = size(&u.dir, &u.dir);
        println!("{bytes} bytes on disk in {}, longest path {longest}", u.dir.display());
        if cfg!(windows) {
            assert_eq!(longest, LONGEST);
        }
    }
    let ok = used.is_some();
    drop(used);
    let removed = remove(&t);
    let after = status(&t);
    // the junction alone, not what it points at
    if cfg!(windows) {
        std::fs::remove_dir(&link).unwrap();
    } else {
        std::fs::remove_file(&link).unwrap();
    }
    assert!(matches!(r, Ok(Outcome::Installed { .. })), "{r:?}");
    assert!(ok);
    assert_eq!(state, Some(State::Installed));
    assert_eq!(removed, Ok(Outcome::UpToDate));
    assert_eq!(after, Some(State::Absent));
    assert!(target.join(if cfg!(windows) { "python.exe" } else { "bin/python" }).is_file());
}
