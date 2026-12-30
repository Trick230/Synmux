// PyTorch models, an optional tool that opens .pth and .safetensors AI models: PyTorch for the processor, spandrel and
// what they need, for the filter engine's Python, installed in <tools dir>/pytorch like TensorRT. Windows and Linux
// x86_64 only.
use std::fs::File;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::time::Duration;

use crate::convert::run::Control;
use crate::tools::engine::{
    busy, engine_command, hold, new_dir, system_dir, tail, Engine, Error, Outcome, Real, Steps, PASSED,
};
use crate::tools::tensorrt::{clean_root, download, finish, installs, remove_root, said, sweep, write_scripts};
use crate::tools::{self, Tools};

pub const VERSION: &str = "2.16.0";

/// Whether this system has it.
pub const AVAILABLE: bool = cfg!(any(windows, all(target_os = "linux", target_arch = "x86_64")));

/// What the install downloads and takes, for the window.
pub const SIZE: &str = if cfg!(windows) { "170 MB download, about 500 MB on disk" } else { "263 MB download, about 710 MB on disk" };

struct Wheel {
    url: &'static str,
    bytes: u64,
    sha256: &'static str,
}

/// PyTorch, spandrel, onnx and what they need, from PyPI (on Linux torch and torchvision for the processor, from
/// pytorch.org). Raise them together with the app.
#[cfg(windows)]
const WHEELS: [Wheel; 19] = [
    Wheel {
        url: "https://files.pythonhosted.org/packages/83/5d/44a927f48af7e6249d3fa8fa95552a087b20d3a474df69654fc4f08f4095/torch-2.16.0-cp314-cp314-win_amd64.whl",
        bytes: 132_149_366,
        sha256: "d8f398a2d4b724c632ae071c47617b8cffdaa7d5d5fd46a51f311e4cd3f1c8b7",
    },
    Wheel {
        url: "https://files.pythonhosted.org/packages/74/31/411ea965835534c43d4b98d451968354876e0e867ea1fd42669e4cca0732/spandrel-0.4.2-py3-none-any.whl",
        bytes: 320_811,
        sha256: "6c93e3ecbeb0e548fd2df45a605472b34c1614287c56b51bb33cdef7ae5235b5",
    },
    Wheel {
        url: "https://files.pythonhosted.org/packages/42/77/2f0039edf0a058ae0c7fc4fdb6e1702c816e513fdab689750584c66bbedd/onnx-1.24.0-cp312-abi3-win_amd64.whl",
        bytes: 3_145_398,
        sha256: "98c0b35d11f6d458467e133c577e8787333035b21ca43f3d8d39324e57ea4802",
    },
    Wheel {
        url: "https://files.pythonhosted.org/packages/6c/c0/a98505f18594f1bce828bb159cec0fcf9860562f1a2c85913409fc8f3d9e/fsspec-2026.9.0-py3-none-any.whl",
        bytes: 221_738,
        sha256: "8dd6e646e99ea382bd85f97a45e6b526a442d79423a7dc673f1e2756d05fcb5f",
    },
    Wheel {
        url: "https://files.pythonhosted.org/packages/ac/39/9f9ba9765f64465d496370624e3027a6b20bf7cc43989c7007db9c58890b/ml_dtypes-0.7.0-cp314-cp314-win_amd64.whl",
        bytes: 477_502,
        sha256: "306a494aee4ec6e1fc88cd9d5ce8b84973edb0f05b884fcf3883cf3d79700ba5",
    },
    Wheel {
        url: "https://files.pythonhosted.org/packages/7e/cd/fe58041e9011f307c490e3e17dd48cc516448f7c698a3f2d9d9d65d7e6a8/networkx-3.7-py3-none-any.whl",
        bytes: 2_142_205,
        sha256: "e3fd2c13a7814cee3746340d8d7f8598a67f16a58bf47fb7f8793fab6efca1b0",
    },
    Wheel {
        url: "https://files.pythonhosted.org/packages/74/e2/494516771374b43060c1b778b371cba53d576abd3aee1275eecd73896e3b/numpy-2.5.5-cp314-cp314-win_amd64.whl",
        bytes: 12_710_543,
        sha256: "20145b11776d2f7570cd61351b156a51d3a341822282095baa819d87272bc710",
    },
    Wheel {
        url: "https://files.pythonhosted.org/packages/42/58/ad17a11e101083565f338e9d21aa31bff4a10a81cbfec25f3dc6153bee11/protobuf-7.37.1-cp310-abi3-win_amd64.whl",
        bytes: 473_735,
        sha256: "95e9203bdda228df098d4edee78602d00d31939189cddebd488e2c3990834cc8",
    },
    Wheel {
        url: "https://files.pythonhosted.org/packages/a2/09/77d55d46fd61b4a135c444fc97158ef34a095e5681d0a6c10b75bf356191/sympy-1.14.0-py3-none-any.whl",
        bytes: 6_299_353,
        sha256: "e091cc3e99d2141a0ba2847328f5479b05d94a6635cb96148ccb3f34671bd8f5",
    },
    Wheel {
        url: "https://files.pythonhosted.org/packages/43/e3/7d92a15f894aa0c9c4b49b8ee9ac9850d6e63b03c9c32c0367a13ae62209/mpmath-1.3.0-py3-none-any.whl",
        bytes: 536_198,
        sha256: "a0b2b9fe80bbcd81a6647ff13108738cfb482d481d826cc0e02f5b35e5c88d2c",
    },
    Wheel {
        url: "https://files.pythonhosted.org/packages/49/d3/b8441a820a491ddfc024b0b0cf0393375b75ea13866d9c66727e54c2fc80/typing_extensions-4.16.0-py3-none-any.whl",
        bytes: 45_571,
        sha256: "481caa481374e813c1b176ada14e97f1f67a4539ce9cfeb3f350d78d6370c2e8",
    },
    Wheel {
        url: "https://files.pythonhosted.org/packages/2a/09/f8d8f8f31e4483c10a906437b4ce31bdf3d6d417b73fe33f1a8b59e34228/einops-0.8.2-py3-none-any.whl",
        bytes: 65_638,
        sha256: "54058201ac7087911181bfec4af6091bb59380360f069276601256a76af08193",
    },
    Wheel {
        url: "https://files.pythonhosted.org/packages/98/67/9a25620cfe8714d1cbc824dfa137726f51c3f96907d03481d59dc4b9a826/filelock-4.7.0-py3-none-any.whl",
        bytes: 250_968,
        sha256: "4683ff145006a0a568ae9ebcacedab5b7c36974ff1852beb8d24eb543b68769b",
    },
    Wheel {
        url: "https://files.pythonhosted.org/packages/62/a1/3d680cbfd5f4b8f15abc1d571870c5fc3e594bb582bc3b64ea099db13e56/jinja2-3.1.6-py3-none-any.whl",
        bytes: 134_899,
        sha256: "85ece4451f492d0c13c5dd7c13a64681a86afae63a5f347908daf103ce6d2f67",
    },
    Wheel {
        url: "https://files.pythonhosted.org/packages/80/f0/5792ff768a410f93ee3f84fc19345295ffc352d2c936b424cb37e514714c/markupsafe-3.0.4-cp314-cp314-win_amd64.whl",
        bytes: 14_501,
        sha256: "c1bc67752d5f21013cfe430df4062441714eab79f65a6a05e01505957e9c35fe",
    },
    Wheel {
        url: "https://files.pythonhosted.org/packages/ba/7b/5504f91c9c2733f693d7759e50ede5d27119d4da7e5836c46d3b5ff81d56/packaging-26.4-py3-none-any.whl",
        bytes: 140_049,
        sha256: "81383611a09c1bc0b08b76e0fd5829d7c6824c65b27a6aee339da133f4233ea2",
    },
    Wheel {
        url: "https://files.pythonhosted.org/packages/1b/6d/3fba214c1e5e0f69991677ec3bc17023f0421776975e1de0c682dca475e2/safetensors-0.8.0-cp310-abi3-win_amd64.whl",
        bytes: 355_540,
        sha256: "096ec1a98435df7beb08853bb5aa9081a84f23d0adc67ed1a0a10550f608373f",
    },
    Wheel {
        url: "https://files.pythonhosted.org/packages/cf/9a/a728c3af061bff5e0c8a8389b6dfe99646f8290a2f6a5f8fb624a0c15b92/torchvision-0.29.2-py3-none-win_amd64.whl",
        bytes: 1_379_121,
        sha256: "5812c312d4401c3587a045fa4c6228d982ebc4faa9b472275d11afe5852e24f9",
    },
    Wheel {
        url: "https://files.pythonhosted.org/packages/50/e2/7ad17747517e4c813dca78257d6bb593466f8231baf1384bc98d92745edb/pillow-13.0.0-cp314-cp314-win_amd64.whl",
        bytes: 7_281_830,
        sha256: "f7cbb7a64e7ec664775195e4f81923bc8a93d9451b963f844e59118f63147a7a",
    },
];

