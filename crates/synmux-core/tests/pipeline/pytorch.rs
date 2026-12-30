use std::path::{Path, PathBuf};
#[cfg(windows)]
use std::process::Command;
use std::sync::atomic::Ordering;

use synmux_core::tools::engine::Engine;
use synmux_core::media::model::*;
use synmux_core::convert::run::{run_job, write_script, Control};
use synmux_core::tools::Tools;

use crate::support::*;

/// A tools folder of this test's own, with the installed filter engine and PyTorch models as junctions, so what it
/// converts goes beside it. PyTorch is looked for in $SYNMUX_PTH_TOOLS, else in the tools folder.
struct Pth {
    c: Ctx,
    tools: Tools,
    torch: PathBuf,
}

impl Drop for Pth {
    fn drop(&mut self) {
        // the junctions alone, not what they point at
        for l in ["filters", "pytorch"] {
            unlink(&self.tools.dir().join(l));
        }
    }
}

/// A junction; off Windows, a symbolic link.
#[cfg(not(windows))]
fn junction(link: &Path, to: &Path) {
    std::os::unix::fs::symlink(to, link).unwrap();
}

fn unlink(link: &Path) {
    let _ = if cfg!(windows) { std::fs::remove_dir(link) } else { std::fs::remove_file(link) };
}

#[cfg(windows)]
fn junction(link: &Path, to: &Path) {
    let o = Command::new("cmd").args(["/c", "mklink", "/J"]).arg(link).arg(to).output().unwrap();
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
}

fn pth_ctx(name: &str) -> Option<Pth> {
    let c = ai_ctx(name)?;
    let source = std::env::var_os("SYNMUX_PTH_TOOLS").map(PathBuf::from).unwrap_or_else(|| c.t.dir());
    let Some(found) = synmux_core::tools::pytorch::find(&Tools::at(&source)) else {
        eprintln!("SKIP {name}: PyTorch models is not installed (SYNMUX_PTH_TOOLS)");
        return None;
    };
    let dir = c.dir.join("rt").join("tools");
    std::fs::create_dir_all(&dir).unwrap();
    junction(&dir.join("filters"), &std::path::absolute(c.t.dir()).unwrap().join("filters"));
    junction(&dir.join("pytorch"), found.dir.parent().unwrap());
    let mut tools = Tools::at(&dir);
    tools.ffmpeg = c.t.ffmpeg.clone();
    tools.mkvmerge = c.t.mkvmerge.clone();
    tools.mkvextract = c.t.mkvextract.clone();
    tools.x264 = c.t.x264.clone();
    Some(Pth { torch: found.dir.clone(), tools, c })
}

/// Test model files, made with the installed PyTorch.
const PTH_MODELS: &str = r#"
import os, pickle, struct, sys, warnings, zipfile
sys.path.insert(0, os.getcwd())
for n in ("onnxscript", "onnx_ir", "setuptools"):
    sys.modules[n] = None
warnings.filterwarnings("ignore")
import torch
import torch.serialization as S

out = sys.argv[1]
J = lambda n: os.path.join(out, n)


def write(name, data):
    with open(J(name), "wb") as f:
        f.write(data)


if sys.argv[2].endswith("pytorch.py"):
    # what `convert` keeps as the answer is what spandrel's own call gives
    import importlib.util
    import numpy
    from spandrel import ModelLoader
    from spandrel.architectures.DRUNet import DRUNet
    from spandrel.architectures.MixDehazeNet import MixDehazeNet
    spec = importlib.util.spec_from_file_location("reader", sys.argv[2])
    reader = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(reader)
    torch.manual_seed(1)
    models = {"mixdehaze": MixDehazeNet(in_chans=3, out_chans=4, embed_dims=[24, 48, 96, 48, 24], depths=[1, 1, 2, 1, 1]),
              "drunet": DRUNet(in_nc=4, out_nc=3, nc=[16, 32, 64, 128], nb=2)}
    for name, model in models.items():
        torch.save(model.state_dict(), J(name + ".pth"))
        reader.make(J(name + ".pth"), J(name + ".onnx"), J(name + ".check"))
        kept = torch.from_numpy(numpy.fromfile(J(name + ".check"), "<f4").copy())
        n = 3 * 128 * 192
        own = ModelLoader(device="cpu").load_from_state_dict(reader.read(J(name + ".pth")))
        want = own(kept[:n].reshape(1, 3, 128, 192).clone())
        off = (kept[n:].reshape(want.shape).clamp(0, 1) - want).abs().max().item()
        assert off < 1e-5, (name, off)
    sys.exit()

