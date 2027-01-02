// The filter engine: an isolated Python + VapourSynth + plugins in <tools dir>/filters, installed and updated
// here. Every install is a new folder; the one in use is swapped only after it passed its self-test.
use std::ffi::OsStr;
use std::fs::{File, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde_json::Value;

use crate::convert::run::{Control, Fail};
use crate::tools::{self, Tools};
use crate::tools::updates::Status;

const REQUIREMENTS: &[&str] = &[
    "vapoursynth>=82",
    "vsjetpack>=3.0.0",
    "scipy",
    "vapoursynth-bestsource",
    "vapoursynth-bm3d",
    "vapoursynth-znedi3",
    "vapoursynth-nnedi3vk",
    "vapoursynth-bm3dvk2>=4.0",
    "vapoursynth-eedi3vk2",
    "dfttest2[cpu,cufft]",
    "vapoursynth-descale",
    "vapoursynth-resize2",
    "vapoursynth-edgemasks",
    "vapoursynth-hysteresis",
    "vapoursynth-sangnom",
    "vapoursynth-awarp",
    "vapoursynth-fmtconv",
    "vapoursynth-mvutensils",
    "vapoursynth-vivtc",
    "vapoursynth-dmetrics",
    "vapoursynth-bwdif",
    "vapoursynth-deblock",
    "vapoursynth-zsmooth",
    "vs-placebo",
    "vapoursynth-mlrt-ort",
    "vsnoise",
    "platformdirs",
    "vapoursynth-vszipcu",
    // 25 renamed Deband, which vsjetpack 3.0.0 still calls
    "vapoursynth-vszip>=24,<25",
];

/// The plugin that runs AI models on the card, Linux only, and the one file of it that is accepted.
const NCNN: &str = "vapoursynth-mlrt-ncnn==17.1.2";
const NCNN_SHA256: &str = "a87d642169c9ff60e80bff54c178991943e3ec4403dca111558dc38702969e44";

/// The plugin that runs AI models with OpenVINO on the processor, on Linux and on Windows without a DirectX 12 card,
/// and the one file of it that is accepted on each.
const OPENVINO: &str = "vapoursynth-mlrt-ov==17.1.1";
const OPENVINO_SHA256: &str = if cfg!(windows) {
    "df7f1f8284934263e8070d93490037d2541d074462dd6f97359aec1a883e5a0a"
} else {
    "360661ad0684ba4f76eab72cd9677a04bad80d49f07a12575f5aaf6ed8180d34"
};
/// What OpenVINO needs to run a model on the processor in Windows; the rest of the plugin is for Intel's GPU and NPU.
const OPENVINO_KEPT: [&str; 5] =
    ["openvino.dll", "openvino_c.dll", "openvino_intel_cpu_plugin.dll", "openvino_onnx_frontend.dll", "tbb12.dll"];

/// REQUIREMENTS without what this system cannot use. fmtconv has no Linux wheel (vsjetpack asks it only for BM3D on RGB);
/// the AI models' plugin runs on DirectX in Windows, on Core ML in macOS and, as installed here, on the processor in Linux.
/// On Windows without a DirectX 12 card the models run on the processor, where OpenVINO is installed too.
/// CUDA is 270 MB of downloads.
/// macOS has neither CUDA nor a build of DFTTest's usual processor backend for Apple silicon.
fn requirements(os: &str, nvidia: bool, card: bool) -> Vec<&'static str> {
    let (windows, macos) = (os == "windows", os == "macos");
    let nvidia = nvidia && !macos;
    let kept = REQUIREMENTS.iter().filter(|r| windows || **r != "vapoursynth-fmtconv");
    // AI models on the card, and with OpenVINO on the processor
    let models: &[&str] = match os {
        "linux" => &[NCNN, OPENVINO],
        "windows" if !card => &[OPENVINO],
        _ => &[],
    };
    let models = models.iter().copied();
    if windows || nvidia {
        return kept.copied().chain(models).collect();
    }
    let kept = kept.filter(|r| **r != "vapoursynth-vszipcu");
    let dfttest = if macos { "dfttest2[gcc]" } else { "dfttest2[cpu]" };
    kept.map(|r| if *r == "dfttest2[cpu,cufft]" { dfttest } else { r }).chain(models).collect()
}

const PY_MINOR: u32 = 14;
const PIP_FILE: &str = "pip-26.3.1-py3-none-any.whl";
const PIP_URL: &str = "https://files.pythonhosted.org/packages/81/58/267b69da183283de67d6f1567dca30b7725f556a5a96451a096e426097e4/pip-26.3.1-py3-none-any.whl";
const PIP_SHA256: &str = "5a08f47025d7d2502ca1434017098ba9ad26ab253cbfde8065aa4accc0d22afb";
/// Microsoft's Visual C++ DLLs, put inside the engine and the tools that need them. Raise the version together
/// with the app.
pub(crate) const VCRT_FILE: &str = "msvc_runtime-14.51.36231-cp314-cp314-win_amd64.whl";
pub(crate) const VCRT_URL: &str = "https://files.pythonhosted.org/packages/57/99/0571bb13baed5596b7b941254a51ed1bb70fa81e6f8d2bac25b104a84aa3/msvc_runtime-14.51.36231-cp314-cp314-win_amd64.whl";
const VCRT_SHA256: &str = "55a017355394fa78f87dbab6967cf2131398671ca0a77f8c97dadfc6c6f3de38";
const VCRT_DIR: &str = "msvc_runtime-14.51.36231.data/data/Scripts";
pub(crate) const VCRT_DLLS: [&str; 8] = [
    "msvcp140.dll",
    "msvcp140_1.dll",
    "msvcp140_2.dll",
    "msvcp140_atomic_wait.dll",
    "msvcp140_codecvt_ids.dll",
    "vcruntime140.dll",
    "vcruntime140_1.dll",
    "vcruntime140_threads.dll",
];
/// A process's exit code when a DLL it needs is not found (0xC0000135).
const NO_DLL: i32 = 0xC000_0135_u32 as i32;
const NEEDS_VCRT: &str = "The Microsoft Visual C++ x64 runtime is needed: install it and try again";
/// What the marker says of the Visual C++ files: only Windows has them.
const VCRT: &str = if cfg!(windows) { VCRT_SHA256 } else { "" };
/// python-build-standalone: Python for Linux and macOS that runs from any folder. It is what uv installs.
const NEWEST_BUILD: &str = "https://raw.githubusercontent.com/astral-sh/python-build-standalone/latest-release/latest-release.json";
const BUILDS: &str = "https://github.com/astral-sh/python-build-standalone/releases/download";
const BUILD_END: &str = if cfg!(target_os = "macos") {
    "-aarch64-apple-darwin-install_only_stripped.tar.gz"
} else {
    "-x86_64-unknown-linux-gnu-install_only_stripped.tar.gz"
};
const PYPI: &str = "https://pypi.org/simple";
const API: &str = "https://www.python.org/api/v2/downloads";
/// Raise it when the self-test changes: a lock that failed the old one is tried again.
const SELFTEST_REV: u32 = 5;
const MARKER: &str = "synmux-engine.txt";
pub(crate) const PASSED: &str = "passed";
const RESULT: &str = "SYNMUX-RESULT ";
pub(crate) const DAY: u64 = 24 * 3600;
pub(crate) const FREE_NEEDED: u64 = 3 << 30;
const PATH_MAX: usize = 100;
const FRAMES: usize = 8;
const WIDTH: usize = 320;
const HEIGHT: usize = 240;

pub(crate) const MIN: Duration = Duration::from_secs(60);
const API_TIME: Duration = MIN;
const RESOLVE_TIME: Duration = Duration::from_secs(5 * 60);
const INSTALL_TIME: Duration = Duration::from_secs(30 * 60);
const TEST_TIME: Duration = Duration::from_secs(2 * 60);

/// The version of the speed test: an engine with another one is timed again.
const SPEED_TEST: &str = "2";

/// Run by python (modes names, full, gpu, vulkan, cuda; ends with one result line) and by vspipe (mode vspipe).
const SELFTEST: &str = r#"import os
import sys

VSPIPE = __name__ == "__vapoursynth__"
CPU = "akarin awarp bm3d bs bwdif deblock descale dfttest2_cpu dmetrics edgemasks fmtc hysteresis mvu noise resize2 sangnom std vivtc vszip znedi3 zsmooth".split()
if sys.platform != "win32":
    CPU.remove("fmtc")
if sys.platform == "darwin":
    CPU[CPU.index("dfttest2_cpu")] = "dfttest2_gcc"
GPU = "placebo nnedi3vk eedi3vk2 dfttest2_cuda vszipcu bm3dvk2".split()
MODULES = "vsdenoise vsdeband vsdehalo vsaa vsdeinterlace vsscale vsmasktools vsexprtools vsrgtools vskernels vssource".split()
step = "start"


def source(path):
    from vapoursynth import core
    import vapoursynth as vs
    clip = core.bs.VideoSource(path, cachemode=0)
    return clip.resize.Bicubic(format=vs.YUV420P16)


def chain(path):
    global step
    import vapoursynth as vs
    from vapoursynth import core
    step = "bestsource"
    clip = source(path)
    step = "denoise (bm3d)"
    from vsdenoise import bm3d
    clip = bm3d(clip.resize.Point(format=vs.YUV420PS), 0.7, tr=1, planes=0, backend=bm3d.Backend.CPU)
    clip = clip.resize.Point(format=vs.YUV420P16)
    step = "deband"
    from vsdeband import f3k_deband
    clip = f3k_deband(clip, thr=64)
    step = "dehalo"
    from vsdehalo import fine_dehalo
    clip = fine_dehalo(clip)
    step = "nnedi3 (znedi3)"
    clip = core.znedi3.nnedi3(clip, field=1, dh=True).resize.Bicubic(clip.width, clip.height)
    return clip.resize.Point(format=vs.YUV420P10, dither_type="error_diffusion")