/// The same for Linux x86_64.
#[cfg(not(windows))]
const WHEELS: [Wheel; 19] = [
    Wheel {
        url: "https://download-r2.pytorch.org/whl/cpu/torch-2.16.0%2Bcpu-cp314-cp314-manylinux_2_28_x86_64.whl",
        bytes: 223_055_348,
        sha256: "829879eec072385f61e5bd371a2e55fd8e6e23068e58eb6562ea5c933a3fd47e",
    },
    Wheel {
        url: "https://files.pythonhosted.org/packages/74/31/411ea965835534c43d4b98d451968354876e0e867ea1fd42669e4cca0732/spandrel-0.4.2-py3-none-any.whl",
        bytes: 320_811,
        sha256: "6c93e3ecbeb0e548fd2df45a605472b34c1614287c56b51bb33cdef7ae5235b5",
    },
    Wheel {
        url: "https://files.pythonhosted.org/packages/17/56/cf9846763395fcc7b0012b422321c94e74f8ee28c7be606bb8c80887004b/onnx-1.24.0-cp312-abi3-manylinux_2_27_x86_64.manylinux_2_28_x86_64.whl",
        bytes: 4_168_355,
        sha256: "da67a0d13099bcaf833890bc173e1a5b69687259188e8f56f7e497e2a2156c78",
    },
    Wheel {
        url: "https://files.pythonhosted.org/packages/6c/c0/a98505f18594f1bce828bb159cec0fcf9860562f1a2c85913409fc8f3d9e/fsspec-2026.9.0-py3-none-any.whl",
        bytes: 221_738,
        sha256: "8dd6e646e99ea382bd85f97a45e6b526a442d79423a7dc673f1e2756d05fcb5f",
    },
    Wheel {
        url: "https://files.pythonhosted.org/packages/25/d0/6e0cd52b806a81933e5628834c105147a59f8836e89fe45a29f34d88dca3/ml_dtypes-0.7.0-cp314-cp314-manylinux_2_27_x86_64.manylinux_2_28_x86_64.whl",
        bytes: 465_164,
        sha256: "d0e87fdd2d380fa32f45e117687070b0e312b9f9a431bb0555edcd3a7821cb1d",
    },
    Wheel {
        url: "https://files.pythonhosted.org/packages/7e/cd/fe58041e9011f307c490e3e17dd48cc516448f7c698a3f2d9d9d65d7e6a8/networkx-3.7-py3-none-any.whl",
        bytes: 2_142_205,
        sha256: "e3fd2c13a7814cee3746340d8d7f8598a67f16a58bf47fb7f8793fab6efca1b0",
    },
    Wheel {
        url: "https://files.pythonhosted.org/packages/a4/1f/fcdce1061fba2bfb2e9bfda01fbd8132d5f7522a4f7c8e2b2f629d54ee38/numpy-2.5.5-cp314-cp314-manylinux_2_27_x86_64.manylinux_2_28_x86_64.whl",
        bytes: 15_718_051,
        sha256: "c48960d420e90cf305cb1fde0d4e6082cc90512cda87a9acf0b6e04e91cf4abe",
    },
    Wheel {
        url: "https://files.pythonhosted.org/packages/75/4d/b7a3fe939b2401acba4492e7b19881c001cc3de7a2e500147cb7832b880c/protobuf-7.37.1-cp310-abi3-manylinux2014_x86_64.whl",
        bytes: 360_691,
        sha256: "bd78ca54d30a0569dafd4230d20891906145c06a98343e83bf71b186fca81417",
    },
    Wheel {
        url: "https://files.pythonhosted.org/packages/a2/09/77d55d46fd61b4a135c444fc97158ef34a095e5681d0a6c10b75bf356191/sympy-1.14.0-py3-none-any.whl",
        bytes: 6_299_353,
        sha256: "e091cc3e99d2141a0ba2847328f5479b05d94a6635cb96148ccb3f34671bd8f5",
    },
    Wheel {
        url: "https://files.pythonhosted.org/packages/43/e3/7d92a15f894aa0c9c4b49b8ee9ac9850d6e63b03c9c32c0367a13ae62209/mpmath-1.3.0-py3-none-any.whl",
        bytes: 536_198,
        sha256: "a0b2b9fe80bbcd81a6647ff13108738cfb482d481d826cc0e02f5b35e5c88d2c",
    },
    Wheel {
        url: "https://files.pythonhosted.org/packages/49/d3/b8441a820a491ddfc024b0b0cf0393375b75ea13866d9c66727e54c2fc80/typing_extensions-4.16.0-py3-none-any.whl",
        bytes: 45_571,
        sha256: "481caa481374e813c1b176ada14e97f1f67a4539ce9cfeb3f350d78d6370c2e8",
    },
    Wheel {
        url: "https://files.pythonhosted.org/packages/2a/09/f8d8f8f31e4483c10a906437b4ce31bdf3d6d417b73fe33f1a8b59e34228/einops-0.8.2-py3-none-any.whl",
        bytes: 65_638,
        sha256: "54058201ac7087911181bfec4af6091bb59380360f069276601256a76af08193",
    },
    Wheel {
        url: "https://files.pythonhosted.org/packages/98/67/9a25620cfe8714d1cbc824dfa137726f51c3f96907d03481d59dc4b9a826/filelock-4.7.0-py3-none-any.whl",
        bytes: 250_968,
        sha256: "4683ff145006a0a568ae9ebcacedab5b7c36974ff1852beb8d24eb543b68769b",
    },
    Wheel {
        url: "https://files.pythonhosted.org/packages/62/a1/3d680cbfd5f4b8f15abc1d571870c5fc3e594bb582bc3b64ea099db13e56/jinja2-3.1.6-py3-none-any.whl",
        bytes: 134_899,
        sha256: "85ece4451f492d0c13c5dd7c13a64681a86afae63a5f347908daf103ce6d2f67",
    },
    Wheel {
        url: "https://files.pythonhosted.org/packages/8f/db/d7282caf7ab03af44d5d6fdbaa019b35c7d7f1c90588b839c07cba640d6a/markupsafe-3.0.4-cp314-cp314-manylinux2014_x86_64.manylinux_2_17_x86_64.manylinux_2_28_x86_64.whl",
        bytes: 23_049,
        sha256: "a8e9f292fcda89b324f2f5c91d13f1424a153e40fc2756f38ee23b15835ff300",
    },
    Wheel {
        url: "https://files.pythonhosted.org/packages/ba/7b/5504f91c9c2733f693d7759e50ede5d27119d4da7e5836c46d3b5ff81d56/packaging-26.4-py3-none-any.whl",
        bytes: 140_049,
        sha256: "81383611a09c1bc0b08b76e0fd5829d7c6824c65b27a6aee339da133f4233ea2",
    },
    Wheel {
        url: "https://files.pythonhosted.org/packages/28/50/f203ff3a3ddfe19308efc83c5a3a29ed02bf786732ec35e68bf9162f3365/safetensors-0.8.0-cp310-abi3-manylinux_2_17_x86_64.manylinux2014_x86_64.whl",
        bytes: 516_040,
        sha256: "fd6f3f93c9a0a7cc2788ee63fb763353d4bd2e89b0751bc78fcf7dda00bea774",
    },
    Wheel {
        url: "https://download-r2.pytorch.org/whl/cpu/torchvision-0.29.2%2Bcpu-py3-none-manylinux_2_28_x86_64.whl",
        bytes: 1_715_515,
        sha256: "87631236a47be98ab21301e8cb4fc1cbb9325fe0aa7a022e18d2f894087b68c3",
    },
    Wheel {
        url: "https://files.pythonhosted.org/packages/1d/f2/1371707ce438ba9a43f9d24089828494ec6f9396e28cd7903aa704dd6306/pillow-13.0.0-cp314-cp314-manylinux_2_27_x86_64.manylinux_2_28_x86_64.whl",
        bytes: 7_142_574,
        sha256: "e91c2b1cbeae768c98752e67e717e283d68dae45717b41f2d91eaee648e37b7d",
    },
];

