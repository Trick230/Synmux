// TensorRT's install with a fake card, curl, tar and self-test: no network, no NVIDIA card. The ignored test at
// the end unpacks and tests the real wheels, which it takes from build/test/exp/trt/dl.
#![cfg(windows)]
use std::cell::{Cell, RefCell};
use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant};

use synmux_core::convert::run::Control;
use synmux_core::tools::engine::*;
use synmux_core::tools::tensorrt::*;
use synmux_core::tools::Tools;

static N: AtomicU32 = AtomicU32::new(0);

const WHEELS: [&[u8]; 3] = [b"fake libraries", b"fake bindings", b"fake plugin"];
const MARKER: &str = "synmux-tensorrt.txt";
const CARD: &str = "cc=8.9 cuda=13020 device=0 python=cp314";

#[derive(Clone, Copy, PartialEq, Debug)]
enum Stage {
    Card,
    Download,
    Check,
    Unpack,
    Test,
}

struct Fake {
    card: Cell<&'static str>,
    nvidia_card: Cell<bool>,
    space: Cell<u64>,
    /// what curl saves instead of the first wheel
    first: Cell<Option<&'static [u8]>>,
    unsigned: Cell<bool>,
    test_ok: Cell<bool>,
    cancel: Cell<Option<Stage>>,
    calls: RefCell<Vec<String>>,
}