def fastest(cuda):
    """The filters that run at least 1.2 times as fast, with about the same picture, with Vulkan and on the processor:
    than with CUDA, or without it than on the processor (QTGMC, which has no CUDA, always than on the processor)."""
    import time
    import numpy as np
    import vapoursynth as vs
    from vapoursynth import core
    from vsaa import NNEDI3
    from vsdenoise import DFTTest, bm3d
    from vstools import get_y, join, split

    # a card needs a long enough run to show its speed; a processor alone would take too long at that size
    width, height, length = (1920, 1080, 72) if cuda else (1280, 720, 24)
    base = core.std.BlankClip(width=width, height=height, format=vs.YUV420P16, length=length, keep=True)
    textured = base.akarin.Expr(["X 9 / sin Y 7 / cos * 12000 * 32768 + X N 3 * + 64 / floor Y 48 / floor + 2 % 4000 * +",
                                 "X 30 / sin 6000 * 32768 +", "Y 25 / cos 6000 * 32768 +"])
    frames = [textured.get_frame(i) for i in range(textured.num_frames)]
    clip = base.std.ModifyFrame(base, lambda n, f: frames[n]).std.SetFieldBased(0)

    def denoise(vulkan):
        flt = clip.resize.Point(format=vs.YUV420PS)
        if vulkan:
            done = join([core.std.GPUDownload(bm3d(p, 0.7, tr=1, backend=bm3d.Backend.VULKAN)) for p in split(flt)])
            done = done.std.CopyFrameProps(flt)
        else:
            done = bm3d(flt, 0.7, tr=1, backend=bm3d.Backend.CUDA if cuda else bm3d.Backend.CPU)
        return done.resize.Point(format=vs.YUV420P16)

    def dfttest(cpu):
        return DFTTest(backend=DFTTest.Backend.CPU if cpu else DFTTest.Backend.cuFFT).denoise(clip, 2.0)

    def antialias(gpu):
        luma = get_y(clip)
        return core.std.Merge(luma, NNEDI3(gpu=gpu).antialias(luma), 0.5)

    def deinterlace(gpu):
        from vsdeinterlace import QTempGaussMC
        # its NNEDI3 skips smooth areas on the processor: without grain it would look faster than on a real video
        grainy = clip[:12].noise.Add(var=25, seed=1).std.SetFieldBased(2)
        return QTempGaussMC().basic(bobber=NNEDI3(nsize=1, gpu=gpu)).deinterlace(grainy, True).std.SelectEvery(2, 0)

    def timed(c):
        c.get_frame(0)
        start = time.perf_counter()
        for _ in c[1:].frames(close=True):
            pass
        speed = (c.num_frames - 1) / max(time.perf_counter() - start, 1e-6)
        f = c.get_frame(c.num_frames // 2)
        return speed, [np.asarray(f[p]).astype(np.float32) for p in range(f.format.num_planes)]

    def faster(*tests):
        good = []
        for name, make in tests:
            try:
                usual_speed, usual = timed(make(False))
                speed, got = timed(make(True))
                # again: a card may only reach its full clock during the first run
                usual_speed = max(usual_speed, timed(make(False))[0])
                # 257: one step of 8 bits
                if speed >= 1.2 * usual_speed and all(np.abs(a - b).mean() < 257 for a, b in zip(usual, got)):
                    good.append(name)
            except Exception as e:
                print(f"{name}: {type(e).__name__}: {e}", file=sys.stderr)
        return ",".join(good)

    if cuda:
        return f"vulkan={faster(('bm3d', denoise), ('qtgmc', deinterlace))} cpu={faster(('dfttest', dfttest))}"
    return f"vulkan={faster(('nnedi3', antialias), ('bm3d', denoise), ('qtgmc', deinterlace))}"


def run(mode, path, out):
    global step
    step = "import vapoursynth"
    import vapoursynth as vs
    from vapoursynth import core
    if mode == "gpu":
        step = "gpu (vszipcu)"
        from vsdenoise import bm3d
        clip = bm3d(source(path).resize.Point(format=vs.YUV420PS), 0.7, planes=0, backend=bm3d.Backend.CUDA)
        for i in range(clip.num_frames):
            clip.get_frame(i)
        return "ok"
    if mode in ("vulkan", "cuda"):
        step = mode
        return "ok " + fastest(mode == "cuda")
    if mode == "ov":  # a process of its own: an old processor may not run it
        step = "openvino"
        plugin = "vsov.dll" if sys.platform == "win32" else "libvsov.so"
        core.std.LoadPlugin(os.path.join(os.path.dirname(vs.__file__), "aside", "ov", plugin))
        core.ov.Version()
        return "ok"
    step = "VapourSynth version"
    version = vs.__version__.release_major
    if version < 82:
        raise RuntimeError(f"R{version} is too old")
    step = "plugins"
    have = {p.namespace for p in core.plugins()}
    missing = [n for n in CPU if n not in have]
    if missing:
        raise RuntimeError("missing plugin: " + ", ".join(missing))
    import importlib
    for name in MODULES:
        step = "import " + name
        importlib.import_module(name)
    if mode == "full":
        clip = chain(path)
        step = "render"
        with open(out, "wb") as f:
            clip.output(f, y4m=True)
    # outside the folder VapourSynth loads by itself; no device is asked for here
    ncnn = os.path.join(os.path.dirname(vs.__file__), "ncnn", "libvsncnn.so")
    found = sys.platform == "linux" and os.path.isfile(ncnn)
    if found:
        step = "ncnn"
        core.std.LoadPlugin(ncnn)
        core.ncnn.Version()
    return f"ok version={version} gpu_missing={','.join(n for n in GPU if n not in have)} ort={int('ort' in have)} ncnn={int(found)}"


if VSPIPE:
    path = globals()["clip"]
    chain(path.decode() if isinstance(path, bytes) else path).set_output()
else:
    mode, path, out = (sys.argv[1:] + ["", ""])[:3]
    try:
        line = run(mode, path, out)
    except Exception as e:
        line = f"fail {step}: {type(e).__name__}: {' '.join(str(e).split())}"
    print("\nSYNMUX-RESULT " + line, flush=True)
"#;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// A click: installs, and ignores a lock marked to be skipped.
    Install,
    /// The daily check: does nothing when it is not due.
    Check,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Outcome {
    UpToDate,
    Installed { version: String },
    /// The newest packages are the ones that failed the self-test.
    Skipped,
    /// Another window is working on the engine.
    Busy,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Error {
    Cancelled,
    Failed(String),
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        match self {
            Error::Cancelled => f.write_str("Cancelled"),
            Error::Failed(m) => f.write_str(m),
        }
    }
}

impl Error {
    /// With the address that failed and a hint.
    pub(crate) fn download(self, url: &str) -> Error {
        match self {
            Error::Failed(m) => Error::Failed(format!("{m}\n{url}\nBehind a proxy, set HTTPS_PROXY.")),
            e => e,
        }
    }
}

impl From<String> for Error {
    fn from(s: String) -> Error {
        Error::Failed(s)
    }
}

/// What a finished child said.
#[doc(hidden)]
#[derive(Debug, Default)]
pub struct Done {
    pub code: Option<i32>,
    pub stdout: String,
    pub stderr: String,
}

/// How the children are run. Only tests give their own.
#[doc(hidden)]
pub trait Steps {
    fn run(&self, cmd: Command, name: &str, timeout: Duration, ctl: &Control) -> Result<Done, Error>;

    fn pip_sha256(&self) -> String {
        PIP_SHA256.into()
    }

    fn vcrt_sha256(&self) -> String {
        VCRT_SHA256.into()
    }

    /// Of the Wine that Synmux fetches for qaac.
    #[cfg(target_os = "linux")]
    fn wine_sha256(&self) -> String {
        crate::tools::updates::WINE_SHA256.into()
    }

    /// Whether the PC has graphics of the brand `tool` is for.
    fn graphics(&self, tool: crate::tools::updates::Tool) -> bool {
        crate::tools::updates::graphics(tool)
    }

    /// Whether Windows itself has the Visual C++ DLLs the tools need.
    fn has_vcrt(&self) -> bool {
        vcrt_in(&system_dir())
    }

    /// Whether the file is validly signed, by Microsoft.
    fn microsoft(&self, file: &Path) -> bool {
        self.signed(file) && organization(file).as_deref() == Some("Microsoft Corporation")
    }

    /// The same, by NVIDIA.
    fn nvidia(&self, file: &Path) -> bool {
        self.signed(file) && organization(file).as_deref() == Some("NVIDIA Corporation")
    }

    /// The same, by Apple.
    fn apple(&self, file: &Path) -> bool {
        self.signed(file) && organization(file).as_deref() == Some("Apple Inc.")
    }

    /// Like `run`, calling `tick` while it waits.
    fn run_watched(&self, cmd: Command, name: &str, timeout: Duration, ctl: &Control, _tick: &mut dyn FnMut()) -> Result<Done, Error> {
        self.run(cmd, name, timeout, ctl)
    }

    fn free_space(&self, dir: &Path) -> Option<u64> {
        free_space(dir)
    }

    /// Size and sha256 of PyTorch's wheels.
    fn pytorch_pins(&self) -> Vec<(u64, String)> {
        crate::tools::pytorch::pins()
    }

    /// Size and sha256 of TensorRT's wheels.
    fn tensorrt_pins(&self) -> [(u64, String); 3] {
        crate::tools::tensorrt::pins()
    }

    /// The same with a file as the child's stdin.
    fn run_input(&self, cmd: Command, input: &Path, name: &str, timeout: Duration, ctl: &Control) -> Result<Done, Error> {
        let file = File::open(input).map_err(|e| Error::Failed(format!("Cannot read {}: {e}", input.display())))?;
        run_child(cmd, Stdio::from(file), name, timeout, ctl, &mut || {})
    }

    /// Whether the exe carries a valid Authenticode signature.
    fn signed(&self, exe: &Path) -> bool {
        crate::tools::updates::signed(exe)
    }

    fn nvenc(&self) -> bool {
        nvidia_driver()
    }

    /// Whether the PC has a DirectX 12 card for the AI models. Only Windows asks.
    fn card(&self) -> bool {
        dx12_card()
    }

    /// The processor's kind: which builds can run.
    fn cpu(&self) -> crate::tools::updates::Cpu {
        crate::tools::updates::cpu()
    }
}

#[doc(hidden)]
pub struct Real;

/// Kills a child and waits about 5 s for it, not holding the Control lock in between (cancel() needs it).
fn stop(child: &mut Child, name: &str, ctl: &Control) -> Result<(), Error> {
    let _ = child.kill();
    let until = Instant::now() + Duration::from_secs(5);
    while !matches!(ctl.try_wait(child), Ok(Some(_))) {
        if Instant::now() >= until {
            return Err(Error::Failed(format!("{name} could not be stopped")));
        }
        std::thread::sleep(Duration::from_millis(30));
    }
    Ok(())
}

impl Steps for Real {
    fn run(&self, cmd: Command, name: &str, timeout: Duration, ctl: &Control) -> Result<Done, Error> {
        run_child(cmd, Stdio::null(), name, timeout, ctl, &mut || {})
    }

    fn run_watched(&self, cmd: Command, name: &str, timeout: Duration, ctl: &Control, tick: &mut dyn FnMut()) -> Result<Done, Error> {
        run_child(cmd, Stdio::null(), name, timeout, ctl, tick)
    }
}

fn run_child(mut cmd: Command, stdin: Stdio, name: &str, timeout: Duration, ctl: &Control, tick: &mut dyn FnMut()) -> Result<Done, Error> {
    quiet_errors();
    cmd.stdin(stdin).stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = ctl.spawn(cmd, name).map_err(|e| match e {
        Fail::Cancelled => Error::Cancelled,
        Fail::Msg(m) | Fail::Memory(m) => Error::Failed(m),
    })?;
    let out = child.stdout.take().map(drain);
    let err = child.stderr.take().map(drain);
    let started = Instant::now();
    let status = loop {
        match ctl.try_wait(&mut child) {
            Ok(Some(s)) => break s,
            Ok(None) => {}
            Err(e) => {
                stop(&mut child, name, ctl)?;
                return Err(Error::Failed(format!("Lost {name}: {e}")));
            }
        }
        if ctl.cancelled() {
            stop(&mut child, name, ctl)?;
            return Err(Error::Cancelled);
        }
        if started.elapsed() >= timeout {
            stop(&mut child, name, ctl)?;
            return Err(Error::Failed(format!("{name} took longer than {} s and was stopped", timeout.as_secs())));
        }
        tick();
        std::thread::sleep(Duration::from_millis(30));
    };
    if ctl.cancelled() {
        return Err(Error::Cancelled);
    }
    let text = |d: Option<Drain>| d.map(Drain::finish).unwrap_or_default();
    Ok(Done { code: status.code(), stdout: text(out), stderr: text(err) })
}

/// The last 64 KB of a pipe, read on a thread so a child never blocks on it.
struct Drain(Arc<Mutex<Vec<u8>>>, std::thread::JoinHandle<()>);

fn drain(mut r: impl Read + Send + 'static) -> Drain {
    let kept = Arc::new(Mutex::new(Vec::new()));
    let k = kept.clone();
    let t = std::thread::spawn(move || {
        let mut buf = [0u8; 4096];
        while let Ok(n @ 1..) = r.read(&mut buf) {
            let mut v = k.lock().unwrap_or_else(|e| e.into_inner());
            v.extend_from_slice(&buf[..n]);
            let over = v.len().saturating_sub(64 * 1024);
            v.drain(..over);
        }
    });
    Drain(kept, t)
}

impl Drain {
    fn finish(self) -> String {
        // a grandchild may still hold the pipe: do not wait for it for ever
        let until = Instant::now() + Duration::from_secs(2);
        while !self.1.is_finished() && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(10));
        }
        let v = self.0.lock().unwrap_or_else(|e| e.into_inner());
        tools::without_colours(&String::from_utf8_lossy(&v)).into_owned()
    }
}

/// A command for a process of the engine in `dir` (its cwd): nothing of the user's Python or VapourSynth reaches it.
pub fn engine_command(dir: &Path, exe: &Path) -> Command {
    let mut c = tools::command(exe);
    for (name, _) in std::env::vars_os() {
        let n = name.to_string_lossy().to_ascii_uppercase();
        if ["PYTHON", "PIP_", "VAPOURSYNTH"].iter().any(|p| n.starts_with(p)) || n == "VIRTUAL_ENV" {
            c.env_remove(&name);
        }
    }
    c.env("PYTHONNOUSERSITE", "1");
    c.current_dir(dir);
    if exe.file_stem().is_some_and(|s| s.eq_ignore_ascii_case("python")) {
        // the ._pth file beside python.exe isolates it on Windows
        #[cfg(not(windows))]
        c.arg("-I");
        c.args(["-X", "utf8"]);
    }
    c
}

// ---------- what is installed ----------

/// An installed engine. While it (or a clone) lives, its folder cannot be removed.
#[derive(Clone, Debug)]
pub struct Engine {
    pub dir: PathBuf,
    pub python: PathBuf,
    pub vspipe: PathBuf,
    /// The VapourSynth release, e.g. "82".
    pub version: String,
    pub gpu: bool,
    /// The filters Vulkan runs faster than CUDA, or than the processor without CUDA: "nnedi3,bm3d,qtgmc", any subset, or "".
    pub vulkan: String,
    /// The filters the processor runs faster than CUDA: "dfttest" or "".
    pub cpu: String,
    /// The plugin that runs AI models is there.
    pub ort: bool,
    /// The one that runs them on the graphics card, on Linux.
    pub ncnn: bool,
    /// OpenVINO runs them on the processor, on Linux and on Windows without a DirectX 12 card.
    pub ov: bool,
    _marker: Arc<File>,
}

