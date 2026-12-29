#[cfg(windows)]
use std::ffi::OsStr;
#[cfg(windows)]
use std::path::{Path, PathBuf};
#[cfg(windows)]
use std::process::Command;

use synmux_core::tools::engine::Engine;
#[cfg(windows)]
use synmux_core::media::model::*;
#[cfg(windows)]
use synmux_core::convert::run::{run_job, Control};
#[cfg(windows)]
use synmux_core::tools::Tools;

use crate::support::*;

/// curl's work done from the wheels on this disk; the rest is real.
#[cfg(windows)]
struct FromDisk(PathBuf);

#[cfg(windows)]
impl synmux_core::tools::engine::Steps for FromDisk {
    fn run(&self, cmd: Command, name: &str, timeout: std::time::Duration, ctl: &Control) -> Result<synmux_core::tools::engine::Done, synmux_core::tools::engine::Error> {
        if Path::new(cmd.get_program()).file_stem() != Some(OsStr::new("curl")) {
            return synmux_core::tools::engine::Real.run(cmd, name, timeout, ctl);
        }
        let args: Vec<&OsStr> = cmd.get_args().collect();
        let to = PathBuf::from(args[args.iter().position(|a| *a == "-o").unwrap() + 1]);
        std::fs::hard_link(self.0.join(to.file_name().unwrap()), &to).unwrap();
        Ok(synmux_core::tools::engine::Done { code: Some(0), stdout: String::new(), stderr: String::new() })
    }
}

/// `run`, with the names of the stages.
#[cfg(windows)]
fn staged(c: &Ctx, src: &Path, o: &Options) -> (PathBuf, String, Vec<String>) {
    let mut stages: Vec<String> = Vec::new();
    let st = run_job(&c.t, &job(c, src), o, &[], &Control::new(), &mut |s, _, _| {
        if stages.last() != Some(&s) {
            stages.push(s);
        }
    });
    let (out, note) = done(st);
    eprintln!("note: {note}\nstages: {stages:?}");
    (out, note, stages)
}

#[cfg(windows)]
const PREPARING: &str = "Preparing the model for this card";

/// Work for the card: a chain of convolutions whose small result is added to the picture, which is then doubled.
#[cfg(windows)]
fn working_model(name: &str) -> Vec<u8> {
    const WIDE: usize = 64;
    let mut seed = 1u32;
    let mut weight = |name: &str, out: usize, from: usize, size: f32| {
        let raw: Vec<u8> = (0..out * from * 9)
            .flat_map(|_| {
                seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
                (((seed >> 8) as f32 / (1 << 24) as f32 * 2.0 - 1.0) * size).to_le_bytes()
            })
            .collect();
        [pb_int(1, out as u64), pb_int(1, from as u64), pb_int(1, 3), pb_int(1, 3), pb_int(2, 1), pb(8, name), pb(9, raw)].concat()
    };
    let ints = |name: &str, v: &[u64]| pb(5, [pb(1, name), v.iter().flat_map(|n| pb_int(8, *n)).collect(), pb_int(20, 7)].concat());
    let conv = |from: &str, w: &str, to: &str| pb_node("Conv", &[from, w], to, &[ints("kernel_shape", &[3, 3]), ints("pads", &[1; 4])].concat());
    let mut weights = vec![pb_floats("s", &[1.0, 1.0, 2.0, 2.0]), weight("w0", WIDE, 3, 0.2)];
    let slopes: Vec<u8> = (0..WIDE).flat_map(|i| (i as f32 / 100.0).to_le_bytes()).collect();
    weights.push([pb_int(1, WIDE as u64), pb_int(1, 1), pb_int(1, 1), pb_int(2, 1), pb(8, "p"), pb(9, slopes)].concat());
    let mut nodes = vec![conv("x", "w0", "a0")];
    for i in 1..=16 {
        weights.push(weight(&format!("w{i}"), WIDE, WIDE, 0.1));
        nodes.push(pb_node("PRelu", &[&format!("a{}", i - 1), "p"], &format!("r{i}"), &[]));
        nodes.push(conv(&format!("r{i}"), &format!("w{i}"), &format!("a{i}")));
    }
    weights.push(weight("last", 3, WIDE, 0.0001));
    nodes.extend([conv("a16", "last", "b"), pb_node("Add", &["x", "b"], "z", &[]), resize_node("z")]);
    [onnx(&nodes, &weights, (3, [0, 0]), (3, [0, 0])), pb(6, name)].concat()
}