if sys.argv[2] == "cugan":
    from spandrel.architectures.RealCUGAN import UpCunet2x
    torch.manual_seed(1)
    torch.save(UpCunet2x().state_dict(), J("cugan.pth"))
    sys.exit()

from spandrel.architectures.Compact.__arch.SRVGG import SRVGGNetCompact
from safetensors.torch import save_file


def weights(seed):
    torch.manual_seed(seed)
    return SRVGGNetCompact(num_feat=8, num_conv=2, upscale=2).state_dict()


torch.save(weights(1), J("zip.pth"))
save_file(weights(2), J("tensors.safetensors"))
torch.save(weights(3), J("old.pt"), _use_new_zipfile_serialization=False)
save_file(weights(4), J("misnamed.pth"))
torch.save(weights(5), J("other.bin"))


class Run:
    def __reduce__(self):
        return os.system, ("echo RAN > " + J("ran.txt"),)


torch.save({"a": Run()}, J("code.pth"))


def u(s):
    b = s.encode()
    return b"X" + struct.pack("<I", len(b)) + b


def p(x):
    return pickle.dumps(x, 2)


head = p(S.MAGIC_NUMBER) + p(S.PROTOCOL_VERSION) + p({})
write("oldcode.pth", head + p({"a": Run()}) + p([]))
# a legacy file whose "source patch" would be written beside a path of its choosing
attrs = b"}(" + u("dump_patches") + b"\x88" + u("__name__") + u(J("written")) + b"u"
main = b"\x80\x02(" + u("module") + b"ctorch._utils\n_rebuild_tensor_v2\nN" + attrs + b"\x86b" + u("x.py") + u("text") + b"tQ0}."
write("patch.pth", head + main + p([]))
with zipfile.ZipFile(J("script.pt"), "w") as z:
    for n, b in (("m/data.pkl", p({})), ("m/constants.pkl", p(())), ("m/version", b"3\n")):
        z.writestr(n, b)