impl Engine {
    pub fn find(tools: &Tools) -> Option<Engine> {
        let root = root(tools);
        let (state, _) = read_state(&root).ok()?;
        Engine::open(&root, &state.current)
    }

    /// Its BestSource off Windows, which AviSynth+ can load too.
    pub(crate) fn bestsource(&self) -> PathBuf {
        let name = if cfg!(target_os = "macos") { "libbestsource.dylib" } else { "libbestsource.so" };
        self.vspipe.with_file_name("plugins").join(name)
    }

    fn open(root: &Path, id: &str) -> Option<Engine> {
        if !is_id(id) {
            return None;
        }
        let dir = root.join(id);
        if !real_dir(&dir) {
            return None;
        }
        let marker = hold(&dir.join(MARKER)).ok()?;
        let passed = std::fs::read_to_string(dir.join(PASSED)).ok()?;
        let python = python_exe(&dir);
        if !python.is_file() {
            return None;
        }
        Some(Engine {
            vspipe: vspipe_exe(&dir),
            python,
            version: value(&passed, "version")?.to_string(),
            gpu: value(&passed, "gpu") == Some("1"),
            vulkan: value(&passed, "vulkan").unwrap_or_default().to_string(),
            cpu: value(&passed, "cpu").unwrap_or_default().to_string(),
            ort: value(&passed, "ort") == Some("1"),
            ncnn: value(&passed, "ncnn") == Some("1"),
            ov: value(&passed, "ov") == Some("1"),
            dir,
            _marker: Arc::new(marker),
        })
    }

    /// What filter.py is told about the faster ways.
    pub fn faster_args(&self) -> impl Iterator<Item = String> + '_ {
        [("vulkan", &self.vulkan), ("cpu", &self.cpu)].into_iter().filter(|(_, v)| !v.is_empty()).map(|(k, v)| format!("{k}={v}"))
    }
}

fn root(tools: &Tools) -> PathBuf {
    let d = tools.dir();
    std::path::absolute(&d).unwrap_or(d).join("filters")
}

fn python_exe(dir: &Path) -> PathBuf {
    dir.join("py").join(if cfg!(windows) { "python.exe" } else { "bin/python" })
}

fn vspipe_exe(dir: &Path) -> PathBuf {
    if cfg!(windows) {
        return dir.join("py").join("Lib").join("site-packages").join("vapoursynth").join("vspipe.exe");
    }
    dir.join(format!("py/lib/python3.{PY_MINOR}/site-packages/vapoursynth/vspipe"))
}

/// The id of an install, yyyymmdd-hhmmss (UTC).
pub(crate) fn is_id(s: &str) -> bool {
    s.len() == 15 && s.bytes().enumerate().all(|(i, b)| if i == 8 { b == b'-' } else { b.is_ascii_digit() })
}

pub(crate) fn id_of(t: u64) -> String {
    // days to civil date (Howard Hinnant's algorithm)
    let z = (t / DAY) as i64 + 719_468;
    let era = z / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    let s = t % DAY;
    format!("{y:04}{m:02}{d:02}-{:02}{:02}{:02}", s / 3600, s / 60 % 60, s % 60)
}

#[doc(hidden)]
pub fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

/// A directory that is not a link or a junction.
pub(crate) fn real_dir(p: &Path) -> bool {
    std::fs::symlink_metadata(p).is_ok_and(|m| m.is_dir() && !m.file_type().is_symlink() && !reparse(&m))
}

pub(crate) fn value<'a>(text: &'a str, key: &str) -> Option<&'a str> {
    text.lines().find_map(|l| l.strip_prefix(key)?.strip_prefix('=')).map(str::trim)
}

// ---------- state.txt ----------

#[derive(Clone, Debug, Default, PartialEq)]
struct State {
    current: String,
    checked: u64,
    skip: String,
    retry_after: u64,
    /// The newest engine the last completed check saw is skipped or was left.
    skipped: bool,
}

impl State {
    fn parse(text: &str) -> State {
        let s = |k| value(text, k).unwrap_or_default().to_string();
        let id = |k| Some(s(k)).filter(|v| is_id(v)).unwrap_or_default();
        let n = |k| s(k).parse().unwrap_or(0);
        let skip = s("skip");
        // missing in an older state
        let skipped = value(text, "skipped").map_or(!skip.is_empty(), |v| v == "1");
        State { current: id("current"), checked: n("checked"), skip, retry_after: n("retry_after"), skipped }
    }

    fn text(&self) -> String {
        format!(
            "current={}\nchecked={}\nskip={}\nretry_after={}\nskipped={}\n",
            self.current, self.checked, self.skip, self.retry_after, u8::from(self.skipped)
        )
    }
}

pub(crate) fn has_passed(root: &Path, id: &str) -> bool {
    is_id(id) && real_dir(&root.join(id)) && root.join(id).join(PASSED).is_file()
}

/// The state, and whether `current` had to be found again from the folders (missing or damaged file).
fn read_state(root: &Path) -> std::io::Result<(State, bool)> {
    let text = match std::fs::read(root.join("state.txt")) {
        Ok(b) => String::from_utf8_lossy(&b).into_owned(),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(e),
    };
    let mut s = State::parse(&text);
    if has_passed(root, &s.current) {
        return Ok((s, false));
    }
    s.current = newest_passed(root)?.unwrap_or_default();
    let recovered = !s.current.is_empty();
    Ok((s, recovered))
}

fn newest_passed(root: &Path) -> std::io::Result<Option<String>> {
    let entries = match std::fs::read_dir(root) {
        Ok(e) => e,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    Ok(entries.flatten().filter_map(|e| e.file_name().into_string().ok()).filter(|n| has_passed(root, n)).max())
}

pub(crate) fn write_synced(path: &Path, text: &str) -> std::io::Result<()> {
    let mut f = File::create(path)?;
    f.write_all(text.as_bytes())?;
    f.sync_all()
}

fn write_state(root: &Path, s: &State) -> Result<(), Error> {
    save_state(root, &s.text()).map_err(|e| Error::Failed(format!("Cannot save the engine state: {e}")))
}

/// Replaces state.txt in `root` with `text`, whole or not at all.
pub(crate) fn save_state(root: &Path, text: &str) -> std::io::Result<()> {
    let tmp = root.join("state.txt.tmp");
    write_synced(&tmp, text).and_then(|()| {
        // a reader may have the old file open for a moment
        let mut tries = 0;
        loop {
            match std::fs::rename(&tmp, root.join("state.txt")) {
                Err(_) if tries < 20 => std::thread::sleep(Duration::from_millis(50)),
                r => break r,
            }
            tries += 1;
        }
    })
}

fn due(s: &State, now: u64) -> bool {
    now.abs_diff(s.checked) > DAY && now >= s.retry_after
}

/// Whether this processor can run the engine: NumPy asks for x86-64-v2, the plugins pick a build of theirs by themselves.
pub fn runs_here() -> bool {
    #[cfg(target_arch = "x86_64")]
    return is_x86_feature_detected!("sse4.2") && is_x86_feature_detected!("popcnt");
    #[cfg(not(target_arch = "x86_64"))]
    cfg!(all(target_os = "macos", target_arch = "aarch64"))
}

/// Whether an engine is installed and its daily check is due, or old versions are left to remove.
pub fn check_due(tools: &Tools) -> bool {
    let root = root(tools);
    runs_here()
        && Engine::find(tools).is_some()
        && read_state(&root).is_ok_and(|(s, recovered)| due(&s, now()) || !leftovers(&root, &s, recovered).is_empty())
}

// ---------- deleting ----------

/// Removes the old engines, unless an operation is running or the one in use is not whole.
pub fn clean(tools: &Tools) {
    let root = root(tools);
    if !root.is_dir() {
        return;
    }
    let Ok(Some(_lock)) = busy(&root) else { return };
    let Ok((s, recovered)) = read_state(&root) else { return };
    if Engine::open(&root, &s.current).is_none() {
        return;
    }
    for old in leftovers(&root, &s, recovered) {
        delete_dir(&old);
    }
}

/// Renames to <name>.del first, so a folder in use is left whole.
pub(crate) fn delete_dir(path: &Path) -> bool {
    let Some(name) = path.file_name().and_then(OsStr::to_str) else { return false };
    if name.ends_with(".del") {
        return std::fs::remove_dir_all(path).is_ok();
    }
    let Some(_free) = removable(path) else { return false };
    let del = path.with_file_name(format!("{name}.del"));
    std::fs::rename(path, &del).is_ok() && std::fs::remove_dir_all(&del).is_ok()
}

fn leftovers(root: &Path, s: &State, recovered: bool) -> Vec<PathBuf> {
    folders(root, MARKER, &|name| name == s.current || (recovered && has_passed(root, name)))
}

/// The folders in `root` that hold `marker` and that `keep` does not name, and what is left of deleted ones.
pub(crate) fn folders(root: &Path, marker: &str, keep: &dyn Fn(&str) -> bool) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(root) else { return Vec::new() };
    let mut out: Vec<PathBuf> = entries
        .flatten()
        .filter_map(|e| {
            let name = e.file_name().into_string().ok()?;
            let path = e.path();
            if !real_dir(&path) {
                return None;
            }
            if let Some(id) = name.strip_suffix(".del") {
                return is_id(id).then_some(path);
            }
            (is_id(&name) && path.join(marker).is_file() && !keep(&name)).then_some(path)
        })
        .collect();
    out.sort();
    // old .del folders first: they would block the rename
    out.sort_by_key(|p| p.extension().is_none_or(|e| e != "del"));
    out
}

/// The folder of an operation: removed on drop unless it became an engine.
pub(crate) struct NewDir(pub(crate) PathBuf, pub(crate) bool);