impl Fake {
    fn new() -> Fake {
        Fake {
            card: Cell::new(CARD),
            nvidia_card: Cell::new(true),
            space: Cell::new(u64::MAX),
            first: Cell::new(None),
            unsigned: Cell::new(false),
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
    fn nvenc(&self) -> bool {
        true
    }

    fn free_space(&self, _: &Path) -> Option<u64> {
        Some(self.space.get())
    }

    fn tensorrt_pins(&self) -> [(u64, String); 3] {
        WHEELS.map(|w| (w.len() as u64, sha256_hex(w)))
    }

    fn nvidia(&self, file: &Path) -> bool {
        assert!(file.is_file(), "{file:?}");
        !self.unsigned.get()
    }

    fn run(&self, cmd: Command, _: &str, _: Duration, ctl: &Control) -> Result<Done, Error> {
        let exe = PathBuf::from(cmd.get_program());
        assert!(exe.is_absolute(), "{exe:?}");
        let args: Vec<String> = cmd.get_args().map(|a| a.to_string_lossy().into_owned()).collect();
        let cwd = cmd.get_current_dir().unwrap().to_path_buf();
        match exe.file_stem().and_then(OsStr::to_str).unwrap() {
            "curl" => {
                self.step(Stage::Download, ctl)?;
                let after = |a: &str| args[args.iter().position(|x| x == a).unwrap() + 1].clone();
                let url = args.last().unwrap();
                assert!(url.starts_with("https://"), "{url}");
                let i = if url.contains("cu13-libs") { 0 } else if url.contains("cu13-bindings") { 1 } else { 2 };
                assert_eq!(after("--max-filesize"), WHEELS[i].len().to_string());
                assert_eq!(after("--max-time"), "21600");
                let data = self.first.get().filter(|_| i == 0).unwrap_or(WHEELS[i]);
                std::fs::write(after("-o"), data).unwrap();
                done(0, "")
            }
            "tar" => {
                self.step(Stage::Unpack, ctl)?;
                assert_eq!(args[0], "-xf");
                assert!(cwd.join(&args[1]).is_file(), "{args:?}");
                for member in &args[2..] {
                    let to = cwd.join(member);
                    std::fs::create_dir_all(to.parent().unwrap()).unwrap();
                    std::fs::write(to, "x").unwrap();
                }
                done(0, "")
            }
            "python" => {
                assert_eq!(args[..3], ["-X", "utf8", "-B"]);
                assert!(cmd.get_envs().any(|(k, v)| k.eq_ignore_ascii_case("CUDA_SYNMUX_T") && v.is_none()));
                assert!(Path::new(&args[3]).is_file(), "{args:?}");
                if args[4] == "card" {
                    self.step(Stage::Card, ctl)?;
                    assert!(Path::new(&args[3]).with_file_name("filter.py").is_file());
                    return if self.nvidia_card.get() {
                        done(0, &format!("SYNMUX-RESULT ok {}", self.card.get()))
                    } else {
                        done(0, "SYNMUX-RESULT fail graphics card: RuntimeError: not an NVIDIA card")
                    };
                }
                self.step(Stage::Test, ctl)?;
                assert_eq!(args[4..], ["test", "0"]);
                // only the one builder library, and no wheel is left
                let builders: Vec<String> = std::fs::read_dir(cwd.join("tensorrt_libs"))
                    .unwrap()
                    .flatten()
                    .map(|e| e.file_name().to_string_lossy().into_owned())
                    .filter(|n| n.contains("builder"))
                    .collect();
                assert_eq!(builders, ["nvinfer_builder_resource_sm89_11.dll"]);
                assert!(cwd.join("vapoursynth/plugins/trt/vstrt.dll").is_file() && cwd.join("tensorrt_libs/__init__.py").is_file());
                assert_eq!(std::fs::read_dir(cwd.join("tmp")).unwrap().count(), 0);
                if self.test_ok.get() {
                    done(0, "SYNMUX-RESULT ok")
                } else {
                    done(0, "SYNMUX-RESULT fail run: RuntimeError: wrong pixels")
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
        .join(format!("trt-{name}-{}-{}", std::process::id(), N.fetch_add(1, Ordering::Relaxed)));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// An installed filter engine, as far as Engine::find looks.
fn engine(dir: &Path) -> PathBuf {
    let engine = dir.join("filters").join("20260101-000000");
    std::fs::create_dir_all(&engine).unwrap();
    std::fs::write(engine.join("synmux-engine.txt"), "").unwrap();
    std::fs::write(engine.join("passed"), "version=82\n").unwrap();
    engine
}

/// A tools folder with a fake engine; and its tensorrt folder.
fn tools(name: &str) -> (Tools, PathBuf) {
    std::env::set_var("CUDA_SYNMUX_T", "1");
    let dir = new_folder(name);
    let py = engine(&dir).join("py");
    std::fs::create_dir_all(&py).unwrap();
    std::fs::write(py.join("python.exe"), "x").unwrap();
    (Tools::at(&dir), dir.join("tensorrt"))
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

fn folder(root: &Path, name: &str, files: &[&str]) {
    std::fs::create_dir_all(root.join(name)).unwrap();
    for f in files {
        std::fs::write(root.join(name).join(f), "x").unwrap();
    }
}

fn found(f: &Fake, t: &Tools) -> Option<TensorRt> {
    find_with(f, t, &Control::new())
}

#[test]
fn install_use_and_remove() {
    let (t, root) = tools("ok");
    let f = Fake::new();
    assert_eq!(status_with(&f, &t), Some(State::Absent));
    assert!(found(&f, &t).is_none());
    let mut seen = Vec::new();
    let r = install_with(&f, &t, &Control::new(), &mut |s, p| seen.push((s, p)));
    assert!(matches!(r, Ok(Outcome::Installed { .. })), "{r:?}");
    assert!(seen.windows(2).all(|w| w[0].1 <= w[1].1), "{seen:?}");
    assert_eq!(f.count("Download"), 3);
    assert_eq!(status_with(&f, &t), Some(State::Installed));
    let used = found(&f, &t).unwrap();
    assert!(!used.dir.join("tmp").exists());
    assert_eq!(
        std::fs::read_to_string(used.dir.join("passed")).unwrap(),
        format!("version={VERSION}\ncc=8.9\nbuilder=nvinfer_builder_resource_sm89_11.dll\npython=cp314\n")
    );
    // in use: it stays whole
    assert!(remove(&t).unwrap_err().to_string().contains("in use"));
    assert!(used.dir.join("passed").is_file() && used.dir.join("tensorrt_libs/nvinfer_11.dll").is_file());
    drop(used);
    assert_eq!(remove(&t), Ok(Outcome::UpToDate));
    assert!(folders(&root).is_empty());
    assert_eq!(status_with(&f, &t), Some(State::Absent));
}

#[test]
fn a_card_or_driver_that_cannot_use_it_downloads_nothing() {
    let (t, root) = tools("card");
    let f = Fake::new();
    for (card, why) in [
        ("cc=6.1 cuda=13020 device=0 python=cp314", "not supported by TensorRT"),
        ("cc=8.9 cuda=12090 device=0 python=cp314", "Update the NVIDIA driver first"),
        ("cc=8.9 cuda=13020 device=0 python=cp313", "Python 3.14"),
    ] {
        f.card.set(card);
        let e = install(&f, &t).unwrap_err().to_string();
        assert!(e.contains(why), "{e}");
        let old = why.starts_with("Update").then_some(State::OldDriver { installed: false });
        assert_eq!(status_with(&f, &t), old);
    }
    f.nvidia_card.set(false);
    assert!(install(&f, &t).unwrap_err().to_string().contains("not an NVIDIA card"));
    assert_eq!(status_with(&f, &t), None);
    assert_eq!(f.count("Download"), 0);
    assert!(folders(&root).is_empty());
}

#[test]
fn no_space_stops_before_the_download() {
    let (t, root) = tools("space");
    let f = Fake::new();
    f.space.set(4 << 30);
    assert!(install(&f, &t).unwrap_err().to_string().contains("4.5 GB"));
    assert_eq!(f.count("Download"), 0);
    assert!(folders(&root).is_empty());
}

#[test]
fn a_bad_download_signature_or_self_test_leaves_nothing() {
    let (t, root) = tools("bad");
    for (first, why) in [(b"fake librarieZ".as_slice(), "sha256"), (b"short", "expected size")] {
        let f = Fake::new();
        f.first.set(Some(first));
        let e = install(&f, &t).unwrap_err().to_string();
        assert!(e.contains(why), "{e}");
        assert_eq!(f.count("Unpack"), 0);
    }
    let f = Fake::new();
    f.unsigned.set(true);
    assert!(install(&f, &t).unwrap_err().to_string().contains("not signed by NVIDIA"));
    assert_eq!(f.count("Test"), 0);
    let f = Fake::new();
    f.test_ok.set(false);
    assert!(install(&f, &t).unwrap_err().to_string().contains("wrong pixels"));
    assert!(folders(&root).is_empty());
}

#[test]
fn cancel_at_each_stage_leaves_nothing() {
    let (t, root) = tools("cancel");
    for stage in [Stage::Card, Stage::Download, Stage::Check, Stage::Unpack, Stage::Test] {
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
fn leftovers_are_removed_and_foreign_folders_are_not() {
    let (t, root) = tools("sweep");
    folder(&root, "20260101-000000", &[MARKER]);
    folder(&root, "20260102-000000.del", &[]);
    folder(&root, "20260103-000000", &[MARKER, "passed"]);
    folder(&root, "20260104-000000", &["passed"]);
    folder(&root, "mine", &[MARKER]);
    synmux_core::tools::tensorrt::clean(&t);
    assert_eq!(folders(&root), ["20260103-000000", "20260104-000000", "mine"]);
    remove(&t).unwrap();
    assert_eq!(folders(&root), ["20260104-000000", "mine"]);
}

#[test]
fn another_card_needs_a_new_install() {
    let (t, root) = tools("outdated");
    let f = Fake::new();
    folder(&root, "20260101-000000", &[MARKER, "passed"]);
    assert_eq!(status_with(&f, &t), Some(State::Outdated));
    assert!(found(&f, &t).is_none());
    install(&f, &t).unwrap();
    assert_eq!(folders(&root).len(), 1);
    assert_eq!(status_with(&f, &t), Some(State::Installed));
    f.card.set("cc=12.0 cuda=13020 device=0 python=cp314");
    assert_eq!(status_with(&f, &t), Some(State::Outdated));
    f.card.set("cc=12.0 cuda=12090 device=0 python=cp314");
    assert_eq!(status_with(&f, &t), Some(State::OldDriver { installed: true }));
    f.nvidia_card.set(false);
    assert_eq!(status_with(&f, &t), Some(State::Unusable));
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

#[test]
fn the_streaming_hash_is_the_usual_one() {
    let file = new_folder("hash").join("data");
    for len in [0, 3, 1 << 20, (5 << 19) + 7] {
        let data: Vec<u8> = (0..len).map(|i: usize| (i * 31 % 251) as u8).collect();
        std::fs::write(&file, &data).unwrap();
        assert_eq!(sha256_file(&file, &Control::new()).unwrap(), sha256_hex(&data), "{len}");
    }
    let ctl = Control::new();
    ctl.cancel();
    assert_eq!(sha256_file(&file, &ctl), Err(Error::Cancelled));
}

/// Real everything, but curl: the wheel is taken from disk, as a hard link.
struct FromDisk(PathBuf);

impl Steps for FromDisk {
    fn run(&self, cmd: Command, name: &str, timeout: Duration, ctl: &Control) -> Result<Done, Error> {
        if Path::new(cmd.get_program()).file_stem() != Some(OsStr::new("curl")) {
            return Real.run(cmd, name, timeout, ctl);
        }
        let args: Vec<&OsStr> = cmd.get_args().collect();
        let to = PathBuf::from(args[args.iter().position(|a| *a == "-o").unwrap() + 1]);
        let from = self.0.join(to.file_name().unwrap());
        std::fs::hard_link(from, to).map_err(|e| Error::Failed(e.to_string()))?;
        done(0, "")
    }
}

fn size(dir: &Path) -> u64 {
    std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| match e.metadata() {
            Ok(m) if m.is_dir() => size(&e.path()),
            Ok(m) => m.len(),
            Err(_) => 0,
        })
        .sum()
}

#[test]
#[ignore = "needs an NVIDIA card, the installed engine and the wheels in build/test/exp/trt/dl"]
fn real_unpack_and_self_test() {
    let repo = Path::new(env!("CARGO_MANIFEST_DIR")).ancestors().nth(2).unwrap();
    let wheels = repo.join("build/test/exp/trt/dl");
    let real = Engine::find(&Tools::at(&repo.join("runtime/tools"))).expect("no filter engine");
    let dir = new_folder("real");
    // the installed engine's Python, through a junction: nothing of it is copied or written
    let link = engine(&dir).join("py");
    let target = real.python.parent().unwrap();
    let ok = Command::new("cmd").args(["/c", "mklink", "/J"]).arg(&link).arg(target).output().unwrap();
    assert!(ok.status.success());
    let t = Tools::at(&dir);
    let steps = FromDisk(wheels.clone());

    let started = Instant::now();
    let mut last = String::new();
    let r = install_with(&steps, &t, &Control::new(), &mut |s, _| {
        if s != last {
            println!("{:>7.1}s {s}", started.elapsed().as_secs_f32());
            last = s;
        }
    });
    let used = find_with(&steps, &t, &Control::new());
    if let Some(u) = &used {
        println!("{} bytes on disk in {}", size(&u.dir), u.dir.display());
    }
    let ok = used.is_some();
    drop(used);
    let removed = remove(&t);
    // the junction alone, not what it points at
    std::fs::remove_dir(&link).unwrap();
    assert!(matches!(r, Ok(Outcome::Installed { .. })), "{r:?}");
    assert!(ok);
    assert_eq!(removed, Ok(Outcome::UpToDate));
    assert!(target.join("python.exe").is_file());
    assert_eq!(std::fs::read_dir(&wheels).unwrap().count(), 3);
}