const PYTHON_DLL: &str = "python314.dll";
const MARKER: &str = "synmux-pytorch.txt";
const NOUN: &str = "PyTorch";
/// The longest path of a file in the wheels, as unpacked.
#[doc(hidden)]
pub const LONGEST: usize = 126;
/// Windows's limit for a path, without the final NUL.
const PATH_MAX: usize = 259;
const FREE_NEEDED: u64 = 3 << 29; // 1.5 GB
const UNPACK_TIME: Duration = Duration::from_secs(10 * 60);
const TEST_TIME: Duration = Duration::from_secs(5 * 60);
/// Not needed to run: headers, libraries to build against, programs and man pages. For tar; pytorch.py has Linux's.
const LEFT_OUT: [&str; 4] = ["torch/include/*", "torch/lib/*.lib", "torch/bin/*", "*.data/*"];
const SCRIPT: &str = include_str!("pytorch.py");

#[doc(hidden)]
pub fn pins() -> Vec<(u64, String)> {
    WHEELS.iter().map(|w| (w.bytes, w.sha256.to_string())).collect()
}

/// An install that can be used. While it (or a clone) lives, its folder cannot be removed.
#[derive(Clone, Debug)]
pub struct PyTorch {
    pub dir: PathBuf,
    _marker: Arc<File>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    Absent,
    /// Installed for another version.
    Outdated,
    /// Installed, but the engine cannot run AI models, or has another Python.
    Unusable,
    Installed,
}