torch.save({"a": torch.rand(3)}, J("unknown.pth"))
whole = open(J("zip.pth"), "rb").read()
write("cut.pth", whole[:len(whole) // 2])
write("text.pth", b"version https://git-lfs.github.com/spec/v1\n")
"#;

impl Pth {
    fn make(&self, more: &str) {
        let script = self.c.dir.join("make.py");
        std::fs::write(&script, PTH_MODELS).unwrap();
        let e = Engine::find(&self.c.t).unwrap();
        let o = synmux_core::tools::engine::engine_command(&e.dir, &e.python)
            .envs(NO_CARD.iter().copied())
            .current_dir(&self.torch)
            .args(["-I", "-B"])
            .arg(&script)
            .arg(&self.c.dir)
            .arg(more)
            .output()
            .unwrap();
        assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    }

    fn models(&self) -> PathBuf {
        self.c.dir.join("rt").join("models")
    }

    /// The names in the models folder ending in `end`.
    fn kept(&self, end: &str) -> Vec<PathBuf> {
        let mut v: Vec<PathBuf> = std::fs::read_dir(self.models()).into_iter().flatten().flatten().map(|f| f.path()).filter(|p| p.to_string_lossy().ends_with(end)).collect();
        v.sort();
        v
    }

    /// Saves the script of a job with this model: it is converted and tried on the card.
    fn save(&self, model: &str, script: &str) -> Result<(), String> {
        let f = Filters { model: Some(self.c.dir.join(model)), ..Default::default() };
        write_script(&self.tools, &f, &self.c.dir.join(script))
    }
}

#[test]
fn pytorch_models_are_converted_once() {
    let Some(p) = pth_ctx("pth_once") else { return };
    p.make("");
    for (n, name) in ["zip.pth", "tensors.safetensors", "old.pt", "misnamed.pth"].iter().enumerate() {
        p.save(name, "a.vpy").unwrap_or_else(|e| panic!("{name}: {e}"));
        assert_eq!((p.kept(".onnx").len(), p.kept(".check").len()), (n + 1, n + 1), "{name}");
    }
    // torch ties the equal weights of these models with nodes the card's library refuses
    if cfg!(target_os = "linux") {
        for made in p.kept(".onnx") {
            assert!(!std::fs::read(&made).unwrap().windows(8).any(|w| w == b"Identity"), "{}", made.display());
        }
    }
    let script = std::fs::read_to_string(p.c.dir.join("a.vpy")).unwrap();
    assert!(script.contains(".onnx") && script.contains("models"), "{script}");
    // whether a job with this model converted it
    let clip = filter_clip(&p.c, "testsrc2=size=64x48:rate=24:duration=0.25", &[]);
    let converts = |name: &str| {
        let f = Filters { model: Some(p.c.dir.join(name)), ..Default::default() };
        let mut converted = false;
        let out = p.c.dir.join("out");
        done(run_job(&p.tools, &job(&p.c, &clip), &filter_opts(&out, f), &[], &Control::new(), &mut |s, _, _| converted |= s == "Converting the model"));
        converted
    };
    // used before: by its path, and under another name by its sha256
    std::fs::copy(p.c.dir.join("zip.pth"), p.c.dir.join("copy.pth")).unwrap();
    assert!(!converts("zip.pth") && !converts("copy.pth"));
    assert_eq!((p.kept(".onnx").len(), p.kept(".tmp").len()), (4, 0));
    // the file changes: what was converted before is not used
    std::fs::copy(p.c.dir.join("other.bin"), p.c.dir.join("zip.pth")).unwrap();
    assert!(converts("zip.pth"));
    assert_eq!(p.kept(".onnx").len(), 5);

    // an answer that is not the model's is refused
    let src = y4m_clip(&p.c);
    let onnx = p.kept(".onnx").remove(0);
    let want = p.c.dir.join("altered.check");
    let mut data = std::fs::read(onnx.with_extension("check")).unwrap();
    let args = |want: &Path| [format!("check={}", onnx.display()), format!("want={}", want.display())];
    let (code, _, err) = filter_py(&p.c, &src, &args(&onnx.with_extension("check")));
    assert_eq!(code, 0, "{err}");
    for bad in [0.5f32, f32::NAN] {
        let at = data.len() - 4;
        let last = f32::from_le_bytes(data[at..].try_into().unwrap()) + bad;
        data[at..].copy_from_slice(&last.to_le_bytes());
        std::fs::write(&want, &data).unwrap();
        let (code, _, err) = filter_py(&p.c, &src, &args(&want));
        // off Windows this check is the processor's
        let said = if cfg!(windows) { "The graphics card draws this model wrong" } else { "The converted model gives a wrong picture" };
        assert!(code == 2 && err.ends_with(&format!("Filters: AI model: {said}\n")), "{code} {err}");
    }
}

#[test]
fn pytorch_models_are_converted_as_spandrel_calls_them() {
    let Some(p) = pth_ctx("pth_call") else { return };
    p.make(root().join("crates").join("synmux-core").join("src").join("tools").join("pytorch.py").to_str().unwrap());
}

#[test]
fn pytorch_files_that_are_refused_leave_nothing() {
    let Some(p) = pth_ctx("pth_refused") else { return };
    p.make("");
    let damaged = "carries code or is damaged and was not opened";
    for (name, why) in [
        ("code.pth", damaged),
        ("oldcode.pth", damaged),
        ("patch.pth", damaged),
        ("cut.pth", damaged),
        ("text.pth", "is not a model Synmux knows. If its author has an .onnx file of it, choose that one"),
        ("unknown.pth", "is not a model Synmux knows. If its author has an .onnx file of it, choose that one"),
        ("script.pt", "is a TorchScript file, which is not supported"),
    ] {
        assert_eq!(p.save(name, "a.vpy"), Err(format!("{name} {why}")));
    }
    let left: Vec<_> = std::fs::read_dir(p.models()).unwrap().flatten().map(|f| f.file_name()).collect();
    assert_eq!(left, ["busy"]);
    assert!(!p.c.dir.join("ran.txt").exists() && !p.c.dir.join("written.patch").exists());
}

#[test]
fn a_pytorch_conversion_can_be_cancelled_and_shared() {
    let Some(p) = pth_ctx("pth_cancel") else { return };
    p.make("");
    let src = filter_clip(&p.c, "testsrc2=size=64x48:rate=24:duration=0.5", &[]);
    let d = p.c.dir.join("out");
    let f = Filters { model: Some(p.c.dir.join("zip.pth")), ..Default::default() };
    let (ctl, over) = (Control::new(), std::sync::atomic::AtomicBool::new(false));
    let state = std::thread::scope(|s| {
        s.spawn(|| {
            // cancelled once pytorch.py runs
            while p.kept(".out.tmp").is_empty() && !over.load(Ordering::Relaxed) {
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            ctl.cancel();
        });
        let state = run_job(&p.tools, &job(&p.c, &src), &filter_opts(&d, f), &[], &ctl, &mut |_, _, _| {});
        over.store(true, Ordering::Relaxed);
        state
    });
    assert!(matches!(state, State::Cancelled), "{state:?}");
    assert_eq!((p.kept(".onnx").len(), p.kept(".tmp").len()), (0, 0));

    let both = std::thread::scope(|s| {
        let other = s.spawn(|| p.save("zip.pth", "b.vpy"));
        [p.save("zip.pth", "a.vpy"), other.join().unwrap()]
    });
    assert_eq!(both, [Ok(()), Ok(())]);
    assert_eq!((p.kept(".onnx").len(), p.kept(".check").len(), p.kept(".tmp").len()), (1, 1, 0));
}

#[cfg(any(windows, all(target_os = "linux", target_arch = "x86_64")))]
#[test]
fn a_pytorch_model_needs_the_tool() {
    let Some(c) = ai_ctx("pth_missing") else { return };
    let dir = c.dir.join("rt").join("tools");
    std::fs::create_dir_all(&dir).unwrap();
    junction(&dir.join("filters"), &std::path::absolute(c.t.dir()).unwrap().join("filters"));
    let f = Filters { model: Some(c.dir.join("x.pth")), ..Default::default() };
    let said = write_script(&Tools::at(&dir), &f, &c.dir.join("a.vpy"));
    unlink(&dir.join("filters"));
    assert_eq!(said, Err("Install PyTorch models in Settings to use x.pth".into()));
}

/// Linux: pytorch.py holds the conversion to the memory it is given.
/// Only a limit too small to begin with: one reached halfway needs a model of hundreds of MB.
#[cfg(target_os = "linux")]
#[test]
fn a_pytorch_conversion_over_its_memory_limit_says_so() {
    let Some(p) = pth_ctx("pth_memory") else { return };
    p.make("");
    let e = Engine::find(&p.c.t).unwrap();
    let script = root().join("crates").join("synmux-core").join("src").join("tools").join("pytorch.py");
    let out = [p.c.dir.join("out.onnx"), p.c.dir.join("out.check")];
    let o = synmux_core::tools::engine::engine_command(&e.dir, &e.python)
        .envs(NO_CARD.iter().copied())
        .current_dir(&p.torch)
        .args(["-I", "-B"])
        .arg(script)
        .arg("convert")
        .arg(p.c.dir.join("zip.pth"))
        .args(&out)
        .arg((64 << 20).to_string())
        .output()
        .unwrap();
    let said = String::from_utf8_lossy(&o.stdout).into_owned();
    let lines: Vec<&str> = said.lines().filter(|l| l.starts_with("SYNMUX-RESULT ")).collect();
    assert!(o.status.success() && lines.len() == 1 && lines[0].starts_with("SYNMUX-RESULT fail memory "), "{said}");
    assert!(!out[0].exists() && !out[1].exists());
}

/// Off Windows the file is not held against writes.
#[cfg(not(windows))]
#[test]
fn a_pytorch_model_that_changes_while_converted_is_not_kept() {
    let Some(p) = pth_ctx("pth_changed") else { return };
    p.make("");
    let over = std::sync::atomic::AtomicBool::new(false);
    let said = std::thread::scope(|s| {
        s.spawn(|| {
            // changed once pytorch.py runs, before it has read the file
            while p.kept(".out.tmp").is_empty() && !over.load(Ordering::Relaxed) {
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            std::fs::copy(p.c.dir.join("other.bin"), p.c.dir.join("zip.pth")).unwrap();
        });
        let said = p.save("zip.pth", "a.vpy");
        over.store(true, Ordering::Relaxed);
        said
    });
    assert_eq!(said, Err("zip.pth changed during the conversion".into()));
    assert_eq!((p.kept(".onnx").len(), p.kept(".check").len(), p.kept(".tmp").len()), (0, 0, 0));
}

#[test]
fn a_real_pytorch_model_enlarges_and_a_wrongly_drawn_one_is_refused() {
    let Some(p) = pth_ctx("pth_real") else { return };
    p.make("cugan");
    // DirectML draws this architecture wrong on the card it was tried on
    // (some cards and drivers draw it right)
    if let Err(e) = p.save("cugan.pth", "a.vpy") {
        assert_eq!(e, "Filters: AI model: The graphics card draws this model wrong");
    }
    let real = root().join("build").join("test").join("exp").join("ai").join("dl").join("realesr").join("realesr-general-x4v3.pth");
    if !real.is_file() {
        eprintln!("SKIP pth_real: no {}", real.display());
        return;
    }
    let src = filter_clip(&p.c, "testsrc2=size=64x48:rate=24:duration=0.25", &[]);
    let d = p.c.dir.join("out");
    let f = Filters { model: Some(real), ..Default::default() };
    let (out, _) = done(run_job(&p.tools, &job(&p.c, &src), &filter_opts(&d, f), &[], &Control::new(), &mut |_, _, _| {}));
    let v = video_of(&p.c, &out);
    assert_eq!((v.width, v.height), (256, 192));
    assert_eq!(frames_of(&p.c, &out), 6);
    no_temp(&d);
}