impl Drop for NewDir {
    fn drop(&mut self) {
        if self.1 {
            return;
        }
        // children just killed let go of their files a moment later
        let del = self.0.with_extension("del");
        for _ in 0..20 {
            // once renamed, what could not be removed is under the other name
            if delete_dir(&self.0) || !self.0.exists() && (delete_dir(&del) || !del.exists()) {
                break;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    }
}

pub(crate) fn new_dir(root: &Path, marker: &str, noun: &str) -> Result<NewDir, Error> {
    let failed = |e: std::io::Error| Error::Failed(format!("Cannot create the {noun} folder: {e}"));
    let mut t = now();
    loop {
        let dir = root.join(id_of(t));
        match std::fs::create_dir(&dir) {
            Ok(()) => {
                // the marker is the first file: it is what allows a later clean up
                write_synced(&dir.join(marker), "").map_err(failed)?;
                let guard = NewDir(dir, false);
                std::fs::create_dir(guard.0.join("tmp")).map_err(failed)?;
                return Ok(guard);
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => t += 1,
            Err(e) => return Err(failed(e)),
        }
    }
}

/// A held lock. It is unlocked, not only closed: a program being started has a copy of the open file until its own
/// code runs, and that copy would keep the lock.
pub(crate) struct Lock(File);

impl Drop for Lock {
    fn drop(&mut self) {
        let _ = self.0.unlock();
    }
}

/// The lock held for a whole operation; None when another one has it.
pub(crate) fn busy(root: &Path) -> Result<Option<Lock>, Error> {
    let failed = |e: std::io::Error| Error::Failed(format!("Cannot write in {}: {e}", root.display()));
    std::fs::create_dir_all(root).map_err(failed)?;
    let f = OpenOptions::new().create(true).write(true).truncate(false).open(root.join("busy")).map_err(failed)?;
    match f.try_lock() {
        Ok(()) => Ok(Some(Lock(f))),
        Err(std::fs::TryLockError::WouldBlock) => Ok(None),
        Err(std::fs::TryLockError::Error(e)) => Err(failed(e)),
    }
}

// ---------- what python.org and pip say ----------

pub(crate) fn hex64(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit())
}

/// The 3.14.N releases of the API list as (N, release id), highest N first.
fn python_releases(json: &str) -> Result<Vec<(u32, u64)>, String> {
    let v: Value = serde_json::from_str(json).map_err(|e| format!("Unexpected answer from python.org: {e}"))?;
    let list = v.as_array().ok_or("Unexpected answer from python.org")?;
    let prefix = format!("Python 3.{PY_MINOR}.");
    let mut out: Vec<(u32, u64)> = list
        .iter()
        .filter_map(|r| {
            let n = r["name"].as_str()?.strip_prefix(&prefix)?.parse().ok()?;
            let id = r["resource_uri"].as_str()?.trim_end_matches('/').rsplit('/').next()?.parse().ok()?;
            Some((n, id))
        })
        .collect();
    out.sort_by(|a, b| b.0.cmp(&a.0));
    Ok(out)
}

#[derive(Clone, Debug, Default, PartialEq)]
struct Python {
    version: String,
    sha256: String,
    /// The release of the python-build-standalone build; "" on Windows. A new build of the same version is no update: they come often,
    /// and each would install the whole engine again.
    build: String,
}

impl Python {
    fn url(&self) -> String {
        if self.build.is_empty() {
            return format!("https://www.python.org/ftp/python/{0}/python-{0}-embed-amd64.zip", self.version);
        }
        format!("{BUILDS}/{0}/cpython-{1}%2B{0}{BUILD_END}", self.build, self.version)
    }
}

/// The release that python-build-standalone's own file calls the newest.
fn newest_build(json: &str) -> Option<String> {
    let v: Value = serde_json::from_str(json).ok()?;
    let tag = v["tag"].as_str()?;
    (!tag.is_empty() && tag.bytes().all(|b| b.is_ascii_digit())).then(|| tag.to_string())
}

/// The newest Python 3.14 for this system in the SHA256SUMS of the release `build`.
fn python_build(sums: &str, build: &str) -> Option<Python> {
    let end = format!("+{build}{BUILD_END}");
    let (n, sha256) = sums
        .lines()
        .filter_map(|l| {
            let (sha, file) = l.split_once(char::is_whitespace)?;
            let n: u32 = file.trim().strip_prefix(&format!("cpython-3.{PY_MINOR}."))?.strip_suffix(&end)?.parse().ok()?;
            hex64(sha).then(|| (n, sha.to_ascii_lowercase()))
        })
        .max()?;
    Some(Python { version: format!("3.{PY_MINOR}.{n}"), sha256, build: build.to_string() })
}

/// The embeddable zip among the files of release 3.14.`n`.
fn python_file(json: &str, n: u32) -> Option<Python> {
    let v: Value = serde_json::from_str(json).ok()?;
    let p = Python { version: format!("3.{PY_MINOR}.{n}"), ..Python::default() };
    let url = p.url();
    let sha = v.as_array()?.iter().find(|f| f["url"].as_str() == Some(&url))?["sha256_sum"].as_str()?;
    hex64(sha).then(|| Python { sha256: sha.to_ascii_lowercase(), ..p })
}

/// A package name as PyPI compares it.
fn normal(name: &str) -> String {
    let parts: Vec<&str> = name.split(['-', '_', '.']).filter(|p| !p.is_empty()).collect();
    parts.join("-").to_ascii_lowercase()
}

/// lock.txt from pip's report, after checking every entry of it.
fn lock_from_report(json: &str, wanted: &[&str]) -> Result<String, String> {
    let v: Value = serde_json::from_str(json).map_err(|e| format!("Unreadable pip report: {e}"))?;
    let list = v["install"].as_array().filter(|l| !l.is_empty()).ok_or("pip's report lists no packages")?;
    let mut lines = Vec::new();
    let mut names = Vec::new();
    for item in list {
        let name = item["metadata"]["name"].as_str().map(normal).unwrap_or_default();
        let version = item["metadata"]["version"].as_str().unwrap_or_default();
        let plain = |s: &str, extra: &str| !s.is_empty() && s.chars().all(|c| c.is_ascii_alphanumeric() || extra.contains(c));
        if !plain(&name, "-") || !plain(version, ".+!_-") {
            return Err(format!("Bad package in pip's report: {name:?} {version:?}"));
        }
        let info = &item["download_info"];
        let url = info["url"].as_str().unwrap_or_default();
        let file = url.split(['#', '?']).next().unwrap_or_default();
        if !url.starts_with("https://files.pythonhosted.org/") || !file.ends_with(".whl") {
            return Err(format!("{name}: not a wheel from PyPI: {url}"));
        }
        if item["is_direct"].as_bool() != Some(false) {
            return Err(format!("{name}: a direct reference is not accepted"));
        }
        let sha = info["archive_info"]["hashes"]["sha256"].as_str().filter(|s| hex64(s)).ok_or_else(|| format!("{name}: no sha256"))?;
        let pinned = [(NCNN, NCNN_SHA256), (OPENVINO, OPENVINO_SHA256)];
        if pinned.iter().any(|(p, hash)| p.starts_with(&format!("{name}==")) && !sha.eq_ignore_ascii_case(hash)) {
            return Err(format!("{name}: not the expected file"));
        }
        lines.push(format!("{name}=={version} --hash=sha256:{}\n", sha.to_ascii_lowercase()));
        names.push(name);
    }
    for wanted in wanted {
        let wanted = normal(wanted.split(['[', '>', '=', '<']).next().unwrap_or_default());
        if !names.contains(&wanted) {
            return Err(format!("pip's report lacks {wanted}"));
        }
    }
    lines.sort();
    Ok(lines.concat())
}

fn digest(lock: &str, python: &str) -> String {
    sha256_hex(format!("{lock}python={python}\nselftest={SELFTEST_REV}\nvcrt={VCRT}\n").as_bytes())
}

/// The last result line: Ok(rest) for "ok", Err(detail) for "fail"; None when the script did not get that far.
pub(crate) fn result_line(stdout: &str) -> Option<Result<String, String>> {
    let line = stdout.lines().rev().find_map(|l| l.strip_prefix(RESULT))?.trim();
    if let Some(rest) = line.strip_prefix("ok") {
        return Some(Ok(rest.trim().to_string()));
    }
    Some(Err(line.strip_prefix("fail ")?.to_string()))
}

/// Frame count and size of a 4:2:0 10-bit y4m.
fn check_y4m(path: &Path) -> Result<(), String> {
    let data = std::fs::read(path).map_err(|e| format!("no output: {e}"))?;
    let head = data.iter().position(|&b| b == b'\n').ok_or("the output is empty")?;
    let words = String::from_utf8_lossy(&data[..head]).into_owned();
    let has = |w: String| words.split(' ').any(|x| x == w);
    if !words.starts_with("YUV4MPEG2") || !has(format!("W{WIDTH}")) || !has(format!("H{HEIGHT}")) {
        return Err(format!("wrong output: {words}"));
    }
    let frame = WIDTH * HEIGHT * 3;
    let mut rest = &data[head + 1..];
    let mut count = 0;
    while let Some(r) = rest.strip_prefix(b"FRAME\n").filter(|r| r.len() >= frame) {
        rest = &r[frame..];
        count += 1;
    }
    if count != FRAMES || !rest.is_empty() {
        return Err(format!("wrong output: {count} frames of {FRAMES}"));
    }
    Ok(())
}

pub(crate) fn tail(text: &str) -> String {
    let lines: Vec<&str> = text.lines().filter(|l| !l.trim().is_empty()).collect();
    lines[lines.len().saturating_sub(12)..].join("\n")
}

// ---------- an operation ----------

enum Verdict {
    /// The self-test ran and reported it: this lock is not tried again.
    Reported(String),
    Other(Error),
}

impl From<Error> for Verdict {
    fn from(e: Error) -> Verdict {
        Verdict::Other(e)
    }
}

/// curl saving to `to`, run in `dir`; the URL is the last argument, added by the caller.
pub(crate) fn curl(dir: &Path, to: &Path, timeout: Duration) -> Command {
    let mut c = tools::system_command("curl");
    c.current_dir(dir);
    c.args(["-q", "--fail", "--location", "--silent", "--show-error", "--proto", "=https", "--proto-redir", "=https"]);
    c.args(["--connect-timeout", "30", "--speed-limit", "1", "--speed-time", "60", "--max-time"]);
    c.arg(timeout.as_secs().to_string()).arg("-o").arg(to);
    c
}

/// Whether the system folder `system` holds the Visual C++ DLLs the tools need.
#[doc(hidden)]
pub fn vcrt_in(system: &Path) -> bool {
    ["msvcp140.dll", "vcruntime140.dll", "vcruntime140_1.dll"].iter().all(|d| system.join(d).is_file())
}

/// Unpacks the DLLs of `wheel` in `tmp`, their hash and signatures checked; returns their folder. `run` runs tar in
/// the folder given.
pub(crate) fn unpack_vcrt(
    steps: &dyn Steps,
    wheel: &Path,
    tmp: &Path,
    run: &dyn Fn(Command, &Path) -> Result<(), Error>,
) -> Result<PathBuf, Error> {
    let failed = |e: std::io::Error| Error::Failed(format!("Cannot add the Visual C++ files: {e}"));
    let data = std::fs::read(wheel).map_err(failed)?;
    if sha256_hex(&data) != steps.vcrt_sha256() {
        return Err(Error::Failed("Visual C++ files: the download does not match its sha256".into()));
    }
    let out = tmp.join("vcrt");
    std::fs::create_dir_all(&out).map_err(failed)?;
    std::fs::write(tmp.join(VCRT_FILE), data).map_err(failed)?;
    let mut c = tools::command(&system_dir().join("tar.exe"));
    c.current_dir(&out).arg("-xf").arg(format!("..\\{VCRT_FILE}"));
    c.args(VCRT_DLLS.map(|d| format!("{VCRT_DIR}/{d}")));
    run(c, &out)?;
    let from = out.join(VCRT_DIR);
    if let Some(d) = VCRT_DLLS.iter().find(|d| !steps.microsoft(&from.join(d))) {
        return Err(Error::Failed(format!("Visual C++ files: {d} is not signed by Microsoft")));
    }
    Ok(from)
}

struct Op<'a> {
    steps: &'a dyn Steps,
    tools: Tools,
    root: PathBuf,
    /// the packages of this system
    wanted: Vec<&'static str>,
    ctl: &'a Control,
    progress: &'a mut dyn FnMut(String, f32),
    /// the folder of this operation, and its tmp
    dir: PathBuf,
    tmp: PathBuf,
}

impl Op<'_> {
    fn stage(&mut self, name: &str, fraction: f32) -> Result<(), Error> {
        if self.ctl.cancelled() {
            return Err(Error::Cancelled);
        }
        (self.progress)(name.to_string(), fraction);
        Ok(())
    }

    fn run(&self, mut cmd: Command, name: &str, timeout: Duration) -> Result<Done, Error> {
        cmd.env("TEMP", &self.tmp).env("TMP", &self.tmp).env("TMPDIR", &self.tmp);
        self.steps.run(cmd, name, timeout, self.ctl)
    }

    fn ok(&self, cmd: Command, name: &str, timeout: Duration) -> Result<Done, Error> {
        let done = self.run(cmd, name, timeout)?;
        if done.code != Some(0) {
            return Err(Error::Failed(format!("{name} failed: {}", tail(&done.stderr))));
        }
        Ok(done)
    }

    fn download(&self, url: &str, to: &Path, timeout: Duration) -> Result<(), Error> {
        let mut c = curl(&self.tmp, to, timeout);
        c.arg(url);
        self.ok(c, "Download", timeout).map(drop).map_err(|e| e.download(url))
    }

    fn read(&self, url: &str, name: &str) -> Result<String, Error> {
        let to = self.tmp.join(name);
        self.download(url, &to, API_TIME)?;
        std::fs::read_to_string(&to).map_err(|e| Error::Failed(format!("Cannot read the answer of {url}: {e}")))
    }

    /// The pip wheel, its hash checked.
    fn pip(&self) -> Result<PathBuf, Error> {
        self.wheel(PIP_FILE, PIP_URL, &self.steps.pip_sha256(), "pip")
    }

    /// A wheel of a fixed version, kept beside the engines.
    fn wheel(&self, file: &str, url: &str, sha: &str, name: &str) -> Result<PathBuf, Error> {
        let path = self.root.join(file);
        let good = |p: &Path| std::fs::read(p).is_ok_and(|b| sha256_hex(&b) == sha);
        if good(&path) {
            return Ok(path);
        }
        let new = self.tmp.join(file);
        self.download(url, &new, INSTALL_TIME)?;
        if !good(&new) {
            return Err(Error::Failed(format!("{name}: the download does not match its sha256")));
        }
        std::fs::rename(&new, &path).map_err(|e| Error::Failed(format!("Cannot keep {name}: {e}")))?;
        Ok(path)
    }

    /// The wheel with the Visual C++ DLLs, its hash checked.
    fn vcrt(&self) -> Result<PathBuf, Error> {
        self.wheel(VCRT_FILE, VCRT_URL, &self.steps.vcrt_sha256(), "Visual C++ files")
    }