fn root(tools: &Tools) -> PathBuf {
    let d = tools.dir();
    std::path::absolute(&d).unwrap_or(d).join("pytorch")
}

fn right_python(engine: &Engine) -> bool {
    if cfg!(windows) {
        engine.python.with_file_name(PYTHON_DLL).is_file()
    } else {
        engine.dir.join("py/lib/python3.14").is_dir()
    }
}

fn passed() -> String {
    format!("version={VERSION}\npython=cp314\n")
}

/// The newest install, if it is of this version and the engine's Python can run it.
fn open(root: &Path, engine: &Engine) -> Option<PyTorch> {
    let id = installs(root, MARKER).into_iter().next()?;
    if !right_python(engine) {
        return None;
    }
    let dir = root.join(id);
    let marker = hold(&dir.join(MARKER)).ok()?;
    let text = std::fs::read_to_string(dir.join(PASSED)).ok()?;
    (text == passed()).then(|| PyTorch { dir, _marker: Arc::new(marker) })
}

/// None: there is no filter engine that runs AI models with this Python, and nothing is installed.
pub fn status(tools: &Tools) -> Option<State> {
    if !AVAILABLE {
        return None;
    }
    let engine = Engine::find(tools)?;
    let root = root(tools);
    let installed = !installs(&root, MARKER).is_empty();
    if !engine.ort || !right_python(&engine) {
        return installed.then_some(State::Unusable);
    }
    Some(match open(&root, &engine) {
        Some(_) => State::Installed,
        None if installed => State::Outdated,
        None => State::Absent,
    })
}