/// half.py's conversion of `model` by the engine's Python: its bytes, or what it says instead.
fn halved(c: &Ctx, model: &[u8]) -> Result<Vec<u8>, String> {
    let e = Engine::find(&c.t).unwrap();
    let code = "import sys\nsys.path.insert(0, sys.argv[1])\nfrom half import convert\nwith open(sys.argv[2], 'rb') as f:\n    sys.stdout.buffer.write(convert(f.read()))";
    let o = synmux_core::tools::engine::engine_command(&e.dir, &e.python)
        .envs(NO_CARD.iter().copied())
        .args(["-B", "-c", code])
        .arg(root().join("crates").join("synmux-core").join("src").join("filters"))
        .arg(model_file(c, "half.onnx", model))
        .output()
        .unwrap();
    if o.status.success() {
        Ok(o.stdout)
    } else {
        Err(String::from_utf8_lossy(&o.stderr).into_owned())
    }
}

#[test]
fn ai_tensorrt_half_precision_keeps_what_matters() {
    let Some(c) = ai_ctx("ai_trt_half") else { return };
    let times = |w: &[f32]| onnx(&[pb_node("Mul", &["x", "c"], "y", &[])], &[pb_floats("c", w)], (3, [0, 0]), (3, [0, 0]));
    for w in [&[1e5][..], &[f32::INFINITY, -1e5]] {
        let said = halved(&c, &times(w)).unwrap_err();
        assert!(said.contains("does not fit in half precision"), "{said}");
    }
    // 1e-7 is 0x0002 in half precision
    let out = halved(&c, &times(&[1e-12, -1e-12, 0.0, 1.0])).unwrap();
    assert!(out.windows(8).any(|w| w == [2, 0, 2, 0x80, 0, 0, 0, 0x3c]), "{out:?}");
    // of whole numbers, which are not converted
    let entry = pb(13, [pb(1, "location"), pb(2, "w.bin")].concat());
    let whole = [pb_int(1, 1), pb_int(2, 7), pb(8, "w"), entry, pb_int(14, 1)].concat();
    let whole = onnx(&[pb_node("Mul", &["x", "w"], "y", &[])], &[whole], (3, [0, 0]), (3, [0, 0]));
    for model in [outside_model("w.bin"), whole] {
        let said = halved(&c, &model).unwrap_err();
        assert!(said.contains("keeps data in other files"), "{said}");
    }
    let model = times(&[1.0]);
    let said = halved(&c, &model[..model.len() - 1]).unwrap_err();
    assert!(said.contains("The model file cannot be read"), "{said}");
}

/// What a prepared model is known by.
#[cfg(windows)]
#[test]
fn ai_tensorrt_key_follows_the_model_the_pieces_and_the_precision() {
    let Some(c) = ai_ctx("ai_trt_key") else { return };
    let src = y4m_clip(&c);
    let model = model_file(&c, "model ã.onnx", &enlarging(2, 2, 3));
    let key = |size: &str, run: &str| {
        let (code, out, err) = filter_py(&c, &src, &["tensorrt=key".into(), format!("model={}", model.display()), format!("fit={size}"), format!("model_run={run}")]);
        assert_eq!(code, 0, "{err}");
        String::from_utf8(out).unwrap()
    };
    let first = key("1920x1080", "2:1:0");
    eprintln!("{first}");
    assert!(first.contains(" 1920x1088 half=1 driver=") && first.contains(" card="), "{first}");
    assert_eq!(first, key("1920x1080", "2:1:0"));
    assert_eq!(first, key("1910x1040", "2:1:0"), "padded to the same size");
    let others = [key("1280x720", "2:1:0"), key("1920x1080", "2:0:0"), key("1920x1080", "2:1:512")];
    assert!(!others.contains(&first) && others[2].contains(" 448x448 "), "{others:?}");
    std::fs::write(&model, [enlarging(2, 2, 3), pb(6, "other")].concat()).unwrap();
    assert_ne!(first, key("1920x1080", "2:1:0"));
}