    /// The Visual C++ DLLs beside python.exe and vspipe.exe; a file already there stays.
    fn add_vcrt(&self, engine: &Path) -> Result<(), Error> {
        if !cfg!(windows) {
            return Ok(());
        }
        let failed = |e: std::io::Error| Error::Failed(format!("Cannot add the Visual C++ files: {e}"));
        let wheel = self.vcrt()?;
        let from = unpack_vcrt(self.steps, &wheel, &self.tmp, &|c, _| {
            self.ok(c, "Unpacking the Visual C++ files", INSTALL_TIME).map(drop)
        })?;
        for to in [engine.join("py"), vspipe_exe(engine).with_file_name("")] {
            for d in VCRT_DLLS {
                if !to.join(d).exists() {
                    std::fs::copy(from.join(d), to.join(d)).map_err(failed)?;
                }
            }
        }
        Ok(())
    }

    fn python_cmd(&self, engine: &Path) -> Command {
        let mut c = engine_command(engine, &python_exe(engine));
        c.current_dir(&self.dir).arg("-B");
        c
    }

    fn pip_cmd(&self, engine: &Path) -> Result<Command, Error> {
        let pip = self.pip()?;
        let mut c = self.python_cmd(engine);
        c.arg(pip.join("pip")).args(["--isolated", "--no-input", "--disable-pip-version-check", "--no-cache-dir", "install"]);
        c.args(["--only-binary", ":all:", "--index-url", PYPI]);
        c.env("PIP_CONFIG_FILE", if cfg!(windows) { "nul" } else { "/dev/null" });
        Ok(c)
    }

    fn starts(&self, engine: &Path) -> Result<bool, Error> {
        let mut c = self.python_cmd(engine);
        c.args(["-c", "pass"]);
        let started = Instant::now();
        match self.run(c, "Python", MIN) {
            Ok(d) => Ok(d.code == Some(0)),
            Err(Error::Cancelled) => Err(Error::Cancelled),
            // too slow is not broken: a good engine must not be replaced for it
            Err(e) if started.elapsed() >= MIN => Err(e),
            Err(_) => Ok(false),
        }
    }

    fn newest_python(&self, current: Option<&Python>) -> Result<Python, Error> {
        if !cfg!(windows) {
            // python.org has no Python for Linux or macOS that runs from any folder
            let build = newest_build(&self.read(NEWEST_BUILD, "build.json")?);
            let found = match build {
                Some(b) => python_build(&self.read(&format!("{BUILDS}/{b}/SHA256SUMS"), "SHA256SUMS")?, &b),
                None => None,
            };
            return found.or_else(|| current.cloned()).ok_or_else(|| Error::Failed(format!("python-build-standalone lists no usable Python 3.{PY_MINOR}")));
        }
        let list = self.read(&format!("{API}/release/?is_published=true&pre_release=false&version=3"), "releases.json")?;
        for (n, id) in python_releases(&list)?.into_iter().take(5) {
            let files = self.read(&format!("{API}/release_file/?release={id}"), "files.json")?;
            if let Some(p) = python_file(&files, n) {
                return Ok(p);
            }
        }
        current.cloned().ok_or_else(|| Error::Failed(format!("python.org lists no usable Python 3.{PY_MINOR}")))
    }

    /// Downloads and unpacks Python into the new folder.
    fn unpack_python(&self, python: &Python) -> Result<(), Error> {
        let failed = |e: std::io::Error| Error::Failed(format!("Cannot set up Python: {e}"));
        let zip = self.tmp.join("py.zip");
        self.download(&python.url(), &zip, INSTALL_TIME)?;
        if sha256_hex(&std::fs::read(&zip).map_err(failed)?) != python.sha256 {
            return Err(Error::Failed("Python: the download does not match its sha256".into()));
        }
        let py = self.dir.join("py");
        std::fs::create_dir_all(&py).map_err(failed)?;
        let mut c = tools::system_command("tar");
        c.current_dir(&py);
        if !cfg!(windows) {
            // its files are all in one folder; root would keep the owner of the archive
            c.args(["-xzf", "../tmp/py.zip", "--strip-components=1", "--no-same-owner"]);
            return self.ok(c, "Unpacking Python", INSTALL_TIME).map(drop);
        }
        c.args(["-xf", "..\\tmp\\py.zip"]);
        self.ok(c, "Unpacking Python", INSTALL_TIME)?;
        let pth = format!("python3{PY_MINOR}.zip\r\n.\r\nLib/site-packages\r\nimport site\r\n");
        std::fs::write(py.join(format!("python3{PY_MINOR}._pth")), pth).map_err(failed)
    }

    fn script(&self) -> Result<PathBuf, Error> {
        let path = self.dir.join("selftest.vpy");
        std::fs::write(&path, SELFTEST).map_err(|e| Error::Failed(format!("Cannot write the self-test: {e}")))?;
        Ok(path)
    }

    fn resolve(&mut self, engine: &Path) -> Result<String, Error> {
        self.stage("Resolving packages", 0.15)?;
        let report = self.tmp.join("report.json");
        let mut c = self.pip_cmd(engine)?;
        c.args(["--dry-run", "--ignore-installed", "--uploaded-prior-to", "P3D", "--report"]).arg(&report).args(&self.wanted);
        self.ok(c, "Resolving packages", RESOLVE_TIME).map_err(|e| match e {
            Error::Failed(m) => Error::Failed(format!("{m}\nBehind a proxy, set HTTPS_PROXY.")),
            e => e,
        })?;
        let json = std::fs::read_to_string(&report).map_err(|e| Error::Failed(format!("No pip report: {e}")))?;
        Ok(lock_from_report(&json, &self.wanted)?)
    }

    /// Installs the lock into the new folder and tests it. Returns the version and the lines of `passed`.
    fn install(&mut self, lock: &str) -> Result<(String, String), Verdict> {
        let failed = |e: std::io::Error| Error::Failed(format!("Cannot write the engine: {e}"));
        std::fs::write(self.dir.join("lock.txt"), lock).map_err(failed)?;
        self.stage("Installing packages", 0.25)?;
        let dir = self.dir.clone();
        let mut c = self.pip_cmd(&dir)?;
        c.args(["--require-hashes", "--no-deps", "--no-compile", "-r", "lock.txt"]);
        self.ok(c, "Installing packages", INSTALL_TIME)?;
        delete_pdb(&dir.join("py"));
        if cfg!(target_os = "macos") {
            name_dylib(&vspipe_exe(&dir).with_file_name("plugins")).map_err(failed)?;
        }
        if cfg!(target_os = "linux") {
            put_ncnn_aside(vspipe_exe(&dir).parent().unwrap()).map_err(failed)?;
            put_ov_aside(vspipe_exe(&dir).parent().unwrap()).map_err(failed)?;
        }
        // Windows has it only without a DirectX 12 card
        let windows_ov = cfg!(windows) && lock.contains("vapoursynth-mlrt-ov==");
        if windows_ov {
            let vapoursynth = vspipe_exe(&dir).parent().unwrap().to_path_buf();
            put_ov_aside(&vapoursynth).and_then(|()| slim_ov(&vapoursynth.join("aside/ov"))).map_err(failed)?;
        }
        self.add_vcrt(&dir)?;

        self.stage("Testing the engine", 0.85)?;
        let script = self.script()?;
        let clip = self.tmp.join("clip.mkv");
        let mut c = tools::command(&self.tools.ffmpeg);
        c.current_dir(&self.tmp).args(["-y", "-hide_banner", "-loglevel", "error", "-nostdin", "-f", "lavfi", "-i"]);
        c.arg(format!("testsrc2=size={WIDTH}x{HEIGHT}:rate=24"));
        c.args(["-frames:v", &FRAMES.to_string(), "-pix_fmt", "yuv420p", "-c:v", "ffv1"]).arg(&clip);
        self.ok(c, "Making the test clip (ffmpeg)", TEST_TIME)?;

        let out = self.tmp.join("python.y4m");
        let mut c = self.python_cmd(&dir);
        c.arg(&script).arg("full").arg(&clip).arg(&out);
        let done = self.run(c, "Self-test", TEST_TIME)?;
        let rest = match result_line(&done.stdout) {
            Some(Err(why)) => return Err(Verdict::Reported(why)),
            Some(Ok(rest)) if done.code == Some(0) => rest,
            _ if done.code == Some(NO_DLL) => return Err(Error::Failed(NEEDS_VCRT.into()).into()),
            _ => return Err(Error::Failed(format!("The self-test crashed: {}", tail(&done.stderr))).into()),
        };
        check_y4m(&out).map_err(|e| Verdict::Reported(format!("render: {e}")))?;

        // elsewhere it reads where Python is from a file in the user's settings folder; nothing here runs it
        if cfg!(windows) {
            let out = self.tmp.join("vspipe.y4m");
            let mut c = engine_command(&dir, &vspipe_exe(&dir));
            let mut arg = std::ffi::OsString::from("clip=");
            arg.push(&clip);
            c.args(["-c", "y4m", "-a"]).arg(arg).arg(&script).arg(&out);
            let done = self.run(c, "vspipe", TEST_TIME)?;
            match done.code {
                Some(0) => check_y4m(&out).map_err(|e| Verdict::Reported(format!("vspipe: {e}")))?,
                // its own error exit; anything else is a crash
                Some(1) => return Err(Verdict::Reported(format!("vspipe: {}", tail(&done.stderr)))),
                Some(NO_DLL) => return Err(Error::Failed(NEEDS_VCRT.into()).into()),
                _ => return Err(Error::Failed(format!("vspipe crashed: {}", tail(&done.stderr))).into()),
            }
        }

        let mut ov = false;
        if cfg!(target_os = "linux") || windows_ov {
            let mut c = self.python_cmd(&dir);
            c.arg(&script).arg("ov").arg(&clip);
            ov = match self.run(c, "OpenVINO test", TEST_TIME) {
                Ok(d) => d.code == Some(0) && matches!(result_line(&d.stdout), Some(Ok(_))),
                Err(Error::Cancelled) => return Err(Error::Cancelled.into()),
                Err(_) => false,
            };
        }

        self.stage("Testing the GPU", 0.95)?;
        let mut c = self.python_cmd(&dir);
        c.arg(&script).arg("gpu").arg(&clip);
        let gpu = match self.run(c, "GPU test", TEST_TIME) {
            Ok(d) => d.code == Some(0) && matches!(result_line(&d.stdout), Some(Ok(_))),
            Err(Error::Cancelled) => return Err(Error::Cancelled.into()),
            Err(_) => false,
        };
        let faster = self.speed_test(&dir, &script, gpu, "")?;
        let version = value(&rest.replace(' ', "\n"), "version").unwrap_or_default().to_string();
        let gpu_missing = value(&rest.replace(' ', "\n"), "gpu_missing").unwrap_or_default().to_string();
        let ort = value(&rest.replace(' ', "\n"), "ort").unwrap_or_default().to_string();
        let ncnn = value(&rest.replace(' ', "\n"), "ncnn").unwrap_or_default().to_string();
        let passed = format!("version={version}\ngpu={}\ngpu_missing={gpu_missing}\n{faster}ort={ort}\nncnn={ncnn}\nov={}\n", u8::from(gpu), u8::from(ov));
        Ok((version, passed))
    }

    /// The lines of `passed` with the filters that run faster another way; none found is no error. Without an answer, those of `old` stay.
    fn speed_test(&self, engine: &Path, script: &Path, gpu: bool, old: &str) -> Result<String, Error> {
        let mut c = self.python_cmd(engine);
        c.arg(script).arg(if gpu { "cuda" } else { "vulkan" });
        let said = match self.run(c, "Speed test", TEST_TIME) {
            Ok(d) if d.code == Some(0) => result_line(&d.stdout).and_then(Result::ok).unwrap_or_default().replace(' ', "\n"),
            Err(Error::Cancelled) => return Err(Error::Cancelled),
            _ => String::new(),
        };
        let of = |key| value(if said.is_empty() { old } else { &said }, key).unwrap_or_default();
        Ok(format!("vulkan={}\ncpu={}\nspeed={SPEED_TEST}\n", of("vulkan"), of("cpu")))
    }

    /// An engine from before the current speed test gets its lines without a new install.
    fn add_speed(&mut self, e: &Engine) -> Result<(), Error> {
        let path = e.dir.join(PASSED);
        let Ok(passed) = std::fs::read_to_string(&path) else { return Ok(()) };
        if value(&passed, "speed") == Some(SPEED_TEST) {
            return Ok(());
        }
        self.stage("Testing the GPU", 0.95)?;
        let faster = self.speed_test(&e.dir, &self.script()?, e.gpu, &passed)?;
        let kept: String = passed.lines().filter(|l| !["vulkan=", "cpu=", "speed="].iter().any(|k| l.starts_with(k))).map(|l| format!("{l}\n")).collect();
        // whole or not at all; a failure is tried again by the next update
        let new = e.dir.join("passed.tmp");
        let _ = write_synced(&new, &(kept + &faster)).and_then(|()| std::fs::rename(&new, &path));
        Ok(())
    }