/// The install to use with the engine, if there is one.
pub fn find(tools: &Tools) -> Option<PyTorch> {
    if !AVAILABLE {
        return None;
    }
    open(&root(tools), &Engine::find(tools)?)
}

/// Removes the abandoned folders, unless an operation is running.
pub fn clean(tools: &Tools) {
    clean_root(&root(tools), MARKER);
}

/// Removes every install. One in use stays.
pub fn remove(tools: &Tools) -> Result<Outcome, Error> {
    remove_root(&root(tools), MARKER, NOUN)
}

/// A process of the engine's Python in `dir`, isolated; no TORCH_ or PYTORCH_ variable of the user's reaches it.
fn python(engine: &Engine, dir: &Path) -> Command {
    let mut c = engine_command(dir, &engine.python);
    for (name, _) in std::env::vars_os() {
        let n = name.to_string_lossy().to_ascii_uppercase();
        if n.starts_with("TORCH_") || n.starts_with("PYTORCH_") {
            c.env_remove(&name);
        }
    }
    if cfg!(target_os = "linux") {
        // one thread of OpenBLAS: each takes memory of the conversion's limit
        c.env("OPENBLAS_NUM_THREADS", "1").env_remove("LD_LIBRARY_PATH");
    }
    c.args(["-I", "-B"]);
    c
}

/// pytorch.py's `convert` on the install, without its arguments.
pub(crate) fn converter(engine: &Engine, install: &PyTorch) -> Result<Command, Error> {
    let root = install.dir.parent().unwrap_or(&install.dir);
    let mut c = python(engine, &install.dir);
    c.arg(write_scripts(root, NOUN, &[("pytorch.py", SCRIPT)])?.join("pytorch.py")).arg("convert");
    Ok(c)
}