#[cfg(windows)]
#[test]
fn ai_conversion_without_tensorrt_asks_for_nothing_more() {
    let Some(mut c) = ai_ctx("ai_trt_none") else { return };
    let _link = own_tools(&mut c);
    let src = filter_clip(&c, "testsrc2=size=320x240:rate=24:duration=1", &[]);
    let f = Filters { model: Some(model_file(&c, "model.onnx", &enlarging(2, 2, 3))), ..Default::default() };
    let (_, note, stages) = staged(&c, &src, &filter_opts(&c.dir.join("out"), f));
    assert!(!note.contains("TensorRT") && !stages.iter().any(|s| s.starts_with(PREPARING)), "{note} {stages:?}");
    // the question about the card would have left its script there
    assert!(!c.t.dir().join("tensorrt").exists());
}

#[cfg(windows)]
#[test]
fn ai_tensorrt_is_prepared_once_and_gives_way_to_directml() {
    use synmux_core::convert::run::forget_refused;
    use synmux_core::tools::tensorrt;
    let Some(mut c) = ai_ctx("ai_trt") else { return };
    let wheels = root().join("build/test/exp/trt/dl");
    if !wheels.is_dir() || !gpu(&c.t) {
        eprintln!("SKIP ai_trt: no TensorRT files in {} or no NVIDIA card", wheels.display());
        return;
    }
    let _link = own_tools(&mut c);
    let steps = FromDisk(wheels);
    let r = tensorrt::install_with(&steps, &c.t, &Control::new(), &mut |_, _| {});
    assert!(matches!(r, Ok(synmux_core::tools::engine::Outcome::Installed { .. })), "{r:?}");
    let models = tensorrt::find(&c.t, &Control::new()).unwrap().dir.join("models");
    // the prepared models' files with this ending
    let files = |end: &str| -> Vec<PathBuf> {
        let mut all: Vec<_> = std::fs::read_dir(&models).into_iter().flatten().flatten().map(|e| e.path()).filter(|p| p.extension().is_some_and(|x| x == end)).collect();
        all.sort();
        all
    };
    let prepares = |stages: &[String]| stages.iter().any(|s| s.starts_with(PREPARING));
    let time = |p: &Path| std::fs::metadata(p).unwrap().modified().unwrap();
    let d = c.dir.join("out");
    let src = filter_clip(&c, "testsrc2=size=320x240:rate=24:duration=15", &[]);
    let of = |name: &str| filter_opts(&d, Filters { model: Some(c.dir.join(name)), ..Default::default() });

    // once
    model_file(&c, "good.onnx", &working_model("good"));
    let (out, note, stages) = staged(&c, &src, &of("good.onnx"));
    assert!(!note.contains("TensorRT") && prepares(&stages), "{note} {stages:?}");
    assert_eq!((video_of(&c, &out).width, frames_of(&c, &out)), (640, 360));
    let (engines, verdicts) = (files("engine"), files("ok"));
    assert_eq!((engines.len(), verdicts.len(), files("tmp").len(), files("bad").len()), (1, 1, 0, 0));

    // the same again, only used
    let (compiled, used) = (time(&engines[0]), time(&verdicts[0]));
    let (_, note, stages) = staged(&c, &src, &of("good.onnx"));
    assert!(!note.contains("TensorRT") && !prepares(&stages), "{note} {stages:?}");
    assert!(time(&engines[0]) == compiled && time(&verdicts[0]) > used);

    // the preview does without
    let used = time(&verdicts[0]);
    shown(&c, &request(&c, &src, of("good.onnx").filters, 5));
    assert!(time(&verdicts[0]) == used);

    // the process dies in the quality samples: one more run, and a note
    std::fs::write(&engines[0], "not an engine").unwrap();
    let mut o = of("good.onnx");
    o.auto_quality = true;
    let (out, note, _) = staged(&c, &src, &o);
    assert!(note.contains("Auto quality: CRF ") && note.matches("TensorRT could not be used with this model: ").count() == 1, "{note}");
    assert!(note.contains(". DirectML was used."), "{note}");
    assert_eq!(frames_of(&c, &out), 360);
    assert!(files("ok").is_empty(), "tried again before the next use");
    // and not again while the app runs
    let (_, note, stages) = staged(&c, &src, &of("good.onnx"));
    assert!(note.contains("TensorRT could not be used") && !prepares(&stages), "{note} {stages:?}");

    // another content is another model; it dies in the encode
    model_file(&c, "other.onnx", &working_model("other"));
    let (_, note, stages) = staged(&c, &src, &of("other.onnx"));
    assert!(!note.contains("TensorRT") && prepares(&stages), "{note} {stages:?}");
    assert_eq!(files("engine").len(), 2);
    std::fs::write(files("ok")[0].with_extension("engine"), "not an engine").unwrap();
    let (out, note, _) = staged(&c, &src, &of("other.onnx"));
    assert!(note.contains("TensorRT could not be used"), "{note}");
    assert_eq!(frames_of(&c, &out), 360);

    // in a new session the damaged engine fails its trial and is removed, and the one after compiles it again
    forget_refused();
    let (_, note, _) = staged(&c, &src, &of("good.onnx"));
    assert!(note.contains("TensorRT could not be used"), "{note}");
    assert_eq!(files("engine").len(), 1);
    forget_refused();
    let (_, note, stages) = staged(&c, &src, &of("good.onnx"));
    assert!(!note.contains("TensorRT") && prepares(&stages), "{note} {stages:?}");
    assert_eq!((files("engine").len(), files("ok").len()), (2, 1));

    // an operation that only ONNX Runtime has
    let node = pb_node("QuickGelu", &["x"], "y", &pb(7, "com.microsoft"));
    let own = [onnx(&[node], &[], (3, [0, 0]), (3, [0, 0])), pb(8, [pb(1, "com.microsoft"), pb_int(2, 1)].concat())].concat();
    model_file(&c, "own.onnx", &own);
    for first in [true, false] {
        let (_, note, stages) = staged(&c, &src, &of("own.onnx"));
        assert!(note.contains("TensorRT could not be used with this model: TensorRT cannot read it"), "{note}");
        assert_eq!(prepares(&stages), first, "{stages:?}");
        assert_eq!((files("bad").len(), files("engine").len()), (1, 2));
    }

    // cancelled while it is prepared
    model_file(&c, "third.onnx", &working_model("third"));
    let ctl = Control::new();
    let st = run_job(&c.t, &job(&c, &src), &of("third.onnx"), &[], &ctl, &mut |s, _, _| {
        if s.starts_with(PREPARING) && s.ends_with("(0:04)") {
            ctl.cancel();
        }
    });
    assert!(matches!(st, State::Cancelled), "{st:?}");
    assert_eq!((files("tmp").len(), files("bad").len(), files("engine").len()), (0, 1, 2));
    assert_eq!(processes_naming(&c.dir.file_name().unwrap().to_string_lossy()), "");

    // two models, both prepared
    model_file(&c, "fourth.onnx", &working_model("fourth"));
    model_file(&c, "fifth.onnx", &working_model("fifth"));
    let mut two = of("fourth.onnx");
    two.filters.model2 = Some(c.dir.join("fifth.onnx"));
    let (out, note, stages) = staged(&c, &src, &two);
    assert!(!note.contains("TensorRT") && prepares(&stages), "{note} {stages:?}");
    assert_eq!((video_of(&c, &out).width, frames_of(&c, &out)), (1280, 360));
    assert_eq!((files("engine").len(), files("ok").len()), (4, 3));
    no_temp(&d);
    assert_eq!(tensorrt::remove(&c.t), Ok(synmux_core::tools::engine::Outcome::UpToDate));
}