    /// The namespace part of the self-test on an installed engine.
    fn healthy(&self, engine: &Path) -> Result<bool, Error> {
        let script = self.script()?;
        let mut c = self.python_cmd(engine);
        c.arg(script).arg("names");
        // a timeout or a spawn failure says nothing about the engine
        let d = self.run(c, "Checking the engine", TEST_TIME)?;
        Ok(d.code == Some(0) && matches!(result_line(&d.stdout), Some(Ok(_))))
    }

    fn update(&mut self, kind: Kind) -> Result<Outcome, Error> {
        let (mut state, recovered) = read_state(&self.root).map_err(|e| Error::Failed(format!("Cannot read the engine state: {e}")))?;
        let current = Engine::open(&self.root, &state.current);
        if kind == Kind::Check && current.is_none() {
            return Err(Error::Failed("The filter engine is not installed".into()));
        }
        let recovered = recovered || current.is_none();
        for old in leftovers(&self.root, &state, recovered) {
            delete_dir(&old);
        }
        if kind == Kind::Check && !due(&state, now()) {
            return Ok(Outcome::UpToDate);
        }

        if !self.tools.ffmpeg.is_file() {
            return Err(Error::Failed("ffmpeg not found: it is needed to test the engine".into()));
        }
        let tools_dir = self.tools.dir();
        if cfg!(windows) && tools_dir.to_string_lossy().chars().count() > PATH_MAX {
            return Err(Error::Failed(format!("The tools folder path is longer than {PATH_MAX} characters: {}", tools_dir.display())));
        }
        if free_space(&self.root).is_some_and(|n| n < FREE_NEEDED) {
            return Err(Error::Failed("The filter engine needs 3 GB of free disk space".into()));
        }

        let mut new = new_dir(&self.root, MARKER, "engine")?;
        self.dir = new.0.clone();
        self.tmp = new.0.join("tmp");

        let installed = current.as_ref().and_then(|e| {
            let m = std::fs::read_to_string(e.dir.join(MARKER)).ok()?;
            let build = value(&m, "python_build").unwrap_or_default().to_string();
            Some(Python { version: value(&m, "python")?.to_string(), sha256: value(&m, "python_sha256")?.to_string(), build })
        });
        self.stage("Looking for Python", 0.02)?;
        // the small files first: without them the big downloads would be for nothing
        self.pip()?;
        if cfg!(windows) {
            self.vcrt()?;
        }
        let python = self.newest_python(installed.as_ref())?;
        let build = if python.build.is_empty() { String::new() } else { format!("python_build={}\n", python.build) };
        let marker = format!("python={}\npython_sha256={}\n{build}vcrt={VCRT}\n", python.version, python.sha256);
        write_synced(&self.dir.join(MARKER), &marker).map_err(|e| Error::Failed(format!("Cannot write the engine: {e}")))?;

        let broken = match &current {
            Some(e) => !self.starts(&e.dir)?,
            None => false,
        };
        let reuse = match &current {
            Some(e) if !broken && installed.as_ref().is_some_and(|p| p.version == python.version) => Some(e.dir.clone()),
            _ => None,
        };
        let resolver = match &reuse {
            Some(d) => d.clone(),
            None => {
                self.stage("Downloading Python", 0.05)?;
                self.unpack_python(&python)?;
                self.dir.clone()
            }
        };
        let lock = self.resolve(&resolver)?;
        let digest = digest(&lock, &python.version);

        if let (Some(e), Some(p)) = (&current, &installed) {
            let same = p.version == python.version
                && std::fs::read_to_string(e.dir.join("lock.txt")).is_ok_and(|t| t == lock)
                && std::fs::read_to_string(e.dir.join(MARKER)).is_ok_and(|m| value(&m, "vcrt") == Some(VCRT));
            if same && !broken {
                if self.healthy(&e.dir)? {
                    self.add_speed(e)?;
                    state.checked = now();
                    state.skipped = false;
                    write_state(&self.root, &state)?;
                    return Ok(Outcome::UpToDate);
                }
            }
        }
        if kind == Kind::Check && digest == state.skip {
            state.checked = now();
            state.skipped = true;
            write_state(&self.root, &state)?;
            return Ok(Outcome::Skipped);
        }

        let done = (|| {
            if reuse.is_some() {
                self.stage("Downloading Python", 0.2)?;
                self.unpack_python(&python)?;
            }
            self.install(&lock)
        })();
        let (version, passed) = match done {
            Ok(v) => v,
            Err(Verdict::Other(Error::Cancelled)) => return Err(Error::Cancelled),
            Err(e) => {
                state.retry_after = now() + 7 * DAY;
                state.skipped = true;
                let why = match e {
                    Verdict::Reported(why) => {
                        state.skip = digest;
                        format!("The new engine failed its self-test at {why}")
                    }
                    Verdict::Other(e) => e.to_string(),
                };
                write_state(&self.root, &state)?;
                return Err(Error::Failed(why));
            }
        };

        self.stage("Finishing", 0.99)?;
        let failed = |e: std::io::Error| Error::Failed(format!("Cannot finish the engine: {e}"));
        let before = state.clone();
        let finished = (|| {
            // a scanner may hold a new file for a moment
            let mut tries = 0;
            while let Err(e) = std::fs::remove_dir_all(&self.tmp) {
                if tries == 20 {
                    return Err(failed(e));
                }
                tries += 1;
                std::thread::sleep(Duration::from_millis(100));
            }
            write_synced(&self.dir.join(PASSED), &passed).map_err(failed)?;
            state.current = self.dir.file_name().and_then(OsStr::to_str).unwrap_or_default().to_string();
            state.checked = now();
            state.retry_after = 0;
            state.skipped = false;
            if state.skip == digest {
                state.skip.clear();
            }
            write_state(&self.root, &state)
        })();
        if let Err(e) = finished {
            // the first error is the one to report
            let _ = write_state(&self.root, &State { retry_after: now() + 7 * DAY, skipped: true, ..before });
            return Err(e);
        }
        new.1 = true;
        // after an automatic update a conversion may still use the old one: a later pass removes it
        if kind == Kind::Install {
            drop(current);
            for old in leftovers(&self.root, &state, recovered) {
                delete_dir(&old);
            }
        }
        (self.progress)("Done".to_string(), 1.0);
        Ok(Outcome::Installed { version })
    }
}

fn delete_pdb(dir: &Path) {
    let Ok(entries) = std::fs::read_dir(dir) else { return };
    for e in entries.flatten() {
        let p = e.path();
        if real_dir(&p) {
            delete_pdb(&p);
        } else if p.extension().is_some_and(|x| x.eq_ignore_ascii_case("pdb")) {
            let _ = std::fs::remove_file(p);
        }
    }
}

/// VapourSynth on macOS loads only .dylib plugins, and DFTTest's wheel has a .so. Nothing to do once a wheel is right.
fn name_dylib(plugins: &Path) -> std::io::Result<()> {
    let so = plugins.join("libdfttest2_gcc.so");
    if so.is_file() { std::fs::rename(&so, so.with_extension("dylib")) } else { Ok(()) }
}

/// filter.py loads it when a model is to run on the card: it must not be in the folder VapourSynth loads by itself.
/// Its libraries are still found from the new folder.
fn put_ncnn_aside(vapoursynth: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(vapoursynth.join("ncnn"))?;
    std::fs::rename(vapoursynth.join("plugins/libvsncnn.so"), vapoursynth.join("ncnn/libvsncnn.so"))
}

/// As put_ncnn_aside(): the folder stays as deep, for its libraries to be found.
fn put_ov_aside(vapoursynth: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(vapoursynth.join("aside"))?;
    std::fs::rename(vapoursynth.join("plugins/ov"), vapoursynth.join("aside/ov"))
}

/// Leaves of the Windows plugin only vsov.dll and, beside it, OPENVINO_KEPT.
fn slim_ov(ov: &Path) -> std::io::Result<()> {
    for (dir, kept) in [(ov.to_path_buf(), &["vsov.dll", "vsov"][..]), (ov.join("vsov"), &OPENVINO_KEPT[..])] {
        for entry in std::fs::read_dir(dir)? {
            let entry = entry?;
            if !kept.iter().any(|k| entry.file_name().eq_ignore_ascii_case(k)) {
                std::fs::remove_file(entry.path())?;
            }
        }
    }
    Ok(())
}

const NOT_AVAILABLE: &str = "The filter engine is not available on this system";

/// Installs or updates the engine. `progress` gets the stage and a fraction 0..1. A cancelled `control`
/// stays cancelled: give each call a new one.
pub fn update(tools: &Tools, kind: Kind, control: &Control, progress: &mut dyn FnMut(String, f32)) -> Result<Outcome, Error> {
    update_with(&Real, tools, kind, control, progress)
}

#[doc(hidden)]
pub fn update_with(
    steps: &dyn Steps,
    tools: &Tools,
    kind: Kind,
    control: &Control,
    progress: &mut dyn FnMut(String, f32),
) -> Result<Outcome, Error> {
    if !runs_here() {
        return Err(Error::Failed(NOT_AVAILABLE.into()));
    }
    tools::updates::need(&["curl", "tar", "gzip"])?;
    let root = root(tools);
    let Some(_lock) = busy(&root)? else { return Ok(Outcome::Busy) };
    let wanted = requirements(std::env::consts::OS, steps.nvenc(), steps.card());
    let mut op = Op { steps, tools: tools.absolute(), root, wanted, ctl: control, progress, dir: PathBuf::new(), tmp: PathBuf::new() };
    op.update(kind)
}

/// What the last completed check said, and when (0: never). Reads the state only.
pub fn status(tools: &Tools) -> (Status, u64) {
    match read_state(&root(tools)) {
        Ok((s, false)) if s.checked > 0 => {
            let status = if s.skipped { Status::Skipped(String::new()) } else { Status::Current };
            (status, s.checked)
        }
        _ => (Status::Unknown, 0),
    }
}

// ---------- Win32 ----------

/// Lowercase hex.
#[doc(hidden)]
#[cfg(windows)]
pub fn sha256_hex(data: &[u8]) -> String {
    use windows_sys::Win32::Security::Cryptography::{BCryptHash, BCRYPT_SHA256_ALG_HANDLE};
    let mut out = [0u8; 32];
    // SAFETY: the pseudo handle of SHA-256, and buffers with their own lengths.
    let status = unsafe {
        BCryptHash(BCRYPT_SHA256_ALG_HANDLE, std::ptr::null(), 0, data.as_ptr(), data.len() as u32, out.as_mut_ptr(), 32)
    };
    // an empty string matches no hash
    if status != 0 || data.len() > u32::MAX as usize {
        return String::new();
    }
    out.iter().map(|b| format!("{b:02x}")).collect()
}

#[cfg(not(windows))]
pub fn sha256_hex(data: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    Sha256::digest(data).iter().map(|b| format!("{b:02x}")).collect()
}

/// No error boxes from a child that lacks a DLL or crashes: children inherit the mode.
#[cfg(windows)]
fn quiet_errors() {
    use windows_sys::Win32::System::Diagnostics::Debug::{GetErrorMode, SetErrorMode, SEM_FAILCRITICALERRORS, SEM_NOGPFAULTERRORBOX};
    // SAFETY: plain calls on the process's error mode.
    unsafe {
        SetErrorMode(GetErrorMode() | SEM_FAILCRITICALERRORS | SEM_NOGPFAULTERRORBOX);
    }
}

#[cfg(not(windows))]
fn quiet_errors() {}