/// Downloads, unpacks and tests PyTorch. `progress` gets the stage and a fraction 0..1.
pub fn install(tools: &Tools, control: &Control, progress: &mut dyn FnMut(String, f32)) -> Result<Outcome, Error> {
    install_with(&Real, tools, control, progress)
}

#[doc(hidden)]
pub fn install_with(steps: &dyn Steps, tools: &Tools, ctl: &Control, progress: &mut dyn FnMut(String, f32)) -> Result<Outcome, Error> {
    if !AVAILABLE {
        return Err(Error::Failed("PyTorch models are not available on this system".into()));
    }
    let mut stage = |name: &str, fraction: f32| {
        if ctl.cancelled() {
            return Err(Error::Cancelled);
        }
        progress(name.to_string(), fraction);
        Ok(())
    };
    let engine = Engine::find(tools).ok_or_else(|| Error::Failed("The filter engine is not installed".into()))?;
    if !engine.ort {
        return Err(Error::Failed("PyTorch models need a filter engine that runs AI models".into()));
    }
    if !right_python(&engine) {
        return Err(Error::Failed("PyTorch models need a filter engine with Python 3.14".into()));
    }
    let root = root(tools);
    // the root, an id and the longest file, with their two separators
    if cfg!(windows) && root.to_string_lossy().encode_utf16().count() + 1 + 15 + 1 + LONGEST > PATH_MAX {
        return Err(Error::Failed("PyTorch models cannot be installed here: the folder's path is too long".into()));
    }
    let Some(_lock) = busy(&root)? else { return Ok(Outcome::Busy) };
    sweep(&root, MARKER);
    if steps.free_space(&root).is_some_and(|n| n < FREE_NEEDED) {
        return Err(Error::Failed("PyTorch models need 1.5 GB of free disk space".into()));
    }

    let mut new = new_dir(&root, MARKER, NOUN)?;
    let dir = new.0.clone();
    let tmp = dir.join("tmp");

    let pins = steps.pytorch_pins();
    let files: Vec<_> = WHEELS
        .iter()
        .zip(&pins)
        .map(|(w, (bytes, sha256))| (w.url.rsplit('/').next().unwrap_or_default(), w.url, *bytes, sha256.as_str()))
        .collect();
    download(steps, ctl, &tmp, NOUN, &files, &mut stage)?;

    let script = write_scripts(&root, NOUN, &[("pytorch.py", SCRIPT)])?.join("pytorch.py");
    let temp = |c: &mut Command| {
        c.env("TEMP", &tmp).env("TMP", &tmp);
        if cfg!(target_os = "linux") {
            c.env("TMPDIR", &tmp);
        }
    };
    for (n, &(file, ..)) in files.iter().enumerate() {
        stage("Unpacking PyTorch", 0.85 + 0.07 * n as f32 / files.len() as f32)?;
        if cfg!(windows) {
            let mut c = tools::command(&system_dir().join("tar.exe"));
            c.current_dir(&dir).arg("-xf").arg(format!("tmp\\{file}"));
            for pattern in LEFT_OUT {
                c.args(["--exclude", pattern]);
            }
            temp(&mut c);
            let done = steps.run(c, "Unpacking PyTorch", UNPACK_TIME, ctl)?;
            if done.code != Some(0) {
                return Err(Error::Failed(format!("Unpacking PyTorch failed: {}", tail(&done.stderr))));
            }
        } else {
            let mut c = python(&engine, &dir);
            c.arg(&script).arg("unpack").arg(file);
            temp(&mut c);
            said(steps, c, "Unpacking PyTorch", UNPACK_TIME, ctl)?;
        }
        // held by a scanner: it goes with tmp
        let _ = std::fs::remove_file(tmp.join(file));
    }

    stage("Testing PyTorch", 0.92)?;
    let mut c = python(&engine, &dir);
    c.arg(&script).arg("test");
    temp(&mut c);
    said(steps, c, "The PyTorch self-test", TEST_TIME, ctl)?;

    stage("Finishing", 0.99)?;
    finish(&root, &mut new, MARKER, NOUN, &passed())?;
    progress("Done".to_string(), 1.0);
    Ok(Outcome::Installed { version: VERSION.into() })
}