#[cfg(windows)]
#[test]
#[ignore = "half an hour of the graphics card"]
fn ai_tensorrt_whole_conversions() {
    use synmux_core::tools::tensorrt;
    let Some(mut c) = ai_ctx("trt_whole") else { return };
    let wheels = root().join("build/test/exp/trt/dl");
    assert!(wheels.is_dir() && gpu(&c.t) && c.t.x265.is_file(), "needs the TensorRT files, an NVIDIA card and x265");
    let (orig, base) = (c.t.clone(), c.dir.clone());
    let mut own = |name: &str| {
        c.t = orig.clone();
        c.dir = base.join(name);
        let link = own_tools(&mut c);
        c.t.x265 = orig.x265.clone();
        c.t.nvencc = orig.nvencc.clone();
        (c.t.clone(), link)
    };
    let ((dml, _a), (trt, _b)) = (own("dml"), own("trt"));
    c.dir = base;
    let r = tensorrt::install_with(&FromDisk(wheels), &trt, &Control::new(), &mut |_, _| {});
    assert!(matches!(r, Ok(synmux_core::tools::engine::Outcome::Installed { .. })), "{r:?}");

    let source = |name: &str, size: &str, n: u64| {
        let out = c.dir.join(name);
        let graph = format!("testsrc2=size={size}:rate=24,noise=alls=12:allf=t+u");
        ff(&c.t, &[&"-f", &"lavfi", &"-i", &graph, &"-c:v", &"libx264", &"-preset", &"ultrafast", &"-crf", &"12", &"-pix_fmt", &"yuv420p", &"-frames:v", &n.to_string(), &out]);
        out
    };
    // the app's own presets
    let options = |v: VideoCodec, model: &Path, out: &str| {
        let mut o = Options { video: v, out_dir: c.dir.join(out).to_string_lossy().into_owned(), filters: Filters { model: Some(model.to_path_buf()), ..Default::default() }, ..Default::default() };
        o.vo_mut().ten_bit = true;
        o
    };
    // seconds, output, note, stages, seconds preparing
    let run = |t: &Tools, src: &Path, o: &Options| {
        let j = job(&c, src);
        let mut stages: Vec<String> = Vec::new();
        let (mut since, mut preparing) = (None::<std::time::Instant>, 0.0);
        let t0 = std::time::Instant::now();
        let st = run_job(t, &j, o, &[], &Control::new(), &mut |s, _, _| {
            if s.starts_with(PREPARING) {
                since.get_or_insert_with(std::time::Instant::now);
            } else if let Some(at) = since.take() {
                preparing = at.elapsed().as_secs_f64();
            }
            if stages.last() != Some(&s) {
                stages.push(s);
            }
        });
        let secs = t0.elapsed().as_secs_f64();
        let (out, note) = done(st);
        (secs, out, note, stages, preparing)
    };

    let exp = root().join("build/test/exp/ai/dl");
    // pictures for x265 and for NVENC: x265 on a 3840x2160 result is far slower than the light model
    for (case, model, size, counts) in [
        ("light-1080p", "openproteus/2x_OpenProteus_Compact_i2_70K_fp32.onnx", "1920x1080", [80, 500]),
        ("heavy-576p", "realplksr/2xPublic_realplksr_dysample_layernorm_real_nn_fp32_op17.onnx", "1024x576", [30, 30]),
    ] {
        if std::env::var("SYNMUX_CASE").is_ok_and(|only| only != case) {
            continue;
        }
        let model = exp.join(model);
        let short = source(&format!("{case}-short.mkv"), size, 24);
        let (secs, _, note, stages, preparing) = run(&trt, &short, &options(VideoCodec::NvencHevc, &model, "prep"));
        eprintln!("PREPARE {case}: conversion of 24 pictures {secs:.1} s, of which preparing {preparing:.1} s; note: {note}; stages: {stages:?}");
        assert!(!note.contains("TensorRT") && stages.iter().any(|s| s.starts_with(PREPARING)), "{note} {stages:?}");

        for ((enc, v), n) in [("x265", VideoCodec::X265), ("nvenc-hevc", VideoCodec::NvencHevc)].into_iter().zip(counts) {
            let src = source(&format!("{case}-{n}.mkv"), size, n);
            let mut pair = Vec::new();
            for round in 1..=2 {
                for (backend, t) in [("DirectML", &dml), ("TensorRT", &trt)] {
                    let (secs, out, note, stages, _) = run(t, &src, &options(v, &model, &format!("{case}-{enc}-{backend}-{round}")));
                    let frames = frames_of(&c, &out);
                    let bytes = std::fs::metadata(&out).unwrap().len();
                    eprintln!("RUN {case} {enc} {backend} round {round}: {secs:.1} s, {:.3} fps, {bytes} bytes, {frames} frames; note: {note}; stages: {stages:?}", n as f64 / secs);
                    assert!(!note.contains("TensorRT") && !stages.iter().any(|s| s.starts_with(PREPARING)), "{note} {stages:?}");
                    assert_eq!(frames, n);
                    if round == 1 {
                        pair.push(out);
                    }
                }
            }
            let o = Command::new(&c.t.ffmpeg).args(["-hide_banner", "-nostdin", "-i"]).arg(&pair[0]).arg("-i").arg(&pair[1]).args(["-lavfi", "[0:v][1:v]psnr", "-f", "null", "-"]).output().unwrap();
            let text = String::from_utf8_lossy(&o.stderr).into_owned();
            eprintln!("PSNR {case} {enc}: {}", text.lines().find(|l| l.contains("PSNR")).unwrap_or(&text));
        }
    }
    assert!(!dml.dir().join("tensorrt").exists());
    assert_eq!(tensorrt::remove(&trt), Ok(synmux_core::tools::engine::Outcome::UpToDate));
}