/// The organization (O=) of the certificate that signed the file; the signature itself is not checked here.
#[cfg(windows)]
fn organization(file: &Path) -> Option<String> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Security::Cryptography::*;
    let path: Vec<u16> = file.as_os_str().encode_wide().chain(Some(0)).collect();
    let (mut store, mut msg) = (std::ptr::null_mut(), std::ptr::null_mut());
    // SAFETY: a NUL terminated path; only the store and the message are asked for, and both are closed below.
    let found = unsafe {
        CryptQueryObject(
            CERT_QUERY_OBJECT_FILE,
            path.as_ptr().cast(),
            CERT_QUERY_CONTENT_FLAG_PKCS7_SIGNED_EMBED,
            CERT_QUERY_FORMAT_FLAG_BINARY,
            0,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            &mut store,
            &mut msg,
            std::ptr::null_mut(),
        )
    };
    if found == 0 {
        return None;
    }
    let name = (|| {
        let mut size = 0u32;
        // SAFETY: asks for the size, then fills an aligned buffer of at least that size.
        unsafe {
            if CryptMsgGetParam(msg, CMSG_SIGNER_CERT_INFO_PARAM, 0, std::ptr::null_mut(), &mut size) == 0 {
                return None;
            }
            let mut info = vec![0u64; (size as usize).div_ceil(8)];
            if CryptMsgGetParam(msg, CMSG_SIGNER_CERT_INFO_PARAM, 0, info.as_mut_ptr().cast(), &mut size) == 0 {
                return None;
            }
            let cert = CertGetSubjectCertificateFromStore(store, X509_ASN_ENCODING | PKCS_7_ASN_ENCODING, info.as_ptr().cast());
            if cert.is_null() {
                return None;
            }
            let mut text = [0u16; 256];
            let n = CertGetNameStringW(cert, CERT_NAME_ATTR_TYPE, 0, szOID_ORGANIZATION_NAME.cast(), text.as_mut_ptr(), 256);
            CertFreeCertificateContext(cert);
            // the length counts the NUL
            Some(String::from_utf16_lossy(text.get(..(n as usize).checked_sub(1)?)?))
        }
    })();
    // SAFETY: both came from CryptQueryObject.
    unsafe {
        CryptMsgClose(msg);
        CertCloseStore(store, 0);
    }
    name
}

#[cfg(not(windows))]
fn organization(_: &Path) -> Option<String> {
    None
}

/// Whether the NVIDIA driver's encoder library is there.
#[cfg(windows)]
pub fn nvidia_driver() -> bool {
    system_dir().join("nvEncodeAPI64.dll").is_file()
}

#[cfg(not(windows))]
pub fn nvidia_driver() -> bool {
    // SAFETY: a NUL terminated name; the handle is only closed.
    unsafe {
        let library = libc::dlopen(c"libnvidia-encode.so.1".as_ptr(), libc::RTLD_LAZY);
        !library.is_null() && libc::dlclose(library) == 0
    }
}

/// Whether there is a DirectX 12 card, looked for as filter.py's card() does: false only without a hardware adapter or
/// when Direct3D 12 does not support the one with the most memory. Any other failure counts as a card.
#[cfg(windows)]
fn dx12_card() -> bool {
    use std::ffi::c_void;
    use windows_sys::core::GUID;
    use windows_sys::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryExW, LOAD_LIBRARY_SEARCH_SYSTEM32};

    #[repr(C)]
    struct Desc {
        name: [u16; 128],
        ids: [u32; 4],
        video: usize,
        system: usize,
        shared: usize,
        luid: [u32; 2],
        flags: u32,
    }
    type Factory = unsafe extern "system" fn(*const GUID, *mut *mut c_void) -> i32;
    type Device = unsafe extern "system" fn(*mut c_void, i32, *const GUID, *mut *mut c_void) -> i32;
    type Release = unsafe extern "system" fn(*mut c_void) -> u32;
    type Adapters = unsafe extern "system" fn(*mut c_void, u32, *mut *mut c_void) -> i32;
    type Describe = unsafe extern "system" fn(*mut c_void, *mut Desc) -> i32;
    const NOT_FOUND: i32 = 0x887A_0002_u32 as i32;
    const UNSUPPORTED: i32 = 0x887A_0004_u32 as i32;

    let load = |dll: &str, name: &[u8]| {
        let dll: Vec<u16> = dll.encode_utf16().chain(Some(0)).collect();
        // SAFETY: NUL terminated names; the library stays loaded.
        unsafe {
            let library = LoadLibraryExW(dll.as_ptr(), std::ptr::null_mut(), LOAD_LIBRARY_SEARCH_SYSTEM32);
            if library.is_null() { None } else { GetProcAddress(library, name.as_ptr()) }
        }
    };
    // SAFETY: the method at this place in a COM object's table.
    let method = |this: *mut c_void, index: usize| unsafe { *(*(this as *const *const *const c_void)).add(index) };
    let (Some(factory), Some(device)) = (load("dxgi.dll", b"CreateDXGIFactory1\0"), load("d3d12.dll", b"D3D12CreateDevice\0"))
    else {
        return true;
    };
    // SAFETY: the signatures of the two functions and of IUnknown, IDXGIFactory1 and IDXGIAdapter1; every object
    // got is released once; D3D12CreateDevice with no place for the device only says whether it could make one.
    unsafe {
        let factory: Factory = std::mem::transmute(factory);
        let device: Device = std::mem::transmute(device);
        let release = |this| std::mem::transmute::<*const c_void, Release>(method(this, 2))(this);
        let mut dxgi = std::ptr::null_mut();
        if factory(&GUID::from_u128(0x770aae78_f26f_4dba_a829_253c83d1b387), &mut dxgi) < 0 {
            return true;
        }
        let mut best: Option<(usize, *mut c_void)> = None;
        let mut end = 0;
        for i in 0.. {
            let mut adapter = std::ptr::null_mut();
            end = std::mem::transmute::<*const c_void, Adapters>(method(dxgi, 12))(dxgi, i, &mut adapter);
            if end < 0 {
                break;
            }
            let mut desc: Desc = std::mem::zeroed();
            let described = std::mem::transmute::<*const c_void, Describe>(method(adapter, 10))(adapter, &mut desc);
            // not the software adapter
            if described >= 0 && desc.flags & 2 == 0 && best.is_none_or(|b| desc.video > b.0) {
                if let Some((_, old)) = best.replace((desc.video, adapter)) {
                    release(old);
                }
            } else {
                release(adapter);
            }
        }
        let card = match best {
            Some((_, adapter)) => {
                let made = device(adapter, 0xb000, &GUID::from_u128(0x189819f1_1db6_4b57_be54_1821339b85f7), std::ptr::null_mut());
                release(adapter);
                made != UNSUPPORTED
            }
            None => end != NOT_FOUND,
        };
        release(dxgi);
        card
    }
}

#[cfg(not(windows))]
fn dx12_card() -> bool {
    true
}

#[cfg(windows)]
pub fn system_dir() -> PathBuf {
    use std::os::windows::ffi::OsStringExt;
    let mut buf = [0u16; 260];
    // SAFETY: the buffer and its length.
    let n = unsafe { windows_sys::Win32::System::SystemInformation::GetSystemDirectoryW(buf.as_mut_ptr(), buf.len() as u32) };
    match buf.get(..n as usize) {
        Some(s) if !s.is_empty() => std::ffi::OsString::from_wide(s).into(),
        _ => PathBuf::from(r"C:\Windows\System32"),
    }
}

#[cfg(not(windows))]
pub fn system_dir() -> PathBuf {
    PathBuf::new()
}

#[cfg(windows)]
pub(crate) fn free_space(dir: &Path) -> Option<u64> {
    use std::os::windows::ffi::OsStrExt;
    let wide: Vec<u16> = dir.as_os_str().encode_wide().chain(Some(0)).collect();
    let mut free = 0u64;
    // SAFETY: a NUL terminated path and one out value; the others are optional.
    let ok = unsafe {
        windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW(wide.as_ptr(), &mut free, std::ptr::null_mut(), std::ptr::null_mut())
    };
    (ok != 0).then_some(free)
}

#[cfg(not(windows))]
pub(crate) fn free_space(dir: &Path) -> Option<u64> {
    use std::os::unix::ffi::OsStrExt;
    let path = std::ffi::CString::new(dir.as_os_str().as_bytes()).ok()?;
    // SAFETY: a NUL terminated path and a zeroed struct that the call fills.
    unsafe {
        let mut s: libc::statvfs = std::mem::zeroed();
        // some network file systems tell nothing
        // the block counts are 32 bits on macOS
        (libc::statvfs(path.as_ptr(), &mut s) == 0 && s.f_blocks > 0).then(|| u64::from(s.f_bavail) * u64::from(s.f_frsize))
    }
}

/// Opens a file so that it, and the folders above it, cannot be renamed or removed.
#[cfg(windows)]
pub(crate) fn hold(path: &Path) -> std::io::Result<File> {
    use std::os::windows::fs::OpenOptionsExt;
    OpenOptions::new().read(true).share_mode(1).open(path) // FILE_SHARE_READ only
}

/// Opens a file with a lock that `removable` respects, in any copy of the program; nothing else is kept from it.
#[cfg(not(windows))]
pub(crate) fn hold(path: &Path) -> std::io::Result<File> {
    use std::os::unix::fs::MetadataExt;
    let file = File::open(path)?;
    // a file system without locks holds nothing
    if let Err(std::fs::TryLockError::WouldBlock) = file.try_lock_shared() {
        return Err(std::io::ErrorKind::WouldBlock.into());
    }
    match file.metadata()?.nlink() {
        0 => Err(std::io::ErrorKind::NotFound.into()), // removed in between
        _ => Ok(file),
    }
}

/// Whether nothing holds `path`, or a file directly in it: Windows refuses to remove those by itself. While what this
/// returns lives, nothing can hold them either.
#[cfg(not(windows))]
pub(crate) fn removable(path: &Path) -> Option<Vec<File>> {
    let files: Vec<PathBuf> = match std::fs::read_dir(path) {
        Ok(entries) => entries.flatten().filter(|e| e.file_type().is_ok_and(|t| t.is_file())).map(|e| e.path()).collect(),
        Err(_) => vec![path.to_path_buf()],
    };
    let mut locked = Vec::new();
    // for writing where it can be: NFS asks it of this lock
    let open = |p: &PathBuf| OpenOptions::new().read(true).write(true).open(p).or_else(|_| File::open(p)).ok();
    for file in files.iter().filter_map(open) {
        if let Err(std::fs::TryLockError::WouldBlock) = file.try_lock() {
            return None;
        }
        locked.push(file);
    }
    Some(locked)
}

#[cfg(windows)]
pub(crate) fn removable(_: &Path) -> Option<()> {
    Some(())
}

#[cfg(windows)]
pub(crate) fn reparse(m: &std::fs::Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;
    m.file_attributes() & 0x400 != 0 // FILE_ATTRIBUTE_REPARSE_POINT
}

