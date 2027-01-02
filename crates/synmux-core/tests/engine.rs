// The filter engine with fake curl, tar, pip, python, vspipe and ffmpeg: no network. The ignored test at the
// end does the real install into a new folder under build/test.
#![cfg(any(windows, target_os = "linux", target_os = "macos"))]
use std::cell::{Cell, RefCell};
use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant};

use synmux_core::tools::engine::*;
use synmux_core::convert::run::Control;
use synmux_core::tools::Tools;
use synmux_core::tools::updates::Status;

static N: AtomicU32 = AtomicU32::new(0);

const FFMPEG: &str = if cfg!(windows) { "ffmpeg/ffmpeg.exe" } else { "ffmpeg/ffmpeg" };
const SITE: &str = if cfg!(windows) { "py/Lib/site-packages/vapoursynth" } else { "py/lib/python3.14/site-packages/vapoursynth" };

const NCNN_SHA256: &str = "a87d642169c9ff60e80bff54c178991943e3ec4403dca111558dc38702969e44";
const OPENVINO_SHA256: &str = if cfg!(windows) {
    "df7f1f8284934263e8070d93490037d2541d074462dd6f97359aec1a883e5a0a"
} else {
    "360661ad0684ba4f76eab72cd9677a04bad80d49f07a12575f5aaf6ed8180d34"
};
/// The files of OpenVINO's Windows plugin, beside vsov.dll, that stay in the engine.
const OPENVINO_KEPT: [&str; 5] =
    ["openvino.dll", "openvino_c.dll", "openvino_intel_cpu_plugin.dll", "openvino_onnx_frontend.dll", "tbb12.dll"];

const PIP: &[u8] = b"fake pip";
const ZIP: &[u8] = b"fake python";
const VCRT: &[u8] = b"fake vcrt";
const VCRT_FILE: &str = "msvc_runtime-14.51.36231-cp314-cp314-win_amd64.whl";
const DLLS: [&str; 8] = [
    "msvcp140.dll", "msvcp140_1.dll", "msvcp140_2.dll", "msvcp140_atomic_wait.dll", "msvcp140_codecvt_ids.dll",
    "vcruntime140.dll", "vcruntime140_1.dll", "vcruntime140_threads.dll",
];

const NAMES: &[&str] = &[
    "vapoursynth", "vsjetpack", "scipy", "vapoursynth-bestsource", "vapoursynth-bm3d", "vapoursynth-bm3dvk2", "vapoursynth-znedi3", "vapoursynth-nnedi3vk",
    "vapoursynth-eedi3vk2", "dfttest2", "vapoursynth-descale", "vapoursynth-resize2", "vapoursynth-edgemasks", "vapoursynth-hysteresis",
    "vapoursynth-sangnom", "vapoursynth-awarp", "vapoursynth-fmtconv", "vapoursynth-mvutensils", "vapoursynth-vivtc",
    "vapoursynth-dmetrics", "vapoursynth-bwdif", "vapoursynth-deblock", "vapoursynth-zsmooth", "vs-placebo", "vsnoise", "platformdirs",
    "vapoursynth-vszipcu", "vapoursynth-vszip", "vapoursynth-mlrt-ort",
];

#[derive(Clone, Copy, PartialEq, Debug)]
enum Test {
    Pass,
    Report,
    Crash,
    Timeout,
    VspipeFails,
    ShortOutput,
    #[cfg_attr(not(windows), allow(dead_code))]
    NoDll,
    #[cfg_attr(not(windows), allow(dead_code))]
    VspipeNoDll,
}

struct Fake {
    test: Cell<Test>,
    names_ok: Cell<bool>,
    /// The PC has a DirectX 12 card.
    card: Cell<bool>,
    names_timeout: Cell<bool>,
    hold_tmp: Cell<bool>,
    held: RefCell<Option<std::fs::File>>,
    gpu_ok: Cell<bool>,
    ov_ok: Cell<bool>,
    /// what the Vulkan test finds; None: it fails
    vulkan: Cell<Option<&'static str>>,
    /// what the CUDA test finds; None: it fails
    cuda: Cell<Option<&'static str>>,
    starts: Cell<bool>,
    offline: Cell<bool>,
    bad_zip: Cell<bool>,
    bad_vcrt: Cell<bool>,
    /// a DLL whose signature is refused
    unsigned: Cell<Option<&'static str>>,
    cancel_at_install: Cell<bool>,
    patch: Cell<u32>,
    listed: Cell<bool>,
    version: Cell<u32>,
    calls: RefCell<Vec<String>>,
}

impl Fake {
    fn new() -> Fake {
        Fake {
            test: Cell::new(Test::Pass),
            names_ok: Cell::new(true),
            card: Cell::new(true),
            names_timeout: Cell::new(false),
            hold_tmp: Cell::new(false),
            held: RefCell::new(None),
            gpu_ok: Cell::new(true),
            ov_ok: Cell::new(true),
            vulkan: Cell::new(Some("")),
            cuda: Cell::new(Some("vulkan= cpu=")),
            starts: Cell::new(true),
            offline: Cell::new(false),
            bad_zip: Cell::new(false),
            bad_vcrt: Cell::new(false),
            unsigned: Cell::new(None),
            cancel_at_install: Cell::new(false),
            patch: Cell::new(11),
            listed: Cell::new(true),
            version: Cell::new(1),
            calls: RefCell::new(Vec::new()),
        }
    }

    fn count(&self, what: &str) -> usize {
        self.calls.borrow().iter().filter(|c| *c == what).count()
    }

    fn log(&self, what: &str) {
        self.calls.borrow_mut().push(what.into());
    }
}

fn y4m(path: &Path, frames: usize) {
    let mut data = b"YUV4MPEG2 C420p10 W320 H240 F24:1 Ip A0:0\n".to_vec();
    for _ in 0..frames {
        data.extend_from_slice(b"FRAME\n");
        data.resize(data.len() + 320 * 240 * 3, 0);
    }
    std::fs::write(path, data).unwrap();
}