#[cfg(not(windows))]
pub(crate) fn reparse(_: &std::fs::Metadata) -> bool {
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dir(name: &str) -> PathBuf {
        let d = Path::new(env!("CARGO_MANIFEST_DIR")).ancestors().nth(2).unwrap().join("build").join("test").join(format!("engine-unit-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn folder(root: &Path, id: &str, files: &[&str]) {
        std::fs::create_dir_all(root.join(id)).unwrap();
        for f in files {
            std::fs::write(root.join(id).join(f), "x").unwrap();
        }
    }

    const A: &str = "20260101-000000";
    const B: &str = "20260102-000000";
    const C: &str = "20260103-000000";

    /// A program being started has a copy of every open file until its own code runs.
    #[cfg(not(windows))]
    #[test]
    fn the_lock_ends_while_a_program_is_being_started() {
        use std::os::unix::process::CommandExt;
        let root = dir("lock");
        let held = busy(&root).unwrap().unwrap();
        let (tell, told) = std::sync::mpsc::channel();
        let starting = std::thread::spawn(move || {
            let mut c = Command::new("true");
            // SAFETY: only a sleep, which takes no lock.
            unsafe {
                c.pre_exec(|| {
                    libc::usleep(900_000);
                    Ok(())
                });
            }
            tell.send(()).unwrap();
            c.status().unwrap();
        });
        told.recv().unwrap();
        std::thread::sleep(Duration::from_millis(300));
        drop(held);
        let free = busy(&root).unwrap().is_some();
        starting.join().unwrap();
        assert!(free);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn python_is_the_numerically_highest_with_the_exact_zip() {
        let list = r#"[{"name":"Python 3.14.9","resource_uri":"https://x/release/9/"},{"name":"Python 3.14.10","resource_uri":"https://x/release/10/"},
            {"name":"Python 3.13.12","resource_uri":"https://x/release/1/"},{"name":"Python 3.14.0rc1","resource_uri":"https://x/release/2/"}]"#;
        assert_eq!(python_releases(list).unwrap(), [(10, 10), (9, 9)]);
        let sha = "a".repeat(64);
        let url = "https://www.python.org/ftp/python/3.14.10/python-3.14.10-embed-amd64.zip";
        let file = |url: &str, sha: &str| format!(r#"[{{"url":"{url}","sha256_sum":"{sha}"}}]"#);
        assert_eq!(python_file(&file(url, &sha), 10).unwrap().url(), url);
        assert_eq!(python_file(&file(url, ""), 10), None);
        assert_eq!(python_file(&file(&url.replace("www.python.org", "evil.test"), &sha), 10), None);
        assert_eq!(python_file(&file(&format!("{url}?x"), &sha), 10), None);
    }

    #[test]
    fn the_linux_python_is_the_highest_of_the_newest_build() {
        assert_eq!(newest_build(r#"{"version":1,"tag":"20261215"}"#).as_deref(), Some("20261215"));
        for bad in ["", "{}", r#"{"tag":""}"#, r#"{"tag":"../x"}"#, r#"{"tag":5}"#] {
            assert_eq!(newest_build(bad), None, "{bad}");
        }
        let (a, b) = ("a".repeat(64), "b".repeat(64));
        let system = if cfg!(target_os = "macos") { "aarch64-apple-darwin" } else { "x86_64-unknown-linux-gnu" };
        let line = |sha: &str, v: &str, end: &str| format!("{sha}  cpython-{v}+20261215-{system}-{end}\n");
        let end = "install_only_stripped.tar.gz";
        let sums = [line(&a, "3.14.9", end), line(&b, "3.14.11", end), line(&a, "3.14.12", "install_only.tar.gz"), line("zz", "3.14.13", end), line(&a, "3.15.1", end)].concat();
        let p = python_build(&sums, "20261215").unwrap();
        assert_eq!((p.version.as_str(), &p.sha256), ("3.14.11", &b));
        assert_eq!(p.url(), format!("{BUILDS}/20261215/cpython-3.14.11%2B20261215-{system}-{end}"));
        assert_eq!(python_build(&sums, "20261216"), None);
    }

    #[test]
    fn linux_leaves_out_what_it_cannot_use() {
        assert_eq!(requirements("windows", false, true), REQUIREMENTS);
        let nvidia = requirements("linux", true, true);
        assert!(nvidia.contains(&"dfttest2[cpu,cufft]") && nvidia.contains(&"vapoursynth-mlrt-ort") && nvidia.len() == REQUIREMENTS.len() + 1);
        let other = requirements("linux", false, true);
        assert!(nvidia.contains(&NCNN) && other.contains(&NCNN) && !requirements("windows", true, true).contains(&NCNN));
        assert!(nvidia.contains(&OPENVINO) && other.contains(&OPENVINO) && !requirements("windows", true, true).contains(&OPENVINO));
        // without a DirectX 12 card Windows runs the models on the processor
        let without = requirements("windows", false, false);
        assert!(without.contains(&OPENVINO) && !without.contains(&NCNN) && without.len() == REQUIREMENTS.len() + 1);
        assert!(other.contains(&"dfttest2[cpu]") && !other.contains(&"vapoursynth-vszipcu") && other.len() == REQUIREMENTS.len());
        let mac = requirements("macos", false, true);
        assert_eq!(requirements("macos", true, true), mac);
        let gone = ["vapoursynth-fmtconv", "vapoursynth-vszipcu", "dfttest2[cpu,cufft]"];
        assert!(mac.contains(&"dfttest2[gcc]") && mac.contains(&"vapoursynth-mlrt-ort") && !mac.iter().any(|r| gone.contains(r) || *r == NCNN || *r == OPENVINO) && mac.len() == REQUIREMENTS.len() - 2);
    }

    #[test]
    fn the_mac_dfttest_plugin_gets_the_name_vapoursynth_loads() {
        let dir = std::env::temp_dir().join(format!("synmux-dylib-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        name_dylib(&dir).unwrap();
        std::fs::write(dir.join("libdfttest2_gcc.so"), "x").unwrap();
        name_dylib(&dir).unwrap();
        assert!(dir.join("libdfttest2_gcc.dylib").is_file() && !dir.join("libdfttest2_gcc.so").exists());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    fn report(change: impl Fn(&mut Vec<Value>)) -> Result<String, String> {
        let mut items: Vec<Value> = REQUIREMENTS
            .iter()
            .rev()
            .map(|r| {
                // PyPI's own spelling may differ from ours
                let name = r.split(['[', '>']).next().unwrap().replace('-', "_").to_uppercase();
                serde_json::json!({"download_info": {"url": "https://files.pythonhosted.org/p/a-1-py3-none-any.whl",
                    "archive_info": {"hashes": {"sha256": "b".repeat(64)}}}, "is_direct": false, "metadata": {"name": name, "version": "1.0"}})
            })
            .collect();
        change(&mut items);
        lock_from_report(&serde_json::json!({ "install": items }).to_string(), REQUIREMENTS)
    }

    #[test]
    fn lock_is_made_only_from_a_complete_and_clean_report() {
        let lock = report(|_| {}).unwrap();
        assert_eq!(lock.lines().count(), REQUIREMENTS.len());
        assert!(lock.starts_with(&format!("dfttest2==1.0 --hash=sha256:{}\n", "b".repeat(64))), "{lock}");
        assert!(report(|i| i.clear()).is_err());
        assert!(report(|i| drop(i.pop())).unwrap_err().contains("lacks vapoursynth"));
        let url = |u: &'static str| move |i: &mut Vec<Value>| i[0]["download_info"]["url"] = u.into();
        assert!(report(url("https://files.pythonhosted.org/p/a-1.tar.gz")).is_err());
        assert!(report(url("https://evil.test/a-1-py3-none-any.whl")).is_err());
        assert!(report(url("http://files.pythonhosted.org/p/a-1-py3-none-any.whl")).is_err());
        assert!(report(|i| i[0]["is_direct"] = true.into()).is_err());
        assert!(report(|i| i[0]["download_info"]["archive_info"] = serde_json::json!({})).is_err());
        assert!(report(|i| i[0]["download_info"]["archive_info"]["hashes"]["sha256"] = "abc".into()).is_err());
        assert!(report(|i| i[0]["metadata"]["version"] = "1 --index-url x".into()).is_err());
        for (name, hash) in [("vapoursynth-mlrt-ncnn", NCNN_SHA256), ("vapoursynth-mlrt-ov", OPENVINO_SHA256)] {
            let pinned = |sha: String| {
                report(move |i| {
                    let mut item = i[0].clone();
                    item["metadata"]["name"] = name.into();
                    item["download_info"]["archive_info"]["hashes"]["sha256"] = sha.clone().into();
                    i.push(item);
                })
            };
            assert!(pinned(hash.to_string()).is_ok());
            assert_eq!(pinned("b".repeat(64)).unwrap_err(), format!("{name}: not the expected file"));
        }
    }

    #[test]
    fn digest_depends_on_lock_python_and_revision() {
        assert_eq!(digest("a\n", "3.14.1"), digest("a\n", "3.14.1"));
        assert_ne!(digest("a\n", "3.14.1"), digest("b\n", "3.14.1"));
        assert_ne!(digest("a\n", "3.14.1"), digest("a\n", "3.14.2"));
        let text = format!("a\npython=3.14.1\nselftest={SELFTEST_REV}\nvcrt={VCRT}\n");
        assert_eq!(digest("a\n", "3.14.1"), sha256_hex(text.as_bytes()));
    }

    #[test]
    fn sha256_of_a_known_text() {
        assert_eq!(sha256_hex(b"abc"), "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad");
    }

    #[test]
    fn ids_and_state() {
        assert_eq!(id_of(0), "19700101-000000");
        assert_eq!(id_of(1_790_000_000), "20260921-141320");
        for bad in ["", "..", "20260101-00000", "20260101_000000", "20260101-000000.del", "..\\..\\x-000000"] {
            assert!(!is_id(bad), "{bad}");
        }
        let s = State { current: A.into(), checked: 7, skip: "d".into(), retry_after: 9, skipped: true };
        assert_eq!(State::parse(&s.text()), s);
        // an older state file also names the previous engine
        assert_eq!(State::parse(&format!("previous={B}\n{}", s.text())), s);
        assert_eq!(State::parse("current=../x\nprevious=C:\\y\nchecked=z"), State::default());
        let root = dir("state");
        write_state(&root, &s).unwrap();
        folder(&root, A, &[MARKER, PASSED]);
        assert_eq!(read_state(&root).unwrap(), (s, false));
    }

    #[test]
    fn damaged_state_finds_the_newest_passed_and_unreadable_state_is_an_error() {
        let root = dir("recover");
        folder(&root, A, &[MARKER, PASSED]);
        folder(&root, B, &[MARKER, PASSED]);
        folder(&root, C, &[MARKER]);
        for text in [None, Some("garbage"), Some("current=20990101-000000\n")] {
            if let Some(t) = text {
                std::fs::write(root.join("state.txt"), t).unwrap();
            }
            let (s, recovered) = read_state(&root).unwrap();
            assert!(recovered && s.current == B, "{text:?} {s:?}");
            // only the one that never passed may go
            assert_eq!(leftovers(&root, &s, recovered), [root.join(C)]);
        }
        std::fs::remove_file(root.join("state.txt")).unwrap();
        std::fs::create_dir(root.join("state.txt")).unwrap();
        assert!(read_state(&root).is_err());
    }

    #[test]
    fn a_held_folder_is_not_deleted() {
        let root = dir("held");
        folder(&root, A, &[MARKER]);
        let marker = hold(&root.join(A).join(MARKER)).unwrap();
        assert!(!delete_dir(&root.join(A)) && root.join(A).join(MARKER).is_file());
        // not only dropped: a program that another test is starting may have it open too for a moment
        #[cfg(not(windows))]
        marker.unlock().unwrap();
        drop(marker);
        assert!(delete_dir(&root.join(A)) && !root.join(A).exists());
    }

    #[test]
    fn leftovers_are_old_installs_and_del_folders_only() {
        let root = dir("leftovers");
        folder(&root, A, &[MARKER, PASSED]);
        folder(&root, B, &[MARKER]);
        folder(&root, C, &[MARKER]);
        folder(&root, "20260104-000000", &[PASSED]); // no marker: not ours
        folder(&root, "20260105-000000.del", &[]);
        folder(&root, "mine.del", &[MARKER]);
        folder(&root, "other", &[MARKER]);
        let s = State { current: A.into(), ..State::default() };
        assert_eq!(leftovers(&root, &s, false), [root.join("20260105-000000.del"), root.join(B), root.join(C)]);
    }

    #[test]
    fn result_line_tells_a_report_from_a_crash() {
        assert_eq!(result_line("noise\nSYNMUX-RESULT ok version=82\n"), Some(Ok("version=82".into())));
        assert_eq!(result_line("SYNMUX-RESULT fail plugins: x\r\n"), Some(Err("plugins: x".into())));
        assert_eq!(result_line("Traceback"), None);
    }

    #[test]
    fn engine_processes_do_not_see_the_users_python() {
        let names = ["PYTHONHOME_SYNMUX_T", "PIP_SYNMUX_T", "VAPOURSYNTH_SYNMUX_T", "VIRTUAL_ENV"];
        for n in names {
            std::env::set_var(n, "x");
        }
        let c = engine_command(Path::new("d"), Path::new("d/py/python.exe"));
        for n in names {
            assert!(c.get_envs().any(|(k, v)| k.eq_ignore_ascii_case(n) && v.is_none()), "{n}");
        }
        assert!(c.get_envs().any(|(k, v)| k == "PYTHONNOUSERSITE" && v == Some(OsStr::new("1"))));
        let args: &[&str] = if cfg!(windows) { &["-X", "utf8"] } else { &["-I", "-X", "utf8"] };
        assert_eq!(c.get_args().collect::<Vec<_>>(), args);
        assert_eq!(engine_command(Path::new("d"), Path::new("d/vspipe.exe")).get_args().count(), 0);
    }

    #[cfg(windows)]
    #[test]
    fn children_have_a_deadline_no_stdin_no_error_boxes_and_can_be_cancelled() {
        use windows_sys::Win32::System::Diagnostics::Debug::{GetErrorMode, SEM_FAILCRITICALERRORS, SEM_NOGPFAULTERRORBOX};
        let ping = || {
            let mut c = tools::command(&system_dir().join("ping.exe"));
            c.args(["-n", "30", "127.0.0.1"]);
            c
        };
        let started = Instant::now();
        let e = Real.run(ping(), "ping", Duration::from_millis(300), &Control::new()).unwrap_err();
        assert!(e.to_string().contains("took longer"), "{e}");
        let ctl = Control::new();
        let other = ctl.clone();
        let t = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(300));
            other.cancel();
        });
        assert_eq!(Real.run(ping(), "ping", MIN, &ctl).unwrap_err(), Error::Cancelled);
        t.join().unwrap();
        // would wait for input if stdin were inherited
        let mut find = tools::command(&system_dir().join("findstr.exe"));
        find.arg("x");
        assert_eq!(Real.run(find, "findstr", Duration::from_secs(10), &Control::new()).unwrap().code, Some(1));
        assert!(started.elapsed() < Duration::from_secs(10));
        let want = SEM_FAILCRITICALERRORS | SEM_NOGPFAULTERRORBOX;
        // SAFETY: a plain query.
        assert_eq!(unsafe { GetErrorMode() } & want, want);
    }
}