fn done(code: i32, stdout: &str) -> Result<Done, Error> {
    Ok(Done { code: Some(code), stdout: stdout.into(), stderr: if code == 0 { String::new() } else { "boom".into() } })
}

impl Steps for Fake {
    fn pip_sha256(&self) -> String {
        sha256_hex(PIP)
    }

    fn vcrt_sha256(&self) -> String {
        sha256_hex(VCRT)
    }

    fn microsoft(&self, file: &Path) -> bool {
        assert!(file.is_file(), "{file:?}");
        self.unsigned.get().is_none_or(|d| !file.ends_with(d))
    }

    fn card(&self) -> bool {
        self.card.get()
    }

    fn run(&self, cmd: Command, _: &str, _: Duration, ctl: &Control) -> Result<Done, Error> {
        let exe = cmd.get_program().to_owned();
        let exe = Path::new(&exe);
        assert!(exe.is_absolute() || (cfg!(not(windows)) && (exe == Path::new("curl") || exe == Path::new("tar"))), "{exe:?}");
        let args: Vec<String> = cmd.get_args().map(|a| a.to_string_lossy().into_owned()).collect();
        let has = |a: &str| args.iter().any(|x| x == a);
        let after = |a: &str| args[args.iter().position(|x| x == a).unwrap() + 1].clone();
        let env = |k: &str| cmd.get_envs().find(|(n, _)| n.eq_ignore_ascii_case(k)).and_then(|(_, v)| v).map(PathBuf::from);
        let temp = env("TEMP").unwrap();
        assert_eq!(env("TMP"), Some(temp.clone()));
        match exe.file_stem().and_then(OsStr::to_str).unwrap() {
            "curl" => {
                assert_eq!(args[0], "-q");
                let url = args.last().unwrap();
                let to = PathBuf::from(after("-o"));
                if self.offline.get() {
                    return done(6, "");
                }
                let n = self.patch.get();
                if url.ends_with("/latest-release.json") {
                    self.log("api-releases");
                    std::fs::write(to, format!(r#"{{"tag":"202612{n}"}}"#)).unwrap();
                } else if url.ends_with("/SHA256SUMS") {
                    self.log("api-files");
                    assert!(url.contains(&format!("/202612{n}/")), "{url}");
                    let sha = if self.listed.get() { sha256_hex(ZIP) } else { "-".into() };
                    let system = if cfg!(target_os = "macos") { "aarch64-apple-darwin" } else { "x86_64-unknown-linux-gnu" };
                    std::fs::write(to, format!("{sha}  cpython-3.14.{n}+202612{n}-{system}-install_only_stripped.tar.gz\n")).unwrap();
                } else if url.contains("release_file") {
                    self.log("api-files");
                    let sha = if self.listed.get() { sha256_hex(ZIP) } else { String::new() };
                    let zip = format!("https://www.python.org/ftp/python/3.14.{n}/python-3.14.{n}-embed-amd64.zip");
                    std::fs::write(to, format!(r#"[{{"url":"{zip}","sha256_sum":"{sha}"}}]"#)).unwrap();
                } else if url.contains("/release/") {
                    self.log("api-releases");
                    std::fs::write(to, format!(r#"[{{"name":"Python 3.14.{n}","resource_uri":"https://x/release/5/"}}]"#)).unwrap();
                } else if url.ends_with(VCRT_FILE) {
                    self.log("get-vcrt");
                    std::fs::write(to, if self.bad_vcrt.get() { b"other".as_slice() } else { VCRT }).unwrap();
                } else if url.ends_with(".whl") {
                    self.log("get-pip");
                    std::fs::write(to, PIP).unwrap();
                } else {
                    self.log("get-python");
                    std::fs::write(to, if self.bad_zip.get() { b"other".as_slice() } else { ZIP }).unwrap();
                }
                done(0, "")
            }
            "tar" => {
                let cwd = cmd.get_current_dir().unwrap();
                if cwd.ends_with("vcrt") {
                    self.log("tar-vcrt");
                    assert!(cwd.join(&args[1]).is_file(), "{args:?}");
                    assert_eq!(args.len(), 2 + DLLS.len());
                    for (member, dll) in args[2..].iter().zip(DLLS) {
                        assert_eq!(member, &format!("msvc_runtime-14.51.36231.data/data/Scripts/{dll}"));
                        std::fs::create_dir_all(cwd.join(member).parent().unwrap()).unwrap();
                        std::fs::write(cwd.join(member), "vcrt").unwrap();
                    }
                    return done(0, "");
                }
                self.log("tar");
                assert!(cwd.ends_with("py"));
                if cfg!(not(windows)) {
                    assert_eq!(args, ["-xzf", "../tmp/py.zip", "--strip-components=1", "--no-same-owner"]);
                    std::fs::create_dir(cwd.join("bin")).unwrap();
                    std::fs::write(cwd.join("bin/python"), "x").unwrap();
                    return done(0, "");
                }
                assert_eq!(args, ["-xf", "..\\tmp\\py.zip"]);
                for file in ["python.exe", "vcruntime140.dll", "vcruntime140_1.dll"] {
                    std::fs::write(cwd.join(file), "x").unwrap();
                }
                done(0, "")
            }
            "ffmpeg" => {
                std::fs::write(args.last().unwrap(), "clip").unwrap();
                done(0, "")
            }
            "vspipe" => {
                self.log("vspipe");
                y4m(Path::new(args.last().unwrap()), 8);
                if self.test.get() == Test::VspipeNoDll {
                    return done(0xC000_0135_u32 as i32, "");
                }
                done(if self.test.get() == Test::VspipeFails { 1 } else { 0 }, "")
            }
            "python" => {
                let first: &[&str] = if cfg!(windows) { &["-X", "utf8", "-B"] } else { &["-I", "-X", "utf8", "-B"] };
                assert_eq!(args[..first.len()], *first);
                if has("install") {
                    assert!(has("--isolated") && has("--no-input"));
                    assert_eq!(env("PIP_CONFIG_FILE"), Some(if cfg!(windows) { "nul" } else { "/dev/null" }.into()));
                    if has("--dry-run") {
                        self.log("resolve");
                        assert!(has("--ignore-installed"));
                        assert_eq!(after("--uploaded-prior-to"), "P3D");
                        let v = self.version.get();
                        let mut items: Vec<String> = NAMES
                            .iter()
                            .map(|n| {
                                format!(
                                    r#"{{"download_info":{{"url":"https://files.pythonhosted.org/{n}.whl","archive_info":{{"hashes":{{"sha256":"{}"}}}}}},"is_direct":false,"metadata":{{"name":"{n}","version":"{v}"}}}}"#,
                                    "c".repeat(64)
                                )
                            })
                            .collect();
                        if cfg!(target_os = "linux") {
                            items.push(format!(
                                r#"{{"download_info":{{"url":"https://files.pythonhosted.org/ncnn.whl","archive_info":{{"hashes":{{"sha256":"{NCNN_SHA256}"}}}}}},"is_direct":false,"metadata":{{"name":"vapoursynth-mlrt-ncnn","version":"17.1.2"}}}}"#
                            ));
                        }
                        if cfg!(target_os = "linux") || cfg!(windows) && !self.card.get() {
                            items.push(format!(
                                r#"{{"download_info":{{"url":"https://files.pythonhosted.org/ov.whl","archive_info":{{"hashes":{{"sha256":"{OPENVINO_SHA256}"}}}}}},"is_direct":false,"metadata":{{"name":"vapoursynth-mlrt-ov","version":"17.1.1"}}}}"#
                            ));
                        }
                        std::fs::write(after("--report"), format!(r#"{{"install":[{}]}}"#, items.join(","))).unwrap();
                    } else {
                        self.log("install");
                        assert!(has("--require-hashes") && has("--no-deps"));
                        let dir = cmd.get_current_dir().unwrap();
                        let site = dir.join(SITE);
                        std::fs::create_dir_all(&site).unwrap();
                        std::fs::write(site.join(if cfg!(windows) { "vspipe.exe" } else { "vspipe" }), "x").unwrap();
                        std::fs::write(site.join("a.pdb"), "x").unwrap();
                        if cfg!(target_os = "linux") {
                            std::fs::create_dir_all(site.join("plugins")).unwrap();
                            std::fs::write(site.join("plugins/libvsncnn.so"), "x").unwrap();
                            std::fs::create_dir_all(site.join("plugins/ov")).unwrap();
                            std::fs::write(site.join("plugins/ov/libvsov.so"), "x").unwrap();
                        }
                        if cfg!(windows) && !self.card.get() {
                            std::fs::create_dir_all(site.join("plugins/ov/vsov")).unwrap();
                            for file in ["manifest.vs", "vsov.dll", "vsov/cache.json", "vsov/openvino_intel_gpu_plugin.dll"] {
                                std::fs::write(site.join("plugins/ov").join(file), "x").unwrap();
                            }
                            for file in OPENVINO_KEPT {
                                std::fs::write(site.join("plugins/ov/vsov").join(file), "x").unwrap();
                            }
                        }
                        if self.cancel_at_install.get() {
                            ctl.cancel();
                            return Err(Error::Cancelled);
                        }
                    }
                    return done(0, "");
                }
                if has("-c") {
                    self.log("starts");
                    return done(if self.starts.get() { 0 } else { 1 }, "");
                }
                if has("names") {
                    self.log("names");
                    if self.names_timeout.get() {
                        return Err(Error::Failed("Checking the engine took too long".into()));
                    }
                    return done(0, if self.names_ok.get() { "SYNMUX-RESULT ok version=82" } else { "SYNMUX-RESULT fail plugins: x" });
                }
                if has("gpu") {
                    self.log("gpu");
                    if self.hold_tmp.get() {
                        #[cfg(windows)]
                        {
                            use std::os::windows::fs::OpenOptionsExt;
                            let mut o = std::fs::OpenOptions::new();
                            *self.held.borrow_mut() = Some(o.write(true).create(true).share_mode(0).open(temp.join("held")).unwrap());
                        }
                        // gone is what cannot be removed there
                        #[cfg(not(windows))]
                        std::fs::remove_dir_all(&temp).unwrap();
                    }
                    return if self.gpu_ok.get() { done(0, "SYNMUX-RESULT ok") } else { Err(Error::Failed("timeout".into())) };
                }
                if has("ov") {
                    self.log("ov");
                    return if self.ov_ok.get() { done(0, "SYNMUX-RESULT ok") } else { done(-4, "") };
                }
                if has("vulkan") {
                    self.log("vulkan");
                    return match self.vulkan.get() {
                        Some(v) => done(0, &format!("SYNMUX-RESULT ok vulkan={v}")),
                        None => Err(Error::Failed("timeout".into())),
                    };
                }
                if has("cuda") {
                    self.log("cuda");
                    return match self.cuda.get() {
                        Some(v) => done(0, &format!("SYNMUX-RESULT ok {v}")),
                        None => Err(Error::Failed("timeout".into())),
                    };
                }
                self.log("selftest");
                let out = PathBuf::from(args.last().unwrap());
                match self.test.get() {
                    Test::Report => done(0, "SYNMUX-RESULT fail plugins: RuntimeError: missing plugin: bm3d"),
                    Test::Crash => done(-1073741819, ""),
                    Test::NoDll => done(0xC000_0135_u32 as i32, ""),
                    Test::Timeout => Err(Error::Failed("Self-test took too long".into())),
                    t => {
                        y4m(&out, if t == Test::ShortOutput { 3 } else { 8 });
                        done(0, "SYNMUX-RESULT ok version=82 gpu_missing=placebo ort=1")
                    }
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
        .join(format!("{name}-{}-{}", std::process::id(), N.fetch_add(1, Ordering::Relaxed)));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// A tools folder with a fake ffmpeg.
fn tools(name: &str) -> (Tools, PathBuf) {
    let dir = new_folder(&format!("eng-{name}"));
    std::fs::create_dir_all(dir.join("ffmpeg")).unwrap();
    std::fs::write(dir.join(FFMPEG), "x").unwrap();
    (Tools::at(&dir), dir.join("filters"))
}

fn up(f: &Fake, t: &Tools, kind: Kind) -> Result<Outcome, Error> {
    update_with(f, t, kind, &Control::new(), &mut |_, _| {})
}

fn installed() -> Result<Outcome, Error> {
    Ok(Outcome::Installed { version: "82".into() })
}

fn state(filters: &Path, key: &str) -> String {
    let text = std::fs::read_to_string(filters.join("state.txt")).unwrap_or_default();
    text.lines().find_map(|l| l.strip_prefix(key)?.strip_prefix('=')).unwrap_or_default().to_string()
}

fn set_state(filters: &Path, key: &str, value: &str) {
    let text = std::fs::read_to_string(filters.join("state.txt")).unwrap();
    let text: String =
        text.lines().map(|l| if l.starts_with(&format!("{key}=")) { format!("{key}={value}\n") } else { format!("{l}\n") }).collect();
    std::fs::write(filters.join("state.txt"), text).unwrap();
}

/// Makes the daily check due again.
fn tomorrow(filters: &Path) {
    set_state(filters, "checked", "0");
    set_state(filters, "retry_after", "0");
}

fn folders(filters: &Path) -> Vec<String> {
    let mut v: Vec<String> = std::fs::read_dir(filters)
        .unwrap()
        .flatten()
        .filter(|e| e.path().is_dir())
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    v.sort();
    v
}

#[test]
fn install_then_up_to_date_then_update() {
    let (t, filters) = tools("flow");
    let f = Fake::new();
    assert!(Engine::find(&t).is_none() && !check_due(&t));
    assert!(up(&f, &t, Kind::Check).is_err());
    assert_eq!(up(&f, &t, Kind::Install), installed());
    let first = Engine::find(&t).unwrap();
    assert!(first.gpu && first.version == "82" && first.python.is_file() && first.vspipe.is_file());
    assert!(!first.dir.join("tmp").exists() && !first.vspipe.with_file_name("a.pdb").exists());
    let passed = std::fs::read_to_string(first.dir.join("passed")).unwrap();
    assert!(passed.contains("gpu_missing=placebo\n") && first.ort, "{passed}");
    // an engine from before the plugin
    std::fs::write(first.dir.join("passed"), passed.replace("ort=1\n", "")).unwrap();
    assert!(!Engine::find(&t).unwrap().ort);
    assert!(!check_due(&t));

    // not due: nothing is run
    let calls = f.calls.borrow().len();
    assert_eq!(up(&f, &t, Kind::Check), Ok(Outcome::UpToDate));
    assert_eq!(f.calls.borrow().len(), calls);

    tomorrow(&filters);
    assert!(check_due(&t));
    assert_eq!(up(&f, &t, Kind::Check), Ok(Outcome::UpToDate));
    assert_eq!((f.count("install"), f.count("names"), f.count("get-python")), (1, 1, 1));
    assert_eq!(folders(&filters).len(), 1);

    f.version.set(2);
    tomorrow(&filters);
    assert_eq!(up(&f, &t, Kind::Check), installed());
    let second = Engine::find(&t).unwrap();
    assert!(second.dir != first.dir);
    assert_eq!(status(&t).0, Status::Current);
    // a newer one that cannot be installed; then the current one is lost
    f.version.set(3);
    f.test.set(Test::Crash);
    assert!(up(&f, &t, Kind::Install).is_err());
    assert_eq!(status(&t).0, Status::Skipped(String::new()));
    std::fs::remove_file(Engine::find(&t).unwrap().dir.join("passed")).unwrap();
    assert!(Engine::find(&t).is_some() && status(&t).0 == Status::Unknown);
}

#[test]
fn after_an_update_the_next_check_leaves_only_the_new_engine() {
    let (t, filters) = tools("only");
    let f = Fake::new();
    up(&f, &t, Kind::Install).unwrap();
    f.version.set(2);
    tomorrow(&filters);
    assert_eq!(up(&f, &t, Kind::Check), installed());
    assert_eq!(folders(&filters).len(), 2);
    let new = Engine::find(&t).unwrap().dir.file_name().unwrap().to_string_lossy().into_owned();
    // due only for the old one: nothing is asked
    assert!(check_due(&t));
    let calls = f.calls.borrow().len();
    assert_eq!(up(&f, &t, Kind::Check), Ok(Outcome::UpToDate));
    assert_eq!(folders(&filters), [new]);
    assert_eq!(f.calls.borrow().len(), calls);
    assert!(!check_due(&t));
}

#[test]
fn a_clicked_update_leaves_only_the_new_engine() {
    let (t, filters) = tools("clicked");
    let f = Fake::new();
    up(&f, &t, Kind::Install).unwrap();
    f.version.set(2);
    assert_eq!(up(&f, &t, Kind::Install), installed());
    let new = Engine::find(&t).unwrap().dir.file_name().unwrap().to_string_lossy().into_owned();
    assert_eq!(folders(&filters), [new.clone()]);
    f.version.set(3);
    f.test.set(Test::Crash);
    assert!(up(&f, &t, Kind::Install).is_err());
    assert_eq!(folders(&filters), [new]);
}

#[test]
fn a_clicked_update_leaves_an_engine_in_use_for_later() {
    let (t, filters) = tools("later");
    let f = Fake::new();
    up(&f, &t, Kind::Install).unwrap();
    let held = Engine::find(&t).unwrap();
    f.version.set(2);
    assert_eq!(up(&f, &t, Kind::Install), installed());
    assert!(held.python.is_file() && folders(&filters).len() == 2);
    drop(held);
    assert!(check_due(&t));
    assert_eq!(up(&f, &t, Kind::Check), Ok(Outcome::UpToDate));
    assert_eq!(folders(&filters).len(), 1);
}

#[test]
fn clean_removes_the_old_engine_unless_locked() {
    let (t, filters) = tools("clean");
    let f = Fake::new();
    up(&f, &t, Kind::Install).unwrap();
    f.version.set(2);
    tomorrow(&filters);
    up(&f, &t, Kind::Check).unwrap();
    let both = folders(&filters);
    assert_eq!(both.len(), 2);
    let new = Engine::find(&t).unwrap().dir.file_name().unwrap().to_string_lossy().into_owned();
    let lock = std::fs::OpenOptions::new().write(true).open(filters.join("busy")).unwrap();
    lock.try_lock().unwrap();
    clean(&t);
    assert_eq!(folders(&filters), both);
    drop(lock);
    clean(&t);
    assert_eq!(folders(&filters), [new]);
}

#[test]
fn a_hash_mismatch_refuses_before_unpacking() {
    let (t, filters) = tools("hash");
    let f = Fake::new();
    f.bad_zip.set(true);
    let e = up(&f, &t, Kind::Install).unwrap_err();
    assert!(e.to_string().contains("sha256"), "{e}");
    assert_eq!((f.count("tar"), f.count("resolve")), (0, 0));
    assert!(Engine::find(&t).is_none() && folders(&filters).is_empty());
}

#[cfg(windows)]
#[test]
fn the_vc_dlls_are_beside_python_and_vspipe() {
    let (t, _) = tools("vcrt");
    let f = Fake::new();
    up(&f, &t, Kind::Install).unwrap();
    let e = Engine::find(&t).unwrap();
    for dll in DLLS {
        // Python's own two stay
        let own = if ["vcruntime140.dll", "vcruntime140_1.dll"].contains(&dll) { "x" } else { "vcrt" };
        assert_eq!(std::fs::read_to_string(e.python.with_file_name(dll)).unwrap(), own, "{dll}");
        assert_eq!(std::fs::read_to_string(e.vspipe.with_file_name(dll)).unwrap(), "vcrt", "{dll}");
    }
}

#[cfg(windows)]
#[test]
fn bad_vc_files_stop_the_install_and_keep_the_engine() {
    for hash in [true, false] {
        let (t, filters) = tools("vcrt-bad");
        let f = Fake::new();
        up(&f, &t, Kind::Install).unwrap();
        let first = Engine::find(&t).unwrap().dir;
        if hash {
            std::fs::remove_file(filters.join(VCRT_FILE)).unwrap();
            f.bad_vcrt.set(true);
        } else {
            f.unsigned.set(Some("vcruntime140_threads.dll"));
        }
        f.version.set(2);
        let e = up(&f, &t, Kind::Install).unwrap_err().to_string();
        assert!(e.contains(if hash { "sha256" } else { "not signed by Microsoft" }), "{e}");
        assert_eq!(f.count("tar-vcrt"), if hash { 1 } else { 2 });
        assert_eq!(f.count("selftest"), 1);
        assert_eq!(Engine::find(&t).unwrap().dir, first);
        assert_eq!(folders(&filters).len(), 1);
        assert_eq!(state(&filters, "skip"), "");
    }
}

#[cfg(windows)]
#[test]
fn an_engine_without_the_vc_files_is_replaced_by_the_next_update() {
    let (t, filters) = tools("vcrt-old");
    let f = Fake::new();
    up(&f, &t, Kind::Install).unwrap();
    let marker = Engine::find(&t).unwrap().dir.join("synmux-engine.txt");
    let text = std::fs::read_to_string(&marker).unwrap();
    let old: String = text.lines().filter(|l| !l.starts_with("vcrt=")).map(|l| format!("{l}\n")).collect();
    assert_ne!(old, text);
    std::fs::write(&marker, old).unwrap();
    tomorrow(&filters);
    assert_eq!(up(&f, &t, Kind::Check), installed());
}

#[cfg(windows)]
#[test]
fn a_self_test_without_a_dll_names_the_vc_runtime() {
    for test in [Test::NoDll, Test::VspipeNoDll] {
        let (t, filters) = tools("vcrt-dll");
        let f = Fake::new();
        f.test.set(test);
        let e = up(&f, &t, Kind::Install).unwrap_err().to_string();
        assert!(e.contains("Microsoft Visual C++"), "{test:?} {e}");
        assert_eq!(state(&filters, "skip"), "");
        assert!(Engine::find(&t).is_none());
    }
}

#[test]
fn a_reported_self_test_failure_keeps_current_and_is_not_tried_again() {
    for test in [Test::Report, Test::VspipeFails, Test::ShortOutput] {
        if test == Test::VspipeFails && cfg!(not(windows)) {
            continue; // not run there
        }
        let (t, filters) = tools("reported");
        let f = Fake::new();
        up(&f, &t, Kind::Install).unwrap();
        let first = Engine::find(&t).unwrap().dir;
        f.version.set(2);
        f.test.set(test);
        tomorrow(&filters);
        let e = up(&f, &t, Kind::Check).unwrap_err().to_string();
        assert!(e.contains("self-test"), "{test:?} {e}");
        assert!(test != Test::Report || e.contains("missing plugin: bm3d"), "{e}");
        assert_eq!(Engine::find(&t).unwrap().dir, first);
        assert_eq!(folders(&filters).len(), 1);
        assert_eq!(state(&filters, "skip").len(), 64, "{test:?}");
        // automatic checks wait a week
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs();
        assert!(state(&filters, "retry_after").parse::<u64>().unwrap() > now + 6 * 24 * 3600);
        set_state(&filters, "checked", "0");
        assert!(!check_due(&t));
        let calls = f.calls.borrow().len();
        assert_eq!(up(&f, &t, Kind::Check), Ok(Outcome::UpToDate));
        assert_eq!(f.calls.borrow().len(), calls);
        tomorrow(&filters);
        assert_eq!(up(&f, &t, Kind::Check), Ok(Outcome::Skipped));
        assert_eq!(status(&t).0, Status::Skipped(String::new()));
        f.test.set(Test::Pass);
        assert_eq!(up(&f, &t, Kind::Install), installed());
        assert_eq!((state(&filters, "skip"), status(&t).0), (String::new(), Status::Current));
    }
}

#[test]
fn a_crash_or_timeout_is_not_remembered_as_a_bad_lock() {
    for test in [Test::Crash, Test::Timeout] {
        let (t, filters) = tools("crash");
        let f = Fake::new();
        f.test.set(test);
        assert!(up(&f, &t, Kind::Install).is_err());
        assert_eq!(state(&filters, "skip"), "", "{test:?}");
        assert_ne!(state(&filters, "retry_after"), "0");
        assert!(Engine::find(&t).is_none() && folders(&filters).is_empty());
    }
}

#[test]
fn cancel_leaves_current() {
    let (t, filters) = tools("cancel");
    let f = Fake::new();
    up(&f, &t, Kind::Install).unwrap();
    let first = Engine::find(&t).unwrap().dir;
    f.version.set(2);
    f.cancel_at_install.set(true);
    assert_eq!(up(&f, &t, Kind::Install), Err(Error::Cancelled));
    assert_eq!(Engine::find(&t).unwrap().dir, first);
    assert_eq!(folders(&filters).len(), 1);
    assert_eq!((state(&filters, "skip"), state(&filters, "retry_after")), (String::new(), "0".to_string()));
}

#[test]
fn the_gpu_test_never_fails_the_install() {
    let (t, _) = tools("gpu");
    let f = Fake::new();
    f.gpu_ok.set(false);
    assert_eq!(up(&f, &t, Kind::Install), installed());
    assert!(!Engine::find(&t).unwrap().gpu);
}

#[cfg(target_os = "linux")]
#[test]
fn an_openvino_that_does_not_run_never_fails_the_install() {
    for ok in [true, false] {
        let (t, _) = tools("ov");
        let f = Fake::new();
        f.ov_ok.set(ok);
        assert_eq!(up(&f, &t, Kind::Install), installed());
        let e = Engine::find(&t).unwrap();
        assert_eq!((e.ov, f.count("ov")), (ok, 1));
        let site = e.vspipe.parent().unwrap();
        assert!(site.join("aside/ov/libvsov.so").is_file() && !site.join("plugins/ov").exists());
    }
}

#[cfg(windows)]
#[test]
fn windows_gets_openvino_only_without_a_directx_12_card() {
    let files = |dir: &Path| {
        let mut names: Vec<String> = std::fs::read_dir(dir).unwrap().map(|f| f.unwrap().file_name().into_string().unwrap()).collect();
        names.sort();
        names
    };
    // no card and OpenVINO runs, no card and it does not, a card
    for (card, ok) in [(false, true), (false, false), (true, true)] {
        let (t, _) = tools("ov");
        let f = Fake::new();
        f.card.set(card);
        f.ov_ok.set(ok);
        assert_eq!(up(&f, &t, Kind::Install), installed(), "{card} {ok}");
        let e = Engine::find(&t).unwrap();
        assert_eq!((e.ov, f.count("ov")), (!card && ok, usize::from(!card)), "{card} {ok}");
        let lock = std::fs::read_to_string(e.dir.join("lock.txt")).unwrap();
        assert_eq!(lock.contains(&format!("vapoursynth-mlrt-ov==17.1.1 --hash=sha256:{OPENVINO_SHA256}")), !card, "{lock}");
        assert!(!lock.contains("ncnn"), "{lock}");
        let site = e.vspipe.parent().unwrap();
        assert!(!site.join("plugins/ov").exists());
        if card {
            assert!(!site.join("aside").exists());
        } else {
            assert_eq!(files(&site.join("aside/ov")), ["vsov", "vsov.dll"]);
            assert_eq!(files(&site.join("aside/ov/vsov")), OPENVINO_KEPT);
        }
    }
}

#[test]
fn without_the_gpu_what_vulkan_does_faster_is_kept() {
    for (found, want) in [(Some("nnedi3,bm3d,qtgmc"), "nnedi3,bm3d,qtgmc"), (Some("bm3d"), "bm3d"), (Some(""), ""), (None, "")] {
        let (t, _) = tools("vulkan");
        let f = Fake::new();
        f.gpu_ok.set(false);
        f.vulkan.set(found);
        assert_eq!(up(&f, &t, Kind::Install), installed(), "{found:?}");
        let e = Engine::find(&t).unwrap();
        assert_eq!((e.vulkan.as_str(), e.cpu.as_str()), (want, ""), "{found:?}");
        assert_eq!((f.count("vulkan"), f.count("cuda")), (1, 0));
    }
}

#[test]
fn with_the_gpu_what_is_faster_than_cuda_is_kept() {
    for (found, vulkan, cpu) in [
        (Some("vulkan=bm3d cpu=dfttest"), "bm3d", "dfttest"),
        (Some("vulkan= cpu=dfttest"), "", "dfttest"),
        (Some("vulkan=bm3d cpu="), "bm3d", ""),
        (None, "", ""),
    ] {
        let (t, _) = tools("cuda");
        let f = Fake::new();
        f.cuda.set(found);
        assert_eq!(up(&f, &t, Kind::Install), installed(), "{found:?}");
        let e = Engine::find(&t).unwrap();
        assert!(e.gpu);
        assert_eq!((e.vulkan.as_str(), e.cpu.as_str()), (vulkan, cpu), "{found:?}");
        let args: Vec<String> = [("vulkan", vulkan), ("cpu", cpu)].iter().filter(|a| !a.1.is_empty()).map(|(k, v)| format!("{k}={v}")).collect();
        assert_eq!(e.faster_args().collect::<Vec<_>>(), args);
        assert_eq!((f.count("vulkan"), f.count("cuda")), (0, 1));
    }
}

#[test]
fn an_engine_from_an_older_speed_test_opens_and_gets_it_from_the_next_check() {
    let (t, filters) = tools("no-cpu-line");
    let f = Fake::new();
    f.cuda.set(Some("vulkan= cpu=dfttest"));
    up(&f, &t, Kind::Install).unwrap();
    let passed = Engine::find(&t).unwrap().dir.join("passed");
    let text = std::fs::read_to_string(&passed).unwrap();
    std::fs::write(&passed, text.replace("cpu=dfttest\n", "cpu=\n").replace("speed=2\n", "")).unwrap();
    let e = Engine::find(&t).unwrap();
    assert!(e.gpu);
    assert_eq!((e.vulkan.as_str(), e.cpu.as_str()), ("", ""));
    drop(e);

    f.cuda.set(Some("vulkan=bm3d cpu=dfttest"));
    for _ in 0..2 {
        tomorrow(&filters);
        assert_eq!(up(&f, &t, Kind::Check), Ok(Outcome::UpToDate));
    }
    assert_eq!(f.count("cuda"), 2, "one at the install, one at the first check");
    let e = Engine::find(&t).unwrap();
    assert!(e.gpu);
    assert_eq!((e.version.as_str(), e.vulkan.as_str(), e.cpu.as_str()), ("82", "bm3d", "dfttest"));
    drop(e);

    // a test that gives no answer leaves what an older one found, and is not made again
    let text = std::fs::read_to_string(&passed).unwrap();
    std::fs::write(&passed, text.replace("speed=2\n", "")).unwrap();
    f.cuda.set(None);
    for _ in 0..2 {
        tomorrow(&filters);
        assert_eq!(up(&f, &t, Kind::Check), Ok(Outcome::UpToDate));
    }
    assert_eq!(f.count("cuda"), 3);
    let e = Engine::find(&t).unwrap();
    assert_eq!((e.vulkan.as_str(), e.cpu.as_str()), ("bm3d", "dfttest"));
}

#[test]
fn a_broken_current_engine_is_replaced() {
    let (t, filters) = tools("broken");
    let f = Fake::new();
    up(&f, &t, Kind::Install).unwrap();
    f.version.set(2);
    up(&f, &t, Kind::Install).unwrap();
    // same lock, but a plugin is gone
    f.names_ok.set(false);
    tomorrow(&filters);
    assert_eq!(up(&f, &t, Kind::Check), installed());
    // its python does not start: resolve with a new one
    f.names_ok.set(true);
    f.starts.set(false);
    f.version.set(3);
    let downloads = f.count("get-python");
    tomorrow(&filters);
    assert_eq!(up(&f, &t, Kind::Check), installed());
    assert_eq!(f.count("get-python"), downloads + 1);
    // the broken one just replaced and the new one: the one before is gone
    assert_eq!(folders(&filters).len(), 2);
}

#[test]
fn a_damaged_current_engine_costs_no_older_one() {
    let (t, filters) = tools("damaged");
    let f = Fake::new();
    up(&f, &t, Kind::Install).unwrap();
    f.version.set(2);
    tomorrow(&filters);
    up(&f, &t, Kind::Check).unwrap();
    let both = folders(&filters);
    assert_eq!(both.len(), 2);
    let python = Engine::find(&t).unwrap().python;
    std::fs::remove_file(python).unwrap();
    assert!(Engine::find(&t).is_none());
    f.version.set(3);
    f.test.set(Test::Crash);
    assert!(up(&f, &t, Kind::Install).is_err());
    assert_eq!(folders(&filters), both);
}

#[test]
fn a_health_check_that_cannot_run_is_an_error_and_replaces_nothing() {
    let (t, filters) = tools("health");
    let f = Fake::new();
    up(&f, &t, Kind::Install).unwrap();
    let first = Engine::find(&t).unwrap().dir;
    f.names_timeout.set(true);
    tomorrow(&filters);
    let e = up(&f, &t, Kind::Check).unwrap_err().to_string();
    assert!(e.contains("took too long"), "{e}");
    assert_eq!(Engine::find(&t).unwrap().dir, first);
    assert_eq!((f.count("install"), folders(&filters).len()), (1, 1));
}

#[test]
fn a_failure_while_finishing_waits_a_week_and_keeps_the_state() {
    let (t, filters) = tools("finish");
    let f = Fake::new();
    up(&f, &t, Kind::Install).unwrap();
    f.version.set(2);
    up(&f, &t, Kind::Install).unwrap();
    let current = state(&filters, "current");
    f.version.set(3);
    f.hold_tmp.set(true);
    tomorrow(&filters);
    let e = up(&f, &t, Kind::Check).unwrap_err().to_string();
    assert!(e.contains("Cannot finish"), "{e}");
    assert_eq!(state(&filters, "current"), current);
    assert_eq!(state(&filters, "skip"), "");
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs();
    assert!(state(&filters, "retry_after").parse::<u64>().unwrap() > now + 6 * 24 * 3600);
    f.hold_tmp.set(false);
    f.held.take();
    assert_eq!(up(&f, &t, Kind::Install), installed());
}

#[test]
fn without_a_listed_python_the_current_version_stays() {
    let (t, filters) = tools("listed");
    let f = Fake::new();
    f.listed.set(false);
    assert!(up(&f, &t, Kind::Install).is_err());
    f.listed.set(true);
    up(&f, &t, Kind::Install).unwrap();
    f.listed.set(false);
    f.patch.set(12);
    f.version.set(2);
    tomorrow(&filters);
    assert_eq!(up(&f, &t, Kind::Check), installed());
    let marker = std::fs::read_to_string(Engine::find(&t).unwrap().dir.join("synmux-engine.txt")).unwrap();
    assert!(marker.contains("python=3.14.11\n"), "{marker}");
}

#[test]
fn an_engine_in_use_is_not_deleted_and_links_are_not_followed() {
    let (t, filters) = tools("inuse");
    let f = Fake::new();
    up(&f, &t, Kind::Install).unwrap();
    let held = Engine::find(&t).unwrap();
    for v in [2, 3] {
        f.version.set(v);
        up(&f, &t, Kind::Install).unwrap();
    }
    // not current now; a junction and a half-deleted folder next to it
    let outside = filters.parent().unwrap().join("outside");
    std::fs::create_dir_all(&outside).unwrap();
    std::fs::write(outside.join("synmux-engine.txt"), "x").unwrap();
    for link in ["20200101-000000", "20200102-000000.del"] {
        #[cfg(windows)]
        {
            let ok = Command::new("cmd").args(["/c", "mklink", "/J"]).arg(filters.join(link)).arg(&outside).output().unwrap();
            assert!(ok.status.success());
        }
        #[cfg(not(windows))]
        std::os::unix::fs::symlink(&outside, filters.join(link)).unwrap();
    }
    std::fs::create_dir_all(filters.join("20200103-000000.del/py")).unwrap();
    up(&f, &t, Kind::Install).unwrap();
    assert!(held.python.is_file() && held.dir.join("passed").is_file());
    assert!(!filters.join("20200103-000000.del").exists());
    assert!(outside.join("synmux-engine.txt").is_file());
    let dir = held.dir.clone();
    let copy = held.clone();
    drop(held);
    up(&f, &t, Kind::Install).unwrap();
    assert!(dir.join("passed").is_file(), "a clone still holds it");
    drop(copy);
    up(&f, &t, Kind::Install).unwrap();
    assert!(!dir.exists());
    assert!(outside.join("synmux-engine.txt").is_file());
}

#[test]
fn a_lost_state_file_keeps_the_engines() {
    let (t, filters) = tools("lost");
    let f = Fake::new();
    up(&f, &t, Kind::Install).unwrap();
    f.version.set(2);
    up(&f, &t, Kind::Install).unwrap();
    let newest = Engine::find(&t).unwrap().dir;
    let both = folders(&filters);
    std::fs::remove_file(filters.join("state.txt")).unwrap();
    assert_eq!(Engine::find(&t).unwrap().dir, newest);
    assert_eq!(up(&f, &t, Kind::Check), Ok(Outcome::UpToDate));
    assert_eq!(folders(&filters), both);
}

#[test]
fn another_operation_makes_it_busy() {
    let (t, filters) = tools("busy");
    let f = Fake::new();
    up(&f, &t, Kind::Install).unwrap();
    let lock = std::fs::OpenOptions::new().write(true).open(filters.join("busy")).unwrap();
    lock.try_lock().unwrap();
    let calls = f.calls.borrow().len();
    assert_eq!(up(&f, &t, Kind::Install), Ok(Outcome::Busy));
    assert_eq!(f.calls.borrow().len(), calls);
}

#[test]
fn prechecks_stop_before_any_download_and_offline_mentions_the_proxy() {
    let (t, _) = tools("pre");
    let f = Fake::new();
    f.offline.set(true);
    let e = up(&f, &t, Kind::Install).unwrap_err().to_string();
    assert!(e.contains("HTTPS_PROXY"), "{e}");
    f.offline.set(false);
    std::fs::remove_file(&t.ffmpeg).unwrap();
    let e = up(&f, &t, Kind::Install).unwrap_err().to_string();
    assert!(e.contains("ffmpeg"), "{e}");
    if cfg!(not(windows)) {
        return assert!(f.calls.borrow().is_empty());
    }
    let long = new_folder("eng-long").join("x".repeat(100));
    std::fs::create_dir_all(long.join("ffmpeg")).unwrap();
    std::fs::write(long.join(FFMPEG), "x").unwrap();
    let e = up(&f, &Tools::at(&long), Kind::Install).unwrap_err().to_string();
    assert!(e.contains("longer than"), "{e}");
    assert!(f.calls.borrow().is_empty());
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
#[ignore = "downloads the real engine: about 440 MB on Windows, 250 MB on Linux"]
fn real_install() {
    // the self-test reaches no graphics card of this PC
    if cfg!(target_os = "linux") {
        std::env::set_var("VK_DRIVER_FILES", "/nonexistent/none.json");
        std::env::set_var("VK_ICD_FILENAMES", "/nonexistent/none.json");
        std::env::remove_var("NCNN_VULKAN_DRIVER");
    }
    let real = Tools::find();
    assert!(real.ffmpeg.is_file(), "ffmpeg not found");
    // a tools folder to install into and leave there, for the tests that run the engine
    let kept = std::env::var_os("SYNMUX_TEST_ENGINE").map(PathBuf::from);
    let dir = kept.clone().unwrap_or_else(|| new_folder("eng-real"));
    let mut t = Tools::at(&dir);
    if !t.ffmpeg.is_file() {
        std::fs::create_dir_all(t.ffmpeg.parent().unwrap()).unwrap();
        std::fs::copy(&real.ffmpeg, &t.ffmpeg).unwrap();
    }
    t = t.absolute();

    for round in ["install", "second"] {
        let started = Instant::now();
        let kind = if round == "install" { Kind::Install } else { Kind::Check };
        if round == "second" {
            set_state(&dir.join("filters"), "checked", "0");
        }
        let r = update(&t, kind, &Control::new(), &mut |s, p| println!("{:>7.1}s {p:.2} {s}", started.elapsed().as_secs_f32()));
        println!("{round}: {r:?} in {:.1} s", started.elapsed().as_secs_f32());
        match round {
            "install" => assert!(matches!(r, Ok(Outcome::Installed { .. }))),
            _ => assert_eq!(r, Ok(Outcome::UpToDate)),
        }
    }
    let e = Engine::find(&t).unwrap();
    println!("VapourSynth R{}, gpu={}, size {} MB", e.version, e.gpu, size(&dir.join("filters")) / 1_000_000);
    for f in ["synmux-engine.txt", "passed", "lock.txt"] {
        println!("--- {f}\n{}", std::fs::read_to_string(e.dir.join(f)).unwrap());
    }
    drop(e);
    if kept.is_none() {
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
