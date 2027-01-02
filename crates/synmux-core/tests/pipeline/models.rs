use std::path::{Path, PathBuf};
use std::sync::Mutex;

use synmux_core::tools::engine::Engine;
use synmux_core::media::model::*;
use synmux_core::convert::run::{run_job, Control, Kept};

use crate::support::*;

/// Only takes pictures of 64x64, which it doubles.
fn fixed_model() -> Vec<u8> {
    let raw: Vec<u8> = [1i64, 3, 64, 64].iter().flat_map(|x| x.to_le_bytes()).collect();
    let shape = [pb_int(1, 4), pb_int(2, 7), pb(8, "r"), pb(9, raw)].concat();
    let nodes = [pb_node("Reshape", &["x", "r"], "z", &[]), resize_node("z")];
    onnx(&nodes, &[pb_floats("s", &[1.0, 1.0, 2.0, 2.0]), shape], (3, [64, 64]), (3, [128, 128]))
}

/// Reads `count` pictures and doubles number `given`; `apart`: they have a dimension of their own.
fn several_model(count: u64, apart: bool, given: i64) -> Vec<u8> {
    let picked = if apart { vec![given] } else { (given * 3..given * 3 + 3).collect() };
    let raw: Vec<u8> = picked.iter().flat_map(|n| n.to_le_bytes()).collect();
    let size = if apart { Vec::new() } else { pb_int(1, 3) }; // a single number takes its dimension away
    let which = [size, pb_int(2, 7), pb(8, "n"), pb(9, raw)].concat();
    let axis = pb(5, [pb(1, "axis"), pb_int(3, 1), pb_int(20, 2)].concat());
    let nodes = [pb_node("Gather", &["x", "n"], "z", &axis), resize_node("z")];
    let weights = [pb_floats("s", &[1.0, 1.0, 2.0, 2.0]), which];
    if !apart {
        return onnx(&nodes, &weights, (count * 3, [0, 0]), (3, [0, 0]));
    }
    let shape: Vec<u8> = [pb_int(1, 1), pb_int(1, count), pb_int(1, 3), pb(2, "h"), pb(2, "w")].iter().flat_map(|d| pb(1, d)).collect();
    let input = [pb(1, "x"), pb(2, pb(1, [pb_int(1, 1), pb(2, shape)].concat()))].concat();
    let mut graph: Vec<u8> = nodes.iter().flat_map(|n| pb(1, n)).collect();
    graph.extend(pb(2, "g"));
    graph.extend(weights.iter().flat_map(|w| pb(5, w)));
    graph.extend(pb(11, input));
    graph.extend(pb(12, pb_picture("y", 3, [0, 0])));
    [pb_int(1, 8), pb(7, graph), pb(8, pb_int(2, 13))].concat()
}

/// The picture as it is in full precision; infinite on the way in half.
fn overflowing_model() -> Vec<u8> {
    let nodes = [("Mul", "x", "a"), ("Mul", "a", "b"), ("Div", "b", "d"), ("Div", "d", "y")].map(|(op, i, o)| pb_node(op, &[i, "c"], o, &[]));
    onnx(&nodes, &[pb_floats("c", &[1e4])], (3, [0, 0]), (3, [0, 0]))
}

/// What the check says of a model: its answer, or the line that says why not.
fn checked_model(c: &Ctx, src: &Path, model: &Path) -> String {
    let (code, out, err) = filter_py(c, src, &[format!("check={}", model.display())]);
    let said = if code == 0 { String::from_utf8_lossy(&out).into_owned() } else { err.lines().last().unwrap_or("").to_string() };
    said.trim().to_string()
}

/// An answer of the check, "factor half tile", as Linux gives it on the processor: no half precision, one picture
/// for each one, `cpu`.
fn on_processor(answer: &str) -> String {
    match answer.split(' ').collect::<Vec<_>>()[..] {
        [factor, _, tile] if cfg!(target_os = "linux") => format!("{factor} 0 {tile} 1 cpu"),
        [factor, _, tile, count] if cfg!(target_os = "linux") => format!("{factor} 0 {tile} {count} cpu"),
        _ => answer.to_string(),
    }
}

#[test]
fn ai_check_says_what_a_model_is() {
    let Some(c) = ai_ctx("ai_check") else { return };
    let src = y4m_clip(&c);
    std::fs::write(c.dir.join("secret.bin"), 0.5f32.to_le_bytes()).unwrap();
    std::fs::create_dir(c.dir.join("in")).unwrap();
    let image = "Filters: AI model: Not an image model (3 colour channels in and out, any picture size)";
    let outside = "Filters: AI model: The model keeps data in other files, which is not allowed";
    let cases: [(&str, Vec<u8>, &str); 11] = [
        ("x1.onnx", onnx(&[pb_node("Identity", &["x"], "y", &[])], &[], (3, [0, 0]), (3, [0, 0])), "1 1 0"),
        ("x2 çã.onnx", enlarging(2, 2, 3), "2 1 0"),
        ("x4.onnx", enlarging(4, 4, 3), "4 1 0"),
        ("fixed.onnx", fixed_model(), "2 1 64"),
        ("nan.onnx", overflowing_model(), "1 0 0"),
        ("grey.onnx", enlarging(2, 2, 1), image),
        ("wide.onnx", enlarging(1, 2, 3), image),
        ("in/up.onnx", outside_model(if cfg!(windows) { "..\\secret.bin" } else { "../secret.bin" }), outside),
        ("in/absolute.onnx", outside_model(&c.dir.join("secret.bin").to_string_lossy()), outside),
        ("damaged.onnx", enlarging(2, 2, 3)[..40].to_vec(), "Filters: AI model: The model file cannot be read"),
        ("empty.onnx", Vec::new(), "Filters: AI model: The model file cannot be read"),
    ];
    for (name, data, expected) in cases {
        let said = checked_model(&c, &src, &model_file(&c, name, &data));
        let expected = on_processor(expected);
        let expected = expected.as_str();
        // Core ML may compute in full precision
        let full = cfg!(target_os = "macos") && name == "nan.onnx" && said == "1 1 0";
        let half = said == expected;
        assert!(half || full, "{name}: {said}");
    }
    assert_eq!(checked_model(&c, &src, &c.dir.join("none.onnx")), "Filters: AI model: The model file is missing");
    // a converted model is compared with the answer beside it: black in, black or white out
    let model = model_file(&c, "want.onnx", &enlarging(2, 2, 3));
    let wrong = if cfg!(target_os = "linux") { "The converted model gives a wrong picture" } else { "The graphics card draws this model wrong" };
    for (value, expected) in [(0.0f32, on_processor("2 1 0")), (1.0, format!("Filters: AI model: {wrong}"))] {
        let (picture, answer) = (vec![0u8; 3 * 128 * 192 * 4], value.to_le_bytes().repeat(3 * 256 * 384));
        let want = model_file(&c, "want.check", &[picture, answer].concat());
        let (code, out, err) = filter_py(&c, &src, &[format!("check={}", model.display()), format!("want={}", want.display())]);
        let said = if code == 0 { String::from_utf8_lossy(&out).into_owned() } else { err.lines().last().unwrap_or("").to_string() };
        assert_eq!(said.trim(), expected);
    }
}

#[test]
fn ai_resize_after_the_model_enlarges_to_its_height() {
    let Some(c) = ai_ctx("ai_resize_enlarges") else { return };
    // 240 lines, 480 out of the model, 720 asked for
    let src = filter_clip(&c, "testsrc2=size=320x240:rate=24:duration=0.5", &[]);
    let model = model_file(&c, "x2.onnx", &enlarging(2, 2, 3));
    let d = c.dir.join("out");
    let f = Filters { model: Some(model.clone()), height: 720, ..Default::default() };
    let (out, _) = done(run(&c, &job(&c, &src), &filter_opts(&d, f), &[]));
    let v = video_of(&c, &out);
    assert_eq!((v.width, v.height, frames_of(&c, &out)), (960, 720, 12));
    no_temp(&d);

    let src = y4m_clip(&c);
    let rows: Vec<String> = [format!("model={}", model.display()), "model_run=2:1:0".into()].to_vec();
    let file = c.dir.join("written.vpy");
    let mut args = rows.clone();
    args.extend(["height=720".to_string(), format!("write={}", file.display())]);
    let (code, out, err) = filter_py(&c, &src, &args);
    assert_eq!((code, out.len()), (0, 0), "{err}");
    let mut args = rows.clone();
    args.push("size=960x720".into());
    let (code, by_rows, err) = filter_py(&c, &src, &args);
    assert_eq!(code, 0, "{err}");
    let (code, by_script, err) = filter_py(&c, &src, &[format!("script={}", file.display())]);
    assert_eq!(code, 0, "{err}");
    assert!(y4m(&by_rows).0.starts_with("YUV4MPEG2 W960 H720 "), "{}", y4m(&by_rows).0);
    assert_eq!(y4m(&by_rows).0, y4m(&by_script).0);
    assert!(y4m(&by_rows).1 == y4m(&by_script).1, "the written script differs from the rows");
}

#[test]
fn ai_written_script_gives_what_the_rows_give() {
    let Some(c) = ai_ctx("ai_script_written") else { return };
    let src = y4m_clip(&c);
    let model = model_file(&c, "x2 ã.onnx", &enlarging(2, 2, 3));
    let rows: Vec<String> = [format!("model={}", model.display()), "model_run=2:1:0".into(), "par=16:15".into(), "kernel=sharp".into(), "grain=10".into()].to_vec();
    // 240 lines, 480 out of the model: resized to 360; and to nothing, at the model's own height
    for (height, size, head) in [(360, Some("size=512x360"), "YUV4MPEG2 W512 H360 "), (480, None, "YUV4MPEG2 W640 H480 ")] {
        let file = c.dir.join(format!("written{height}.vpy"));
        let mut args = rows.clone();
        args.extend([format!("height={height}"), format!("write={}", file.display())]);
        let (code, out, err) = filter_py(&c, &src, &args);
        assert_eq!((code, out.len()), (0, 0), "{err}");
        let mut args = rows.clone();
        args.extend(size.map(String::from));
        let (code, by_rows, err) = filter_py(&c, &src, &args);
        assert_eq!(code, 0, "{err}");
        let (code, by_script, err) = filter_py(&c, &src, &[format!("script={}", file.display()), "par=16:15".into()]);
        assert_eq!(code, 0, "{err}");
        assert!(y4m(&by_rows).0.starts_with(head), "{}", y4m(&by_rows).0);
        assert_eq!(y4m(&by_rows).0, y4m(&by_script).0);
        assert!(y4m(&by_rows).1 == y4m(&by_script).1, "the written script differs from the rows");
    }
    let mut args = rows.clone();
    args.push("model_stamp=1:1".into());
    let (code, _, err) = filter_py(&c, &src, &args);
    assert_eq!((code, err.lines().last().unwrap()), (2, "Filters: AI model: The model changed"));
    // a crop must not hide a factor that is not the model's
    let args = [format!("model={}", model_file(&c, "x4.onnx", &enlarging(4, 4, 3)).display()), "model_run=2:1:0".into()];
    let (code, _, err) = filter_py(&c, &src, &args);
    assert_eq!((code, err.lines().last().unwrap()), (2, "Filters: AI model: The model does not enlarge 2 times"), "{err}");
}

#[test]
fn ai_fixed_size_model_converts_without_seams() {
    let Some(c) = ai_ctx("ai_fixed") else { return };
    let src = y4m_clip(&c);
    let fixed = model_file(&c, "fixed.onnx", &fixed_model());
    let any = model_file(&c, "any.onnx", &enlarging(2, 2, 3));
    // the same nearest neighbour, in tiles and in one piece
    let of = |model: &Path, run: &str| {
        let (code, out, err) = filter_py(&c, &src, &[format!("model={}", model.display()), format!("model_run={run}")]);
        assert_eq!(code, 0, "{err}");
        out
    };
    let (tiled, whole) = (of(&fixed, "2:1:64"), of(&any, "2:1:0"));
    let (tiled, whole) = (y4m(&tiled), y4m(&whole));
    assert!(tiled.0.starts_with("YUV4MPEG2 W640 H480 "), "{}", tiled.0);
    assert_eq!((&tiled.0, tiled.1.len()), (&whole.0, whole.1.len()));
    let most = tiled.1.iter().zip(&whole.1).flat_map(|(a, b)| a.iter().zip(*b)).map(|(a, b)| a.abs_diff(*b)).max().unwrap();
    assert!(most <= 1, "off by {most}");
    let d = c.dir.join("out");
    let video = filter_clip(&c, "testsrc2=size=320x240:rate=24:duration=1", &[]);
    let (out, _) = done(run(&c, &job(&c, &video), &filter_opts(&d, Filters { model: Some(fixed), ..Default::default() }), &[]));
    let v = video_of(&c, &out);
    assert_eq!((v.width, v.height, frames_of(&c, &out)), (640, 480, 24));
    no_temp(&d);
}

#[test]
fn ai_model_that_reads_several_pictures_gives_the_middle_one() {
    let Some(c) = ai_ctx("ai_several") else { return };
    let src = y4m_clip(&c);
    let image = "Filters: AI model: Not an image model (3 colour channels in and out, any picture size)";
    let middle = "Filters: AI model: The model does not give the middle one of the pictures it reads";
    for (count, apart, given, expected) in [
        (3, false, 1, "2 1 0 3"),
        (9, false, 4, "2 1 0 9"),
        (5, true, 2, "2 1 0 5"),
        (9, true, 4, "2 1 0 9"),
        (15, true, 7, "2 1 0 15"),
        (5, true, 3, middle),
        (5, false, 0, middle),
        (4, false, 1, image),
        (4, true, 1, image),
        (17, true, 8, image),
    ] {
        let said = checked_model(&c, &src, &model_file(&c, "several.onnx", &several_model(count, apart, given)));
        assert_eq!(said, on_processor(expected), "{count} {apart} {given}");
    }
    // the pictures of a model that reads one, in the same places
    let of = |data: &[u8], run: &str| {
        let model = model_file(&c, "run.onnx", data);
        let (code, out, err) = filter_py(&c, &src, &[format!("model={}", model.display()), format!("model_run={run}")]);
        assert_eq!(code, 0, "{err}");
        out
    };
    let one = of(&enlarging(2, 2, 3), "2:1:0");
    for (apart, run) in [(false, "2:1:0"), (true, "2:1:0"), (true, "2:0:0"), (true, "2:1:256")] {
        let several = of(&several_model(9, apart, 4), run);
        let (a, b) = (y4m(&one), y4m(&several));
        assert_eq!((&a.0, a.1.len()), (&b.0, b.1.len()));
        let most = a.1.iter().zip(&b.1).flat_map(|(a, b)| a.iter().zip(*b)).map(|(a, b)| a.abs_diff(*b)).max().unwrap();
        assert!(most <= 1, "{apart} {run}: off by {most}");
    }
    let video = filter_clip(&c, "testsrc2=size=320x240:rate=24:duration=1", &[]);
    let model = model_file(&c, "convert.onnx", &several_model(9, true, 4));
    let d = c.dir.join("out");
    let (out, note) = done(run(&c, &job(&c, &video), &filter_opts(&d, Filters { model: Some(model), ..Default::default() }), &[]));
    let v = video_of(&c, &out);
    assert_eq!((v.width, v.height, frames_of(&c, &out)), (640, 480, 24));
    assert!(note.contains("AI model: reads 9 pictures for each one"), "{note}");
    no_temp(&d);
}

#[test]
fn ai_fit_tries_a_picture_and_tiles_match_the_whole() {
    let Some(c) = ai_ctx("ai_fit") else { return };
    // the memory query answers in the engine's Python: a try would otherwise only count errors
    let code = "import importlib.util as u, sys\ns = u.spec_from_file_location('f', sys.argv[1]); f = u.module_from_spec(s); s.loader.exec_module(f)\ntry: own = 1 << 30 if sys.platform == 'darwin' else f.card(True)[0] if sys.platform == 'win32' else 0\nexcept RuntimeError: own = 0\nprint('small' if own < 1 << 30 else f.memory_full() is not None)";
    let e = Engine::find(&c.t).unwrap();
    let o = synmux_core::tools::engine::engine_command(&e.dir, &e.python).envs(NO_CARD.iter().copied()).args(["-B", "-c", code]).arg(filter_file(&c)).output().unwrap();
    match String::from_utf8_lossy(&o.stdout).trim() {
        "small" => eprintln!("SKIP ai_fit memory query: not asked on Linux, or no card with 1 GB of its own"),
        said => assert_eq!(said, "True", "{}", String::from_utf8_lossy(&o.stderr)),
    }
    let video = filter_clip(&c, "testsrc2=size=1280x704:rate=25:duration=0.24", &[]);
    let src = c.dir.join("src.y4m");
    ff(&c.t, &[&"-i", &video, &"-f", &"yuv4mpegpipe", &src]);
    let model = model_file(&c, "x2.onnx", &enlarging(2, 2, 3));
    let check = format!("check={}", model.display());
    for tile in [0, 1024, 768, 512, 256] {
        let (code, out, err) = filter_py(&c, &src, &[check.clone(), "fit=1280x704".into(), format!("model_run=2:1:{tile}")]);
        // on macOS a larger piece may not fit in the runner's memory
        let full = cfg!(target_os = "macos") && tile != 256 && code == 4;
        assert!((code == 0 || full) && out.is_empty(), "{tile}: {code} {err}");
    }
    let none = format!("check={}", c.dir.join("none.onnx").display());
    let (code, _, err) = filter_py(&c, &src, &[none, "fit=1280x704".into(), "model_run=2:1:0".into()]);
    assert_eq!((code, err.lines().last().unwrap()), (2, "Filters: AI model: The model file is missing"), "{err}");
    let of = |tile: u32| {
        let (code, out, err) = filter_py(&c, &src, &[format!("model={}", model.display()), format!("model_run=2:1:{tile}")]);
        assert_eq!(code, 0, "{err}");
        out
    };
    // on Linux without the limit, or the whole picture would be cut too
    let whole = if cfg!(target_os = "linux") {
        let limit = "if not processor(on) or (max(w, h) <= 256 if tile == 0 else tile <= 256):";
        let run = format!("model={}", model.display());
        let (code, out, err) = python(&c, PATCHED, &[limit, "if True:", &run, "model_run=2:1:0"], Some(&src));
        assert_eq!(code, 0, "{err}");
        out
    } else {
        of(0)
    };
    for tile in [1024, 768, 512, 256] {
        let tiled = of(tile);
        let (tiled, whole) = (y4m(&tiled), y4m(&whole));
        assert_eq!((&tiled.0, tiled.1.len()), (&whole.0, whole.1.len()));
        let most = tiled.1.iter().zip(&whole.1).flat_map(|(a, b)| a.iter().zip(*b)).map(|(a, b)| a.abs_diff(*b)).max().unwrap();
        assert!(most <= 1, "{tile}: off by {most}");
    }
    // a model that fits takes the whole picture
    let d = c.dir.join("out");
    let (_, said) = done(run(&c, &job(&c, &video), &filter_opts(&d, Filters { model: Some(model), ..Default::default() }), &[]));
    // on Linux a large picture is always cut
    if cfg!(target_os = "linux") {
        assert!(said.contains("cut into pieces of at most 256 pixels a side to limit the memory used"), "{said}");
    } else {
        assert!(!said.contains("cut into"), "{said}");
    }
    no_temp(&d);
}

#[test]
fn ai_repeated_pictures_are_those_of_the_first() {
    let Some(c) = ai_ctx("ai_repeats") else { return };
    let of = |model: &PathBuf, run: &str, name: &str, filter: &str| {
        let src = c.dir.join(name);
        ff(&c.t, &[&"-f", &"lavfi", &"-i", &filter, &"-pix_fmt", &"yuv420p", &"-f", &"yuv4mpegpipe", &src]);
        let (code, out, err) = filter_py(&c, &src, &[format!("model={}", model.display()), format!("model_run={run}")]);
        assert_eq!(code, 0, "{err}");
        out
    };
    // new noise each time it runs: only a picture that was not made again is the same
    let noise = [pb_node("RandomUniformLike", &["x"], "r", &[]), pb_node("Add", &["x", "r"], "y", &[])];
    let noisy = model_file(&c, "noise.onnx", &onnx(&noise, &[], (3, [0, 0]), (3, [0, 0])));
    let same = of(&noisy, "1:0:0", "still.y4m", "color=gray:size=128x128:rate=24:duration=0.5");
    let same = y4m(&same).1;
    assert_eq!(same.len(), 12);
    // the pictures may be decided out of order, so not which ones are new, only how few
    let different = same.iter().collect::<std::collections::HashSet<_>>().len();
    assert!(different <= 6, "{different} of 12 pictures were made");
    assert!(same[0] != same[9], "picture 9 is too far from the first");
    // each picture held for 12, more than are given the first one's output
    let model = model_file(&c, "x2.onnx", &enlarging(2, 2, 3));
    let (once, held) = (of(&model, "2:1:0", "once.y4m", "testsrc2=size=128x128:rate=2:duration=3"), of(&model, "2:1:0", "held.y4m", "testsrc2=size=128x128:rate=2:duration=3,fps=24"));
    let (once, held) = (y4m(&once), y4m(&held));
    assert_eq!((once.1.len(), held.1.len()), (6, 72));
    for (n, picture) in held.1.iter().enumerate() {
        assert!(*picture == once.1[n / 12], "picture {n}");
    }
}

#[test]
fn ai_model_tags_the_matrix_of_an_untagged_source() {
    let Some(c) = ai_ctx("ai_matrix") else { return };
    let src = filter_clip(&c, "testsrc2=size=640x480:rate=24:duration=1", &[]);
    assert!(matches!(video_of(&c, &src).color.matrix, None | Some(2)));
    let model = model_file(&c, "model.onnx", &enlarging(2, 2, 3));
    let file = c.dir.join("saved.vpy");
    let args = [format!("model={}", model.display()), "model_run=2:1:0".into(), format!("write={}", file.display())];
    let (code, _, err) = filter_py(&c, &y4m_clip(&c), &args);
    assert_eq!(code, 0, "{err}");
    let d = c.dir.join("out");
    let rows = Filters { model: Some(model), ..Default::default() };
    let saved = Filters { script_text: Some(std::fs::read(&file).unwrap().into()), script: Some(file), ..Default::default() };
    for f in [rows, saved] {
        let (out, _) = done(run(&c, &job(&c, &src), &filter_opts(&d, f), &[]));
        let v = video_of(&c, &out);
        assert_eq!((v.width, v.height, v.color.matrix), (1280, 960, Some(6)), "{}", ff_text(&c.t, &out));
    }
    no_temp(&d);
}

/// The mean of each plane of all the pictures of an 8-bit 4:2:0 stream.
fn plane_means(data: &[u8]) -> [f64; 3] {
    let (head, pictures) = y4m(data);
    let of = |t: &str| head.split(' ').find_map(|p| p.strip_prefix(t)).unwrap().parse::<usize>().unwrap();
    let luma = of("W") * of("H");
    let mut sum = [0.0; 3];
    for p in &pictures {
        let p = &p["FRAME\n".len()..];
        for (i, plane) in [&p[..luma], &p[luma..luma * 5 / 4], &p[luma * 5 / 4..]].into_iter().enumerate() {
            sum[i] += plane.iter().map(|b| *b as f64).sum::<f64>() / plane.len() as f64;
        }
    }
    sum.map(|s| s / pictures.len() as f64)
}

/// Models and a clip of real footage kept for trying by hand; skipped when they are not there. Real footage: a model
/// trained on it can paint a test pattern in other colours.
#[test]
fn ai_real_models_keep_the_colours() {
    let Some(c) = ai_ctx("ai_real") else { return };
    let exp = root().join("build").join("test").join("exp");
    let dl = exp.join("ai").join("dl");
    let footage = exp.join("f3").join("clips").join("forest.mkv");
    if !footage.is_file() {
        eprintln!("SKIP ai_real: no {}", footage.display());
        return;
    }
    let clip = c.dir.join("src.y4m");
    ff(&c.t, &[&"-i", &footage, &"-frames:v", &"6", &"-vf", &"scale=320:240", &"-pix_fmt", &"yuv420p", &"-f", &"yuv4mpegpipe", &clip]);
    let (code, plain, err) = filter_py(&c, &clip, &[]);
    assert_eq!(code, 0, "{err}");
    for (folder, start, run) in [("openproteus", "2x_OpenProteus", "2 1 0"), ("realplksr", "2xPublic_realplksr", "2 0 256")] {
        let found = std::fs::read_dir(dl.join(folder)).ok().and_then(|d| {
            d.flatten().map(|e| e.path()).find(|p| p.file_name().is_some_and(|n| n.to_string_lossy().starts_with(start) && n.to_string_lossy().ends_with(".onnx")))
        });
        let Some(model) = found else {
            eprintln!("SKIP ai_real: no {folder} model in {}", dl.display());
            continue;
        };
        assert_eq!(checked_model(&c, &clip, &model), run);
        let args = [format!("model={}", model.display()), format!("model_run={}", run.replace(' ', ":"))];
        let (code, out, err) = filter_py(&c, &clip, &args);
        assert_eq!(code, 0, "{folder}: {err}");
        assert!(y4m(&out).0.starts_with("YUV4MPEG2 W640 H480 ") && y4m(&out).1.len() == 6, "{}", y4m(&out).0);
        let (before, after) = (plane_means(&plain), plane_means(&out));
        eprintln!("{folder}: plane means {before:?} -> {after:?}");
        assert!(before.iter().zip(after).all(|(a, b)| (a - b).abs() < 3.0), "{folder}: {before:?} -> {after:?}");
    }
}

#[test]
fn ai_model_converts_an_anamorphic_video() {
    let Some(mut c) = ai_ctx("ai_convert") else { return };
    // 320x240 shown at 16:9
    let src = filter_clip(&c, "testsrc2=size=320x240:rate=24:duration=1,setsar=4/3", &[]);
    let model = model_file(&c, "model.onnx", &enlarging(2, 2, 3));
    let d = c.dir.join("out");
    let mut f = Filters { model: Some(model.clone()), ..Default::default() };
    let temp = || -> std::collections::BTreeSet<_> { std::fs::read_dir(std::env::temp_dir()).unwrap().flatten().map(|e| e.file_name()).collect() };
    let before = temp();
    for (height, size, dar) in [(0, (640, 480), Some((16, 9))), (360, (640, 360), None)] {
        f.height = height;
        let (out, _) = done(run(&c, &job(&c, &src), &filter_opts(&d, f.clone()), &[]));
        let v = video_of(&c, &out);
        assert_eq!((v.width, v.height), size, "{}", ff_text(&c.t, &out));
        match dar {
            Some(dar) => assert_eq!(v.dar, Some(dar)),
            None => assert!(v.dar.is_none_or(|(n, d)| n * 9 == d * 16), "{:?}", v.dar),
        }
        assert_eq!(frames_of(&c, &out), 24);
    }
    if cfg!(target_os = "macos") {
        // filter.py removed ONNX Runtime's files
        let new: Vec<_> = temp().difference(&before).cloned().collect();
        eprintln!("ai_convert: new in the temp folder: {new:?}");
        let left: Vec<_> = new.iter().filter(|n| n.to_string_lossy().starts_with("onnxruntime-")).collect();
        assert!(left.is_empty(), "{left:?}");
        eprintln!("ai_convert: the check says {}", checked_model(&c, &src, &model));
    }
    // another file under the same name is checked again
    std::fs::write(&model, [enlarging(4, 4, 3), pb(6, "x4")].concat()).unwrap();
    f.height = 0;
    f.crop = Crop::Custom;
    f.crop_px = [0, 40, 0, 40];
    f.rotate = Rotate::Right;
    let (out, _) = done(run(&c, &job(&c, &src), &filter_opts(&d, f.clone()), &[]));
    let v = video_of(&c, &out);
    assert_eq!((v.width, v.height), (640, 1280));
    // too wide for a card's H.264 encoder
    let wide = c.dir.join("wide.mkv");
    ff(&c.t, &[&"-f", &"lavfi", &"-i", &"testsrc2=size=1100x64:rate=24:duration=0.25", &"-c:v", &"libx264", &"-pix_fmt", &"yuv420p", &wide]);
    let mut o = filter_opts(&d, Filters { model: Some(model.clone()), ..Default::default() });
    o.video = VideoCodec::AmfH264;
    // never run: the size is refused first
    c.t.vceencc = c.t.ffmpeg.clone();
    let e = failed(run(&c, &job(&c, &wide), &o, &[]));
    assert_eq!(e, "The enlarged picture is too big for this encoder. Choose a smaller Resize after the AI model or another encoder.");
    // a model that wants to read another file
    std::fs::write(c.dir.join("secret.bin"), 0.5f32.to_le_bytes()).unwrap();
    f.model = Some(model_file(&c, "hostile.onnx", &outside_model(&c.dir.join("secret.bin").to_string_lossy())));
    let e = failed(run(&c, &job(&c, &src), &filter_opts(&d, f.clone()), &[]));
    assert_eq!(e, "Filters: AI model: The model keeps data in other files, which is not allowed");
    f.model = Some(c.dir.join("gone.onnx"));
    let e = failed(run(&c, &job(&c, &src), &filter_opts(&d, f), &[]));
    assert_eq!(e, "The model is gone: gone.onnx");
    no_temp(&d);
}

#[test]
fn ai_model_in_the_preview_and_the_quality_samples() {
    let Some(c) = ai_ctx("ai_preview") else { return };
    let src = make(&c, "src.mkv", &Spec { frames: 360, subs: false, chapters: false, ..Default::default() });
    let f = Filters { model: Some(model_file(&c, "model.onnx", &enlarging(2, 2, 3))), ..Default::default() };
    let both = shown(&c, &request(&c, &src, f.clone(), 5));
    assert_eq!((both.after.width, both.after.height), (640, 360));
    let d = c.dir.join("out");
    let mut o = filter_opts(&d, f);
    o.auto_quality = true;
    let (out, note) = done(run(&c, &job(&c, &src), &o, &[]));
    assert!(note.contains("Auto quality: CRF "), "{note}");
    assert_eq!(video_of(&c, &out).height, 360);
    assert_eq!(frames_of(&c, &out), 360);
    no_temp(&d);
}

#[test]
fn ai_two_models_convert_one_after_the_other() {
    let Some(c) = ai_ctx("ai_two") else { return };
    let src = filter_clip(&c, "testsrc2=size=320x240:rate=24:duration=0.5", &[]);
    let x2 = model_file(&c, "x2.onnx", &enlarging(2, 2, 3));
    let x4 = model_file(&c, "x4.onnx", &enlarging(4, 4, 3));
    let of = |first: &Path, second: &Path| Filters { model: Some(first.to_path_buf()), model2: Some(second.to_path_buf()), ..Default::default() };
    // the same file twice; a Resize between the two, where the order of the models matters
    let between = |first: &Path, second: &Path| {
        let mut f = Filters { height: 180, ..of(first, second) };
        f.move_row(Row::Resize, Row::Model2);
        f
    };
    for (i, (f, size)) in [(of(&x2, &x2), (1280, 960)), (between(&x2, &x4), (960, 720)), (between(&x4, &x2), (480, 360))].into_iter().enumerate() {
        let d = c.dir.join(format!("out{i}"));
        let (out, _) = done(run(&c, &job(&c, &src), &filter_opts(&d, f), &[]));
        let v = video_of(&c, &out);
        assert_eq!(((v.width, v.height), frames_of(&c, &out)), (size, 12), "{i}");
        no_temp(&d);
    }
    let bad = of(&x2, &model_file(&c, "bad.onnx", b"not a model"));
    let said = failed(run(&c, &job(&c, &src), &filter_opts(&c.dir.join("bad"), bad), &[]));
    assert!(said.starts_with("Filters: AI model 2: "), "{said}");
}

#[test]
fn ai_two_models_written_script_gives_what_the_rows_give() {
    let Some(c) = ai_ctx("ai_two_script") else { return };
    let src = y4m_clip(&c);
    let x2 = format!("model={}", model_file(&c, "x2.onnx", &enlarging(2, 2, 3)).display());
    let x4 = format!("model2={}", model_file(&c, "x4.onnx", &enlarging(4, 4, 3)).display());
    let models = [x2, "model_run=2:1:0".into(), x4, "model2_run=4:1:0".into()];
    let mut outputs = Vec::new();
    for (name, order, size, head) in [
        ("x2 first", "order=denoise,dehalo,aa,model,resize,model2,sharpen", "size=240x180", "YUV4MPEG2 W960 H720 "),
        ("x4 first", "order=denoise,dehalo,aa,model2,resize,model,sharpen", "size=240x180", "YUV4MPEG2 W480 H360 "),
    ] {
        let mut rows = models.to_vec();
        rows.push(order.into());
        let file = c.dir.join(format!("{name}.vpy"));
        let mut args = rows.clone();
        args.extend(["height=180".to_string(), format!("write={}", file.display())]);
        let (code, out, err) = filter_py(&c, &src, &args);
        assert_eq!((code, out.len()), (0, 0), "{err}");
        let mut args = rows.clone();
        args.push(size.into());
        let (code, by_rows, err) = filter_py(&c, &src, &args);
        assert_eq!(code, 0, "{err}");
        let (code, by_script, err) = filter_py(&c, &src, &[format!("script={}", file.display())]);
        assert_eq!(code, 0, "{err}");
        assert!(y4m(&by_rows).0.starts_with(head), "{name}: {}", y4m(&by_rows).0);
        assert_eq!(y4m(&by_rows).0, y4m(&by_script).0);
        assert!(y4m(&by_rows).1 == y4m(&by_script).1, "{name}: the written script differs from the rows");
        outputs.push(by_rows);
    }
    assert!(outputs[0] != outputs[1], "the order changed nothing");
    let mut args = models.to_vec();
    args.push("model2_stamp=1:1".into());
    let (code, _, err) = filter_py(&c, &src, &args);
    assert_eq!((code, err.lines().last().unwrap()), (2, "Filters: AI model 2: The model changed"));
}

#[test]
fn ai_two_models_in_the_preview() {
    let Some(c) = ai_ctx("ai_two_preview") else { return };
    let src = filter_clip(&c, PREVIEW_CLIP, &[]);
    let x2 = model_file(&c, "x2.onnx", &enlarging(2, 2, 3));
    let one = Filters { model: Some(x2.clone()), ..Default::default() };
    let two = Filters { model2: Some(x2), ..one.clone() };
    // the kept process is not used for other models
    let kept = Kept::default();
    let size = |f: &Filters| {
        let got = with(&c, &request(&c, &src, f.clone(), 5), &kept, &Control::new()).unwrap();
        (got.after.width, got.after.height)
    };
    assert_eq!([size(&one), size(&two), size(&one)], [(640, 360), (1280, 720), (640, 360)]);
    drop(kept);
    // the script written from the two rows, through write_script
    let want = shown(&c, &request(&c, &src, two.clone(), 5)).after;
    let got = shown(&c, &request(&c, &src, one_shot(&c, &two), 5)).after;
    assert_eq!((got.width, got.height), (want.width, want.height));
    assert!(got.bgra == want.bgra, "the written script differs from the rows");
}

#[test]
fn ai_cancel_leaves_nothing() {
    let Some(c) = ai_ctx("ai_cancel") else { return };
    let src = filter_clip(&c, "testsrc2=size=640x360:rate=24:duration=60", &[]);
    let d = c.dir.join("out");
    let j = job(&c, &src);
    let o = filter_opts(&d, Filters { model: Some(model_file(&c, "model.onnx", &enlarging(2, 2, 3))), ..Default::default() });
    let ctl = Control::new();
    let (c2, t) = (ctl.clone(), c.t.clone());
    let seen = std::sync::Arc::new(Mutex::new(0.0f32));
    let seen2 = seen.clone();
    let h = std::thread::spawn(move || run_job(&t, &j, &o, &[], &c2, &mut |_, p, _| *seen2.lock().unwrap() = p));
    let start = std::time::Instant::now();
    while *seen.lock().unwrap() <= 0.0 && !h.is_finished() {
        assert!(start.elapsed().as_secs() < 60, "no progress");
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    ctl.cancel();
    let st = h.join().unwrap();
    assert!(matches!(st, State::Cancelled), "{st:?}");
    assert_eq!(processes_naming(&c.dir.file_name().unwrap().to_string_lossy()), "");
    no_temp(&d);
}

/// Every movable row, the resize before the model.
const RESIZE_FIRST: &str = "order=denoise,dehalo,aa,resize,model,sharpen";

/// A x2 model and a resize to 480 lines on a 960x720 clip; `early` puts the resize first.
fn order_resize_and_model(c: &Ctx, early: bool) -> Filters {
    let model = model_file(c, "x2.onnx", &enlarging(2, 2, 3));
    let mut f = Filters { model: Some(model), height: 480, ..Default::default() };
    if early {
        f.move_row(Row::Resize, Row::Model);
    }
    f
}

#[test]
fn order_resize_before_or_after_the_model_gives_its_size() {
    let Some(c) = ai_ctx("order_resize_model") else { return };
    let src = filter_clip(&c, "testsrc2=size=960x720:rate=24:duration=0.5", &[]);
    for (early, size) in [(false, (640, 480)), (true, (1280, 960))] {
        let d = c.dir.join(format!("out{early}"));
        let (out, _) = done(run(&c, &job(&c, &src), &filter_opts(&d, order_resize_and_model(&c, early)), &[]));
        let v = video_of(&c, &out);
        assert_eq!(((v.width, v.height), frames_of(&c, &out)), (size, 12), "early: {early}");
        no_temp(&d);
    }
}

#[test]
fn order_of_sharpen_and_resize_is_that_of_the_written_script() {
    let Some(c) = filter_ctx("order_script_sharpen") else { return };
    let src = y4m_clip(&c);
    let run = |args: &[String]| {
        let (code, out, err) = filter_py(&c, &src, args);
        assert_eq!(code, 0, "{args:?}: {err}");
        out
    };
    let rows: Vec<String> = ["sharpen=20", "kernel=soft"].map(String::from).to_vec();
    let mut outputs = Vec::new();
    for (name, order) in [("after", None), ("before", Some("order=denoise,dehalo,aa,model,sharpen,resize"))] {
        let mut args = rows.clone();
        args.extend(order.map(String::from));
        let file = c.dir.join(format!("{name}.vpy"));
        let mut written = args.clone();
        written.extend(["height=180".to_string(), format!("write={}", file.display())]);
        assert!(run(&written).is_empty());
        args.push("size=240x180".into());
        let by_rows = run(&args);
        let by_script = run(&[format!("script={}", file.display())]);
        assert!(y4m(&by_rows).0.starts_with("YUV4MPEG2 W240 H180 "), "{}", y4m(&by_rows).0);
        assert!(y4m(&by_rows).1 == y4m(&by_script).1, "{name}: the written script differs from the rows");
        outputs.push(by_rows);
    }
    assert!(outputs[0] != outputs[1], "the order changed nothing");
}

#[test]
fn order_reversed_converts_with_every_movable_row() {
    let Some(c) = ai_ctx("order_reversed") else { return };
    let src = filter_clip(&c, "testsrc2=size=768x576:rate=24:duration=0.5", &[]);
    let mut order = Row::ALL;
    order.reverse();
    let f = Filters {
        denoise: Denoise::Bm3d,
        denoise_strength: Denoise::Bm3d.strength().profiles[1],
        dehalo: true,
        aa: Aa::Nnedi3,
        model: Some(model_file(&c, "x2.onnx", &enlarging(2, 2, 3))),
        height: 480,
        sharpen: true,
        order,
        ..Default::default()
    };
    let d = c.dir.join("out");
    let (out, _) = done(run(&c, &job(&c, &src), &filter_opts(&d, f), &[]));
    let v = video_of(&c, &out);
    assert_eq!((v.width, v.height, frames_of(&c, &out)), (1280, 960, 12));
    no_temp(&d);
}

#[test]
fn order_shows_in_the_preview() {
    let Some(c) = ai_ctx("order_preview") else { return };
    let src = filter_clip(&c, "testsrc2=size=960x720:rate=24:duration=0.5", &[]);
    for (early, size) in [(false, (640, 480)), (true, (1280, 960))] {
        let s = shown(&c, &request(&c, &src, order_resize_and_model(&c, early), 5));
        assert_eq!((s.after.width, s.after.height), size, "early: {early}");
    }
}

#[test]
fn order_written_script_resizes_before_the_model() {
    let Some(c) = ai_ctx("order_script_model") else { return };
    let src = y4m_clip(&c);
    let model = model_file(&c, "x2.onnx", &enlarging(2, 2, 3));
    let rows: Vec<String> = [RESIZE_FIRST.to_string(), format!("model={}", model.display()), "model_run=2:1:0".into(), "par=16:15".into()].to_vec();
    let file = c.dir.join("written.vpy");
    let mut args = rows.clone();
    args.extend(["height=180".to_string(), format!("write={}", file.display())]);
    let (code, out, err) = filter_py(&c, &src, &args);
    assert_eq!((code, out.len()), (0, 0), "{err}");
    let text = std::fs::read_to_string(&file).unwrap();
    assert!(text.find("# resize").unwrap() < text.find("# AI model").unwrap(), "{text}");
    // only a Resize after a model that enlarges may enlarge
    for (order, run, test) in [(RESIZE_FIRST, "2:1:0", ">"), ("matrix=1", "1:1:0", ">"), ("matrix=1", "2:1:0", "!=")] {
        let file = c.dir.join("height.vpy");
        let args = [order.to_string(), format!("model={}", model.display()), format!("model_run={run}"), "height=720".into(), format!("write={}", file.display())];
        let (code, _, err) = filter_py(&c, &src, &args);
        assert_eq!(code, 0, "{err}");
        let text = std::fs::read_to_string(&file).unwrap();
        assert!(text.contains(&format!("if full_height {test} 720:")), "{order} {run}: {text}");
    }
    let mut args = rows.clone();
    args.push("size=256x180".into());
    let (code, by_rows, err) = filter_py(&c, &src, &args);
    assert_eq!(code, 0, "{err}");
    let (code, by_script, err) = filter_py(&c, &src, &[format!("script={}", file.display()), "par=16:15".into()]);
    assert_eq!(code, 0, "{err}");
    assert!(y4m(&by_rows).0.starts_with("YUV4MPEG2 W512 H360 "), "{}", y4m(&by_rows).0);
    assert_eq!(y4m(&by_rows).0, y4m(&by_script).0);
    assert!(y4m(&by_rows).1 == y4m(&by_script).1, "the written script differs from the rows");
}

/// Runs `code` with filter.py's path, then `args`, in the engine's Python, `input` on its standard input: the exit code,
/// the output and the last line.
fn python(c: &Ctx, code: &str, args: &[&str], input: Option<&Path>) -> (i32, Vec<u8>, String) {
    let e = Engine::find(&c.t).unwrap();
    let file = filter_file(c);
    let o = synmux_core::tools::engine::engine_command(&e.dir, &e.python).envs(NO_CARD.iter().copied()).args(["-B", "-c", code]).arg(file).args(args).stdin(input.map_or_else(std::process::Stdio::null, |p| std::fs::File::open(p).unwrap().into())).output().unwrap();
    let err = String::from_utf8_lossy(&o.stderr).trim().to_string();
    (o.status.code().unwrap_or(-1), o.stdout, err.lines().last().unwrap_or("").to_string())
}

/// filter.py as the module `f`.
#[cfg(any(target_os = "linux", windows))]
const IMPORT: &str = "import importlib.util as u, sys, time\ns = u.spec_from_file_location('f', sys.argv[1]); f = u.module_from_spec(s); s.loader.exec_module(f); f.ERR = sys.stderr\n";

/// filter.py run as it is, with its text `argv[2]` replaced by `argv[3]`.
const PATCHED: &str = "import sys\npath, old, new = sys.argv[1:4]\ntext = open(path, encoding='utf-8').read()\nassert text.count(old) == 1\nsys.argv = [path, *sys.argv[4:]]\nexec(compile(text.replace(old, new), path, 'exec'), {'__name__': '__main__'})";

#[cfg(any(target_os = "linux", windows))]
const NO_ROOM: &str = "Filters: AI model: Not enough free memory for this model";

/// The file whose lock lets one process at a time have a model.
#[cfg(target_os = "linux")]
fn model_lock() -> std::fs::File {
    // SAFETY: getuid never fails; the entry is this user's own and is read at once.
    let home = unsafe { std::ffi::CStr::from_ptr((*libc::getpwuid(libc::getuid())).pw_dir) };
    let path = Path::new(<std::ffi::OsStr as std::os::unix::ffi::OsStrExt>::from_bytes(home.to_bytes())).join(".cache/synmux-ai.lock");
    std::fs::OpenOptions::new().read(true).write(true).create(true).truncate(false).open(path).unwrap()
}

#[cfg(target_os = "linux")]
#[test]
fn ai_guard_ends_the_process_before_the_memory_does() {
    let Some(c) = ai_ctx("ai_guard_memory") else { return };
    // the watchdog, with a floor above what is free
    let code = format!("{IMPORT}f.FLOOR = 1 << 60; f.step = 'AI model'; f.guard(); time.sleep(10)");
    let (code, _, said) = python(&c, &code, &[], None);
    assert_eq!((code, said.as_str()), (4, NO_ROOM));
    // too little to start with: it is not loaded, or this file would be found damaged
    let check = format!("check={}", model_file(&c, "bad.onnx", b"not a model").display());
    let (code, _, said) = python(&c, PATCHED, &["START = 4 << 30", "START = 1 << 60", &check], None);
    assert_eq!((code, said.as_str()), (4, NO_ROOM));
}

#[cfg(target_os = "linux")]
#[test]
fn ai_guard_refuses_a_second_model() {
    let Some(c) = ai_ctx("ai_guard_lock") else { return };
    let lock = model_lock();
    lock.lock().unwrap();
    // a model with its own tile is tried twice: the second refusal does not wait
    let check = format!("check={}", model_file(&c, "fixed.onnx", &fixed_model()).display());
    let start = std::time::Instant::now();
    let (code, _, said) = python(&c, PATCHED, &["LOCK_WAIT = 30", "LOCK_WAIT = 3", &check], None);
    assert_eq!((code, said.as_str()), (2, "Filters: AI model: Another AI model is already running in Synmux"));
    assert!(start.elapsed().as_secs() < 6, "{:?}", start.elapsed());
    // a check for the card: nothing drawn there, so no second one without the card
    let (code, out, _) = python(&c, PATCHED, &["LOCK_WAIT = 30", "LOCK_WAIT = 0", &check, "on=card"], None);
    assert_eq!((code, String::from_utf8_lossy(&out).into_owned()), (2, String::new()));
    // a script that loads a model by itself
    let script = c.dir.join("own.vpy");
    std::fs::write(&script, "clip = core.ort.Model([clip], 'm.onnx')\nclip.set_output()\n").unwrap();
    let args = ["probe=320x240@24:1:8".to_string(), format!("script={}", script.display())];
    let (code, _, said) = python(&c, PATCHED, &["LOCK_WAIT = 30", "LOCK_WAIT = 3", &args[0], &args[1]], None);
    assert_eq!((code, said.as_str()), (2, "Filters: AI model: Another AI model is already running in Synmux"));
}

#[cfg(target_os = "linux")]
#[test]
fn ai_guard_cuts_the_whole_picture_into_pieces() {
    let Some(c) = ai_ctx("ai_guard_pieces") else { return };
    let code = format!(
        "{IMPORT}import vapoursynth as vs\nfrom vapoursynth import core\ncore.max_cache_size = 1024\nreal, seen = f.layout, []\n\
         f.layout = lambda *a: seen.append(real(*a)) or seen[-1]\n\
         for w, h in ((1280, 704), (256, 200)):\n    f.enlarge(core.std.BlankClip(width=w, height=h, format=vs.RGBS, length=1), sys.argv[2], False, 0)\n\
         print([(s[2], s[3]) for s in seen]); seen.clear()\n\
         for tile in (0, 1024):\n    f.enlarge(core.std.BlankClip(width=1280, height=704, format=vs.RGBS, length=1), sys.argv[3], False, tile)\n\
         print([(s[2], s[3]) for s in seen])"
    );
    let model = model_file(&c, "x2.onnx", &enlarging(2, 2, 3));
    // one that declares a square and takes any size
    let square = model_file(&c, "square.onnx", &onnx(&[resize_node("x")], &[pb_floats("s", &[1.0, 1.0, 2.0, 2.0])], (3, [128, 128]), (3, [256, 256])));
    let (code, out, said) = python(&c, &code, &[&model.to_string_lossy(), &square.to_string_lossy()], None);
    let expected = "[([256, 256], [16, 16]), ([256, 256], [0, 0])]\n[([256, 256], [16, 16]), ([256, 256], [16, 16])]";
    assert_eq!((code, String::from_utf8_lossy(&out).trim()), (0, expected), "{said}");
}

/// A model that takes each picture's own mean into account gives neighbouring pieces another brightness.
#[cfg(target_os = "linux")]
#[test]
fn ai_pieces_fade_into_each_other() {
    let Some(c) = ai_ctx("ai_fade") else { return };
    let nodes = [
        pb_node("GlobalAveragePool", &["x"], "mean", &[]),
        pb_node("Mul", &["mean", "k"], "part", &[]),
        pb_node("Add", &["x", "part"], "z", &[]),
        resize_node("z"),
    ];
    let weights = [pb_floats("k", &[0.25]), pb_floats("s", &[1.0, 1.0, 2.0, 2.0])];
    let model = model_file(&c, "mean.onnx", &onnx(&nodes, &weights, (3, [0, 0]), (3, [0, 0])));
    let code = format!(
        r#"{IMPORT}import numpy, vapoursynth as vs
core = vs.core
core.max_cache_size = 1024  # MB, as main() sets it
blank = core.std.BlankClip(width=704, height=448, format=vs.RGBS, length=3)
def slope(n, f):
    out = f.copy()
    for p in range(3):
        numpy.asarray(out[p])[:] = numpy.linspace(0, 0.5, 704, dtype='f4') + numpy.linspace(0, 0.3, 448, dtype='f4')[:, None] + n / 10
    return out
clip = blank.std.ModifyFrame(blank, slope)
out = f.enlarge(clip, sys.argv[2], False, 256)[0]
assert (out.width, out.height, out.num_frames) == (1408, 896, 3), out
for n in (2, 0, 1):
    with out.get_frame(n) as frame:
        made = numpy.stack([numpy.asarray(frame[p]) for p in range(3)])
    steps = [float(numpy.abs(numpy.diff(made, axis=axis)).max()) for axis in (1, 2)]
    print(n, steps, float(made.mean()))
    assert max(steps) < 0.008, steps
    assert abs(made.mean() - 1.25 * (0.4 + n / 10)) < 0.01, made.mean()
"#
    );
    let (code, out, said) = python(&c, &code, &[&model.to_string_lossy()], None);
    assert_eq!(code, 0, "{}{said}", String::from_utf8_lossy(&out));
    eprintln!("ai_fade: {}", String::from_utf8_lossy(&out));
}

#[cfg(target_os = "linux")]
#[test]
fn ai_guard_is_not_held_by_an_idle_preview() {
    let Some(c) = ai_ctx("ai_guard_preview") else { return };
    let src = filter_clip(&c, PREVIEW_CLIP, &[]);
    let f = Filters { model: Some(model_file(&c, "x2.onnx", &enlarging(2, 2, 3))), ..Default::default() };
    let kept = Kept::default();
    with(&c, &request(&c, &src, f, 5), &kept, &Control::new()).unwrap();
    let lock = model_lock();
    assert!(lock.try_lock().is_ok(), "a preview's process still has the model");
    drop(kept);
}

/// Tools whose engine is the real one behind a shell script: it notes every run of filter.py and, for those
/// whose arguments match `when`, gives it `new` in place of `old`.
#[cfg(target_os = "linux")]
fn short_of_memory(c: &mut Ctx, when: &str, old: &str, new: &str) -> PathBuf {
    let case = format!("{when}) script=$1; shift; exec \"$real\" -I -X utf8 \"$patched\" \"$script\" '{old}' '{new}' \"$@\";;");
    behind_a_shell(c, PATCHED, &case)
}

/// The same for source.py, which is given with -c: the runs that match `when` get `new` in place of `old`.
#[cfg(target_os = "linux")]
fn short_source(c: &mut Ctx, when: &str, old: &str, new: &str) -> PathBuf {
    let code = "import sys\nold, new, code = sys.argv[1:4]\nassert code.count(old) == 1\nsys.argv = ['-c', *sys.argv[4:]]\nexec(compile(code.replace(old, new), '<string>', 'exec'), {'__name__': '__main__'})";
    let case = format!("{when}) shift; code=$1; shift; exec \"$real\" -I -X utf8 \"$patched\" '{old}' '{new}' \"$code\" \"$@\";;");
    behind_a_shell(c, code, &case)
}

/// Gives `c` tools whose Python is a shell script that notes each run's arguments, on one line, and has `case`, with
/// `patched` the file that holds `code`; the file of the notes.
#[cfg(target_os = "linux")]
fn behind_a_shell(c: &mut Ctx, code: &str, case: &str) -> PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let real = Engine::find(&c.t).unwrap();
    let root = c.dir.join("tools").join("filters");
    let engine = root.join(real.dir.file_name().unwrap());
    let python = engine.join(real.python.strip_prefix(&real.dir).unwrap());
    std::fs::create_dir_all(python.parent().unwrap()).unwrap();
    std::fs::copy(real.dir.parent().unwrap().join("state.txt"), root.join("state.txt")).unwrap();
    for name in ["synmux-engine.txt", "passed"] {
        std::fs::copy(real.dir.join(name), engine.join(name)).unwrap();
    }
    let (runs, patched) = (c.dir.join("runs.txt"), c.dir.join("patched.py"));
    std::fs::write(&patched, code).unwrap();
    // engine_command's -I -X utf8 first
    let wrapper = format!(
        "#!/bin/sh\nshift 3\nreal='{real}' patched='{patched}'\nprintf '%s' \"$*\" | tr '\\n' ' ' >> '{runs}'\necho >> '{runs}'\ncase \"$*\" in\n{case}\nesac\nexec \"$real\" -I -X utf8 \"$@\"\n",
        runs = runs.display(),
        real = real.python.display(),
        patched = patched.display(),
    );
    std::fs::write(&python, wrapper).unwrap();
    std::fs::set_permissions(&python, std::fs::Permissions::from_mode(0o755)).unwrap();
    let mut t = synmux_core::tools::Tools::at(&c.dir.join("tools"));
    (t.ffmpeg, t.mkvmerge, t.x264) = (c.t.ffmpeg.clone(), c.t.mkvmerge.clone(), c.t.x264.clone());
    c.t = t;
    runs
}

/// The runs noted since the last call: the model's tries and the runs that filter pictures.
#[cfg(target_os = "linux")]
fn runs_of(log: &Path) -> (Vec<String>, Vec<String>) {
    let all = std::fs::read_to_string(log).unwrap_or_default();
    let _ = std::fs::remove_file(log);
    all.lines().map(str::to_string).partition(|l| l.contains(" check="))
}

#[cfg(target_os = "linux")]
const NO_START: (&str, &str) = ("START = 4 << 30", "START = 1 << 60");

#[cfg(target_os = "linux")]
const KILL_SELF: (&str, &str) = ("START = 4 << 30", "START = 4 << 30; os.kill(os.getpid(), 9)");

/// No core dump: the desktop must not report it.
#[cfg(target_os = "linux")]
const ABORT_SELF: (&str, &str) = ("START = 4 << 30", "START = 4 << 30; import resource; resource.setrlimit(resource.RLIMIT_CORE, (0, 0)); os.kill(os.getpid(), 6)");

#[cfg(target_os = "linux")]
const CRASHED: &str = "Filters: AI model: The model's engine crashed (signal 6)";

#[cfg(target_os = "linux")]
fn x2(c: &Ctx) -> Filters {
    Filters { model: Some(model_file(c, "x2.onnx", &enlarging(2, 2, 3))), ..Default::default() }
}

#[cfg(target_os = "linux")]
#[test]
fn ai_memory_stops_a_conversion_at_once() {
    for (name, (old, new), why) in [("ai_memory_convert", NO_START, NO_ROOM), ("ai_memory_killed", KILL_SELF, NO_ROOM), ("ai_memory_aborted", ABORT_SELF, CRASHED)] {
        let Some(mut c) = ai_ctx(name) else { return };
        let src = filter_clip(&c, PREVIEW_CLIP, &[]);
        let log = short_of_memory(&mut c, "*' check='*) ;;\n*", old, new);
        let d = c.dir.join("out");
        let o = filter_opts(&d, x2(&c));
        let ov = Engine::find(&c.t).unwrap().ov;
        // the second time the pieces are tried again, and OpenVINO is not
        for first in [true, false] {
            let ctl = Control::new();
            assert_eq!(failed(run_job(&c.t, &job(&c, &src), &o, &[], &ctl, &mut |_, _, _| {})), why);
            assert!(ctl.memory_failed());
            let (tries, filtered) = runs_of(&log);
            assert_eq!(filtered.len(), 1, "{filtered:?}");
            assert!(tries.iter().any(|l| l.contains(" fit=")), "{tries:?}");
            assert_eq!(filtered[0].contains(":ov"), ov && first, "{filtered:?}");
            no_temp(&d);
        }
    }
}

#[cfg(target_os = "linux")]
#[test]
fn ai_memory_stops_at_the_models_check() {
    for (name, (old, new)) in [("ai_memory_check", NO_START), ("ai_memory_check_killed", KILL_SELF)] {
        let Some(mut c) = ai_ctx(name) else { return };
        let src = filter_clip(&c, PREVIEW_CLIP, &[]);
        let log = short_of_memory(&mut c, "*' check='*", old, new);
        let d = c.dir.join("out");
        assert_eq!(failed(run(&c, &job(&c, &src), &filter_opts(&d, x2(&c)), &[])), NO_ROOM);
        let (tries, filtered) = runs_of(&log);
        // too little memory for the card's check ends it; without that one OpenVINO's comes first, and gives way
        let e = Engine::find(&c.t).unwrap();
        let checks = 1 + usize::from(e.ov && !e.ncnn);
        assert_eq!((tries.len(), filtered.len()), (checks, 0), "{tries:?} {filtered:?}");
        no_temp(&d);
    }
}

#[cfg(target_os = "linux")]
#[test]
fn ai_memory_stops_auto_quality_before_the_whole_encode() {
    let Some(mut c) = ai_ctx("ai_memory_quality") else { return };
    let src = make(&c, "src.mkv", &Spec { frames: 360, subs: false, chapters: false, ..Default::default() });
    let log = short_of_memory(&mut c, "*' check='*) ;;\n*", NO_START.0, NO_START.1);
    let d = c.dir.join("out");
    let mut o = filter_opts(&d, x2(&c));
    o.auto_quality = true;
    assert_eq!(failed(run(&c, &job(&c, &src), &o, &[])), NO_ROOM);
    let filtered = runs_of(&log).1;
    assert_eq!(filtered.len(), 1, "{filtered:?}");
    no_temp(&d);
}

#[cfg(target_os = "linux")]
#[test]
fn ai_memory_stops_the_preview_at_the_kept_process() {
    for (name, (old, new), why) in [("ai_memory_preview", NO_START, NO_ROOM), ("ai_memory_preview_killed", KILL_SELF, NO_ROOM), ("ai_memory_preview_aborted", ABORT_SELF, CRASHED)] {
        let Some(mut c) = ai_ctx(name) else { return };
        let src = filter_clip(&c, PREVIEW_CLIP, &[]);
        let log = short_of_memory(&mut c, "*' check='*) ;;\n*", old, new);
        let r = request(&c, &src, x2(&c), 5);
        let e = with(&c, &r, &Kept::default(), &Control::new()).map(|_| ()).unwrap_err();
        assert!(matches!(&e, synmux_core::filters::preview::Error::Failed(m) if m == why), "{e:?}");
        let filtered = runs_of(&log).1;
        assert!(filtered.len() == 1 && filtered[0].ends_with(" keep=1"), "{filtered:?}");
    }
}

#[cfg(target_os = "linux")]
#[test]
fn ai_memory_said_by_the_plugin_ends_with_4() {
    let Some(c) = ai_ctx("ai_memory_plugin") else { return };
    let check = format!("check={}", model_file(&c, "x2.onnx", &enlarging(2, 2, 3)).display());
    for error in ["RuntimeError('ortapi-> out of memory')", "RuntimeError('ortapi-> std::bad_alloc')", "MemoryError()"] {
        let new = format!("raise {error}; out = core.ort.Model(");
        let (code, _, said) = python(&c, PATCHED, &["out = core.ort.Model(", &new, &check], None);
        assert_eq!((code, said.as_str()), (4, NO_ROOM), "{error}");
    }
}

#[cfg(target_os = "linux")]
#[test]
fn ai_processor_has_no_half_precision_try() {
    let Some(mut c) = ai_ctx("ai_memory_half") else { return };
    let src = filter_clip(&c, PREVIEW_CLIP, &[]);
    // no ' in it: the wrapper quotes with that
    let new = r#"exec("if half: raise RuntimeError(\"ortapi-> std::bad_alloc\")"); out = core.ort.Model("#;
    let log = short_of_memory(&mut c, "*' check='*", "out = core.ort.Model(", new);
    let d = c.dir.join("out");
    done(run(&c, &job(&c, &src), &filter_opts(&d, x2(&c)), &[]));
    let (tries, filtered) = runs_of(&log);
    // the check, OpenVINO's when the engine has it, and the fit
    let tried = 2 + usize::from(Engine::find(&c.t).unwrap().ov);
    assert_eq!((tries.len(), filtered.len()), (tried, 1), "{tries:?} {filtered:?}");
    no_temp(&d);
}

/// A .vpy source whose script loads a model by itself.
#[cfg(target_os = "linux")]
fn ai_source(c: &Ctx) -> PathBuf {
    let model = model_file(c, "x2.onnx", &enlarging(2, 2, 3));
    let file = c.dir.join("ai.vpy");
    let text = format!(
        "import vapoursynth as vs\ncore = vs.core\nclip = core.std.BlankClip(width=64, height=64, format=vs.RGBS, length=8, fpsnum=24)\ncore.ort.Model([clip], r'{}', provider='CPU').set_output()\n",
        model.display()
    );
    std::fs::write(&file, text).unwrap();
    file
}

#[cfg(target_os = "linux")]
fn source_job(c: &Ctx, vpy: &Path, out: &Path, ctl: &Control) -> State {
    let o = opts(VideoCodec::X264, false, AudioCodec::Copy, Container::Mkv, out);
    run_job(&c.t, &job(c, vpy), &o, &[], ctl, &mut |_, _, _| {})
}

/// The runs noted since the last call that send a script's pictures.
#[cfg(target_os = "linux")]
fn fed_of(log: &Path) -> usize {
    let all = std::fs::read_to_string(log).unwrap_or_default();
    let _ = std::fs::remove_file(log);
    all.lines().filter(|l| l.contains(" at=")).count()
}

#[cfg(target_os = "linux")]
#[test]
fn ai_memory_of_a_script_source_stops_the_run() {
    let no_room = "Script: AI model: Not enough free memory for this model";
    let killed = "Script: AI model: Not enough free memory for this model";
    for (name, (old, new), why) in [("ai_memory_source", NO_START, no_room), ("ai_memory_source_killed", KILL_SELF, killed)] {
        let Some(mut c) = ai_ctx(name) else { return };
        let vpy = ai_source(&c);
        let log = short_source(&mut c, "*' at='*", old, new);
        let (d, ctl) = (c.dir.join("out"), Control::new());
        assert_eq!(failed(source_job(&c, &vpy, &d, &ctl)), why);
        assert!(ctl.memory_failed());
        assert_eq!(fed_of(&log), 1);
        no_temp(&d);
    }
}

#[cfg(target_os = "linux")]
#[test]
fn ai_memory_of_a_script_source_at_its_opening_stops_the_queue() {
    let no_room = "Script: AI model: Not enough free memory for this model";
    let killed = "Script: AI model: Not enough free memory for this model";
    for (name, (old, new), why) in [("ai_memory_open", NO_START, no_room), ("ai_memory_open_killed", KILL_SELF, killed)] {
        let Some(mut c) = ai_ctx(name) else { return };
        let vpy = ai_source(&c);
        // listed while there is still room
        let j = job(&c, &vpy);
        let log = short_source(&mut c, "*' info'", old, new);
        let (d, ctl) = (c.dir.join("out"), Control::new());
        let o = opts(VideoCodec::X264, false, AudioCodec::Copy, Container::Mkv, &d);
        assert_eq!(failed(run_job(&c.t, &j, &o, &[], &ctl, &mut |_, _, _| {})), why);
        assert!(ctl.memory_failed());
        assert_eq!(std::fs::read_to_string(&log).unwrap().lines().count(), 1);
        no_temp(&d);
    }
}

#[cfg(target_os = "linux")]
#[test]
fn ai_guard_of_a_script_source_fails_plainly_while_another_model_runs() {
    let Some(mut c) = ai_ctx("ai_guard_source_lock") else { return };
    let vpy = ai_source(&c);
    short_source(&mut c, "*", "LOCK_WAIT = 30", "LOCK_WAIT = 3");
    let (d, ctl) = (c.dir.join("out"), Control::new());
    let lock = model_lock();
    lock.lock().unwrap();
    // listing takes no lock
    let j = job(&c, &vpy);
    let o = opts(VideoCodec::X264, false, AudioCodec::Copy, Container::Mkv, &d);
    assert_eq!(failed(run_job(&c.t, &j, &o, &[], &ctl, &mut |_, _, _| {})), "Script: Another AI model is already running in Synmux");
    assert!(!ctl.memory_failed());
}

#[cfg(target_os = "linux")]
#[test]
fn ai_guard_takes_a_4_of_a_script_without_a_model_for_a_crash() {
    let crashed = "Script: crashed with exit code 4";
    let Some(c) = ai_ctx("ai_guard_source_four") else { return };
    let (vpy, flag, d) = (c.dir.join("four.vpy"), c.dir.join("flag"), c.dir.join("out"));
    let head = "import os\nimport vapoursynth as vs\nclip = vs.core.std.BlankClip(width=64, height=64, format=vs.YUV420P8, length=8, fpsnum=24)\n";
    // the pictures' run alone gets past the first one
    let text = format!(
        "{head}if os.path.exists(r'{}'):\n    os._exit(4)\ndef end(n):\n    if n:\n        os._exit(4)\n    return clip\nclip.std.FrameEval(end).set_output()\n",
        flag.display()
    );
    std::fs::write(&vpy, text).unwrap();
    let j = job(&c, &vpy);
    let o = opts(VideoCodec::X264, false, AudioCodec::Copy, Container::Mkv, &d);
    for opening in [false, true] {
        if opening {
            std::fs::write(&flag, "").unwrap();
            assert_eq!(synmux_core::media::probe::probe(&c.t, &vpy).unwrap_err(), crashed);
        }
        let ctl = Control::new();
        assert_eq!(failed(run_job(&c.t, &j, &o, &[], &ctl, &mut |_, _, _| {})), crashed);
        assert!(!ctl.memory_failed());
    }
}

#[cfg(target_os = "linux")]
#[test]
fn ai_guard_leaves_a_script_source_without_a_model_alone() {
    let Some(mut c) = ai_ctx("ai_guard_source_plain") else { return };
    let vpy = c.dir.join("plain.vpy");
    std::fs::write(&vpy, "import vapoursynth as vs\nvs.core.std.BlankClip(width=64, height=64, format=vs.YUV420P8, length=8, fpsnum=24).set_output()\n").unwrap();
    short_source(&mut c, "*", "LOCK_WAIT = 30", "LOCK_WAIT = 3");
    let lock = model_lock();
    lock.lock().unwrap();
    done(source_job(&c, &vpy, &c.dir.join("out"), &Control::new()));
}

#[cfg(target_os = "linux")]
#[test]
fn ai_card_functions_choose_count_and_refuse() {
    let Some(c) = ai_ctx("ai_card_functions") else { return };
    let good = model_file(&c, "x2.onnx", &enlarging(2, 2, 3));
    let grey = model_file(&c, "grey.onnx", &enlarging(2, 2, 1));
    let big = model_file(&c, "big.onnx", &onnx(&[resize_node("x")], &[pb_floats("s", &[1.0, 1.0, 2.0, 2.0])], (3, [512, 512]), (3, [0, 0])));
    let several = model_file(&c, "three.onnx", &several_model(3, true, 1));
    let code = format!(
        r#"{IMPORT}import os
d = lambda kind, storage=1, packed=1: dict(type=kind, vendor_id=4098, device_id=kind, support_fp16_storage=storage, support_fp16_packed=packed)
assert f.choose([d(3), d(1), d(0), d(0)]) == dict(index=2, type=0, vendor_id=4098, device_id=0, half=True)
assert f.choose([d(3), d(1, 1, 0)]) == dict(index=1, type=1, vendor_id=4098, device_id=1, half=False)
assert f.choose([d(3), d(2)]) is None and f.choose([]) is None
drm = sys.argv[2]
def put(n, **files):
    os.makedirs(f'{{drm}}/card{{n}}/device', exist_ok=True)
    for name, value in files.items():
        with open(f'{{drm}}/card{{n}}/device/{{name}}', 'w') as out:
            out.write(f'{{value}}\n')
GB = 1 << 30
card = dict(type=0, vendor_id=4098, device_id=5)
put(0, vendor='0x1002', device='0x0005', mem_info_vram_used=GB, mem_info_vram_total=4 * GB, mem_info_gtt_used=0, mem_info_gtt_total=GB // 2)
put(1, vendor='0x10de', device='0x0005')
used, total = f.counters(card, drm)
assert used.endswith('card0/device/mem_info_vram_used') and f.card_room(card, drm) == [used, total]
integrated = dict(card, type=1)
try:
    f.card_room(integrated, drm)
    raise AssertionError('half a GB of room')
except f.NoFit:
    pass
put(0, mem_info_gtt_total=GB)
assert f.counters(integrated, drm)[1].endswith('mem_info_gtt_total') and f.card_room(integrated, drm)
# a dedicated card: 80 % of what is free counts
put(0, mem_info_vram_used=3 * GB - GB // 8)
try:
    f.card_room(card, drm)
    raise AssertionError('80 % of the free memory')
except f.NoFit:
    pass
f.watched = [used, total]
assert not f.card_full()
put(0, mem_info_vram_used=4 * GB * 9 // 10)
assert f.card_full()
put(2, vendor='0x1002', device='0x0005', mem_info_vram_used=0, mem_info_vram_total=GB)
assert f.counters(card, drm) is None and f.card_room(card, drm) is None
assert [f.for_card(p) for p in sys.argv[3:]] == [True, False, False, True]
assert f.limited(sys.argv[3], 1920, 1080, 0) == 256
f.input_dims = lambda path: [1, 3, *sizes]
for sizes, taken in [((None, None), True), ((64, 64), True), ((128, 128), True), ((256, 256), True), ((32, 32), False),
                     ((2048, 2048), False), ((1080, 1920), False), ((None, 128), False), ((128, None), False)]:
    assert f.for_card(sys.argv[3]) == taken, sizes
assert all(map(f.says_ncnn, ['core.ncnn.Model([clip], p)', 'vs.core . ncnn.Version()', 'x = NCNN']))
assert not any(map(f.says_ncnn, ["p = r'D:/ncnn/NCNN.onnx'", '# core.ncnn', '"""core.ncnn"""', 'ncnn = 1', 'core.ort.Model(', '(']))
opt = lambda **o: (lambda key, default=None: o.get(key, default))
assert f.shares_card(opt(model='m', model_run='2:1:0:card', denoise='bm3d', vulkan='bm3d'))
assert not f.shares_card(opt(model='m', model_run='2:1:0', denoise='bm3d', vulkan='bm3d'))
with open(drm + '.vpy', 'w') as out:
    out.write('# ai_model\nclip = clip\n')
assert not f.shares_card(opt(script=drm + '.vpy'))
with open(drm + '.vpy', 'a') as out:
    out.write('clip = ai_model(clip)\n')
assert f.shares_card(opt(script=drm + '.vpy'))
# with a model on the card NNEDI3 and EEDI3 stay off Vulkan, gpu=1 or not
for way, plain in [('nnedi3', 'NNEDI3(gpu=False)'), ('eedi3', 'EEDI3(backend=EEDI3.Backend.CPU)')]:
    rows = opt(aa=way, aa_strength='50', model='m', model_run='2:0:0:card')
    assert f"way = {{plain}}\n" in dict(f.chain(rows))['anti-aliasing']
    assert 'if gpu' in dict(f.chain(opt(aa='eedi3', aa_strength='50')))['anti-aliasing']
"#
    );
    let drm = c.dir.join("drm");
    let args = [&drm, &good, &grey, &big, &several].map(|p| p.to_str().unwrap().to_string());
    let (code, out, said) = python(&c, &code, &args.iter().map(String::as_str).collect::<Vec<_>>(), None);
    assert_eq!(code, 0, "{said} {}", String::from_utf8_lossy(&out));
}

#[cfg(target_os = "linux")]
#[test]
fn ai_card_failures_on_stderr_end_the_process() {
    let Some(c) = ai_ctx("ai_card_stderr") else { return };
    // as the plugin's library says it: from C, on fd 2
    let code = format!(
        "{IMPORT}import ctypes\nf.listen(); f.step = 'AI model'\nc = ctypes.CDLL(None)\nc.fputs(b'vkQueueSubmit failed -4\\n', ctypes.c_void_p.in_dll(c, 'stderr'))\ntime.sleep(10)"
    );
    let (code, _, said) = python(&c, &code, &[], None);
    assert_eq!((code, said.as_str()), (4, "Filters: AI model: The graphics card failed: vkQueueSubmit failed"));
}

#[cfg(target_os = "linux")]
#[test]
fn ai_card_asked_for_and_not_there_is_not_the_processor() {
    let Some(c) = ai_ctx("ai_no_card") else { return };
    let src = y4m_clip(&c);
    let model = model_file(&c, "x2.onnx", &enlarging(2, 2, 3));
    // a row: no line but this, and exit 4; in the encode and in the fit
    let said = (4, "Filters: AI model: The graphics card cannot be used");
    let row = [format!("model={}", model.display()), "model_run=2:0:0:card".to_string()];
    let fit = [format!("check={}", model.display()), "fit=192x64".to_string(), "model_run=2:0:0:card".to_string()];
    for args in [&row[..], &fit[..]] {
        let (code, _, err) = filter_py(&c, &src, args);
        assert_eq!((code, err.lines().last().unwrap()), said, "{err}");
    }
    // a user's script may run on the processor
    let script = model_file(&c, "own.vpy", format!("clip = ai_model(clip, {:?}, 2, False, 0, matrix, on='card')\nclip.set_output()\n", model.to_str().unwrap()).as_bytes());
    let (code, _, err) = filter_py(&c, &src, &[format!("script={}", script.display())]);
    assert_eq!(code, 0, "{err}");
}

#[cfg(target_os = "linux")]
#[test]
fn ai_guard_that_cannot_read_the_counters_says_why() {
    let Some(c) = ai_ctx("ai_guard_counters") else { return };
    let code = format!("{IMPORT}f.step = 'AI model'; f.watched = ['/nonexistent/used', '/nonexistent/total']; f.guard(); time.sleep(10)");
    let (code, _, said) = python(&c, &code, &[], None);
    assert_eq!(code, 4, "{said}");
    assert!(said.lines().last().unwrap().starts_with("Filters: AI model: Cannot read the free memory: "), "{said}");
}

#[cfg(target_os = "linux")]
#[test]
fn ai_script_that_loads_the_cards_plugin_is_refused() {
    let Some(c) = ai_ctx("ai_script_ncnn") else { return };
    let src = y4m_clip(&c);
    let said = "Scripts can use the graphics card for AI models only through ai_model()";
    // by name, and by a way the text does not show
    for (name, text) in [
        ("named.vpy", "x = core.ncnn\nclip.set_output()\n"),
        ("loaded.vpy", "import os\ncore.std.LoadPlugin(os.path.join(os.path.dirname(vs.__file__), 'ncnn', 'libvsncnn.so'))\nclip.set_output()\n"),
    ] {
        let file = model_file(&c, name, text.as_bytes());
        let (code, _, err) = filter_py(&c, &src, &[format!("script={}", file.display())]);
        assert_eq!((code, err.lines().last().unwrap()), (2, format!("Filters: script: {said}").as_str()), "{name}: {err}");
    }
    let file = model_file(&c, "source.vpy", b"import os\nimport vapoursynth as vs\nvs.core.std.LoadPlugin(os.path.join(os.path.dirname(vs.__file__), 'ncnn', 'libvsncnn.so'))\nvs.core.std.BlankClip(format=vs.YUV420P8, length=2).set_output()\n");
    let failure = synmux_core::media::probe::probe(&c.t, &file).unwrap_err().to_string();
    assert!(failure.ends_with(said), "{failure}");
}

/// Runs filter.py as it is, with each text of `argv[2]` (a JSON list of pairs) replaced by its own.
#[cfg(target_os = "linux")]
const PATCHED_ALL: &str = "import json, sys\npath, pairs = sys.argv[1:3]\ntext = open(path, encoding='utf-8').read()\nfor old, new in json.loads(pairs):\n    assert text.count(old) == 1, old\n    text = text.replace(old, new)\nsys.argv = [path, *sys.argv[3:]]\nexec(compile(text, path, 'exec'), {'__name__': '__main__'})";

/// A 3x3 mean of each channel, then twice the size: pieces that do not overlap would show a seam.
#[cfg(any(target_os = "linux", windows))]
fn blurring_model() -> Vec<u8> {
    let raw: Vec<u8> = (0..81).flat_map(|i| (if (i / 27) == (i / 9 % 3) { 1.0f32 / 9.0 } else { 0.0 }).to_le_bytes()).collect();
    let weights = [pb_int(1, 3), pb_int(1, 3), pb_int(1, 3), pb_int(1, 3), pb_int(2, 1), pb(8, "k"), pb(9, raw)].concat();
    let ints = |name: &str, values: &[u64]| {
        let values: Vec<u8> = values.iter().flat_map(|v| pb_int(8, *v)).collect();
        pb(5, [pb(1, name), values, pb_int(20, 7)].concat())
    };
    let attributes = [ints("kernel_shape", &[3, 3]), ints("pads", &[1, 1, 1, 1])].concat();
    let nodes = [pb_node("Conv", &["x", "k"], "z", &attributes), resize_node("z")];
    onnx(&nodes, &[weights, pb_floats("s", &[1.0, 1.0, 2.0, 2.0])], (3, [0, 0]), (3, [0, 0]))
}

/// The card's plugin on llvmpipe, Vulkan on the processor, and on nothing else: the loader is given that driver only,
/// and nothing is loaded on a device unless every one there is llvmpipe.
#[cfg(target_os = "linux")]
#[test]
fn ai_card_model_on_software_vulkan_gives_what_the_processor_gives() {
    const DRIVER: &str = "/usr/lib/x86_64-linux-gnu/GL/vulkan/icd.d/lvp_icd.x86_64.json";
    let Some(c) = ai_ctx("ai_llvmpipe") else { return };
    if !Path::new(DRIVER).is_file() || std::env::var_os("NCNN_VULKAN_DRIVER").is_some() || !Engine::find(&c.t).unwrap().ncnn {
        eprintln!("SKIP ai_llvmpipe: no {DRIVER}, NCNN_VULKAN_DRIVER is set, or the engine has no ncnn");
        return;
    }
    let model = model_file(&c, "blur.onnx", &blurring_model());
    let src = y4m_clip(&c);
    let run = |code: &str, args: &[&str]| {
        let e = Engine::find(&c.t).unwrap();
        let o = synmux_core::tools::engine::engine_command(&e.dir, &e.python)
            .env("VK_DRIVER_FILES", DRIVER)
            .env("VK_ICD_FILENAMES", DRIVER)
            .env_remove("VK_ADD_DRIVER_FILES")
            .args(["-B", "-c", code])
            .arg(filter_file(&c))
            .args(args)
            .stdin(std::fs::File::open(&src).unwrap())
            .output()
            .unwrap();
        (o.status.code().unwrap_or(-1), String::from_utf8_lossy(&o.stdout).into_owned(), String::from_utf8_lossy(&o.stderr).into_owned())
    };
    // the devices first; the exit code 7: not to be used
    let devices = r#"import ctypes, os, sys
try:
    ctypes.CDLL('libvulkan.so.1')
except OSError:
    sys.exit(7)
import vapoursynth as vs
core = vs.core
core.std.LoadPlugin(os.path.join(os.path.dirname(vs.__file__), 'ncnn', 'libvsncnn.so'))
names = []
for n in range(16):
    try:
        name = core.ncnn.DeviceProperties(n)['device_name']
    except vs.Error:
        break
    names.append(name.decode() if isinstance(name, bytes) else name)
print(names)
sys.exit(0 if names and all('llvmpipe' in name for name in names) else 7)
"#;
    let (code, out, err) = run(devices, &[]);
    if code == 7 {
        eprintln!("SKIP ai_llvmpipe: {out}");
        return;
    }
    assert_eq!(code, 0, "{err}");
    eprintln!("ai_llvmpipe devices: {}", out.trim());

    let compare = format!(
        r#"{IMPORT}import threading, numpy, vapoursynth as vs
core = vs.core
core.max_cache_size = 1024  # MB, as main() sets it
f.choose = lambda devices: dict(index=0, type=devices[0]['type'], vendor_id=devices[0]['vendor_id'], device_id=devices[0]['device_id'], half=False)
f.limited = lambda path, w, h, tile, on=None: tile  # or the whole would be cut too
model = sys.argv[2]
assert f.for_card(model)
blank = core.std.BlankClip(width=640, height=384, format=vs.RGBS, length=1)
picture = blank.std.ModifyFrame(blank, f.texture)
def made(tile, on):
    out = f.enlarge(picture, model, False, tile, on=on)[0]
    with out.get_frame(0) as frame:
        return numpy.stack([numpy.asarray(frame[p]) for p in range(3)])
# how much another thread, the watchdog's place, gets to run while the model loads
ticks, stop = [], threading.Event()
def tick():
    while not stop.is_set():
        ticks.append(time.monotonic())
        time.sleep(0.002)
f.vulkan_card()
threading.Thread(target=tick, daemon=True).start()
load = f.on_the_card
def timed(*args):
    start = time.monotonic()
    out = load(*args)
    end = time.monotonic()
    during = sum(start < t < end for t in ticks)
    if not stop.is_set():
        print(f'load {{(end - start) * 1000:.0f}} ms, {{during}} ticks')
        assert during > 1
    return out
f.on_the_card = timed
whole = made(0, 'card')
stop.set()
assert f.card_used
plain = made(0, None)
pieces = made(256, 'card')
print('whole', numpy.abs(whole - plain).max(), 'pieces', numpy.abs(pieces - plain).max(), 'seams', numpy.abs(pieces - whole).max())
assert numpy.abs(whole - plain).max() <= 0.02 and numpy.abs(pieces - plain).max() <= 0.02
"#
    );
    let (code, out, err) = run(&compare, &[model.to_str().unwrap()]);
    eprintln!("ai_llvmpipe: {out}");
    assert_eq!(code, 0, "{out}{err}");

    // the check, with the card patched in; then with each thing that can go wrong there
    const CHOOSE: (&str, &str) = ("for kind in (0, 1):", "for kind in (0, 1, 3):");
    const LOAD: &str = "        return core.ncnn.Model(";
    let check = |patch: Option<(&str, String)>| {
        let mut pairs = vec![(CHOOSE.0.to_string(), CHOOSE.1.to_string())];
        pairs.extend(patch.map(|(old, new)| (old.to_string(), new)));
        let pairs: Vec<String> = pairs.iter().map(|(a, b)| format!("[{a:?}, {b:?}]")).collect();
        let (code, out, err) = run(PATCHED_ALL, &[&format!("[{}]", pairs.join(", ")), &format!("check={}", model.display()), "on=card"]);
        (code, out, err.lines().last().unwrap_or("").to_string())
    };
    let (code, out, said) = check(None);
    assert!(code == 0 && out.starts_with("to-card\non-card\n") && out.lines().last().unwrap().ends_with(" card"), "{code} {out} {said}");
    // a converted model whose answer the card does not give: said after its first picture, so that it is left
    let want = model_file(&c, "blur.check", &[vec![0u8; 3 * 128 * 192 * 4], 1.0f32.to_le_bytes().repeat(3 * 256 * 384)].concat());
    let choose = format!("[[{:?}, {:?}]]", CHOOSE.0, CHOOSE.1);
    let (code, out, err) = run(PATCHED_ALL, &[&choose, &format!("check={}", model.display()), &format!("want={}", want.display()), "on=card"]);
    assert_eq!((code, err.lines().last().unwrap_or("")), (2, "Filters: AI model: The graphics card draws this model wrong"), "{out}");
    assert!(out.starts_with("to-card\non-card\n"), "{out}");
    for failure in ["raise RuntimeError('operator(): inference failed')", "if half: raise RuntimeError('operator(): cmd reset failed')"] {
        let (code, _, said) = check(Some((LOAD, format!("        {failure}\n{LOAD}"))));
        assert_eq!((code, said.as_str()), (4, "Filters: AI model: Not enough free memory for this model"), "{failure}");
    }
    // the watchdog ends the process while the model loads: nothing after it is reached
    const SAME: &str = "core.ncnn.Model(clips, model, device_id=card['index'], num_streams=1, batch_tiles=1, **how)";
    let (code, _, said) = check(Some((LOAD, format!("        globals().update(FLOOR=1 << 62)\n        made = {SAME}\n        print('loaded', file=ERR, flush=True)\n        return made\n{LOAD}"))));
    assert_eq!((code, said.as_str()), (4, "Filters: AI model: Not enough free memory for this model"));
    let (code, out, said) = check(Some((LOAD, format!("        return {SAME}.std.Expr('x 0.5 +')\n{LOAD}"))));
    assert_eq!((code, said.as_str()), (2, "Filters: AI model: The graphics card draws this model wrong"), "{out}");
    assert!(out.starts_with("to-card\non-card\n"), "{out}");
    // a model the card cannot load: the check asks for one without the card
    let (code, out, said) = check(Some((LOAD, format!("        raise RuntimeError('cannot convert')\n{LOAD}"))));
    assert_eq!((code, out.as_str(), said.as_str()), (2, "to-card\ncard-refused\n", "Filters: AI model: The graphics card cannot run this model"));
    // the processor's picture to compare with fails: its own error, not the card's
    const PROCESSOR: &str = "out = core.ort.Model(";
    let (code, _, said) = check(Some((PROCESSOR, format!("raise RuntimeError('broken here')\n        {PROCESSOR}"))));
    assert_eq!((code, said.as_str()), (2, "Filters: AI model: broken here"));
}

#[cfg(any(target_os = "linux", windows))]
fn ov_ctx(name: &str) -> Option<Ctx> {
    let c = ai_ctx(name)?;
    if !Engine::find(&c.t).unwrap().ov {
        eprintln!("SKIP {name}: the filter engine has no OpenVINO (update it in Settings)");
        return None;
    }
    Some(c)
}

#[cfg(any(target_os = "linux", windows))]
#[test]
fn ai_openvino_gives_what_onnx_runtime_gives() {
    let Some(c) = ov_ctx("ai_ov") else { return };
    let model = model_file(&c, "blur.onnx", &blurring_model());
    let code = format!(
        r#"{IMPORT}import numpy, vapoursynth as vs
core = vs.core
core.max_cache_size = 1024  # MB, as main() sets it
blank = core.std.BlankClip(width=640, height=384, format=vs.RGBS, length=1)
picture = blank.std.ModifyFrame(blank, f.texture)
def made(on):
    with f.enlarge(picture, sys.argv[2], False, 256, on=on)[0].get_frame(0) as frame:
        return numpy.stack([numpy.asarray(frame[p]) for p in range(3)])
plain = made('cpu' if sys.platform == 'win32' else None)  # Windows goes to the card without a word
assert not f.ov_used
assert numpy.abs(made('ov') - plain).max() <= 0.02
assert f.ov_used
"#
    );
    let (code, _, said) = python(&c, &code, &[model.to_str().unwrap()], None);
    assert_eq!(code, 0, "{said}");
    let (code, out, err) = filter_py(&c, &y4m_clip(&c), &[format!("check={}", model.display()), "on=ov".into()]);
    assert!(code == 0 && String::from_utf8_lossy(&out).trim().ends_with(" ov"), "{code} {err}");
}

/// SYNMUX_NO_CARD for the test that holds this, which must hold the tests' lock too: let go of before its Ctx.
#[cfg(windows)]
struct NoCard;

#[cfg(windows)]
impl NoCard {
    fn set() -> NoCard {
        std::env::set_var("SYNMUX_NO_CARD", "1");
        NoCard
    }
}

#[cfg(windows)]
impl Drop for NoCard {
    fn drop(&mut self) {
        std::env::remove_var("SYNMUX_NO_CARD");
    }
}

#[cfg(windows)]
#[test]
fn ai_without_a_card_the_model_runs_on_the_processor() {
    let Some(c) = ai_ctx("ai_no_card") else { return };
    let src = filter_clip(&c, "testsrc2=size=320x240:rate=24:duration=1", &[]);
    let pictures = y4m_clip(&c);
    let model = model_file(&c, "x2.onnx", &enlarging(2, 2, 3));
    let check = format!("check={}", model.display());
    let ov = Engine::find(&c.t).unwrap().ov;
    let _without = NoCard::set();
    let (code, _, err) = filter_py(&c, &pictures, std::slice::from_ref(&check));
    assert!(code == 2 && err.trim_end().ends_with("Filters: AI model: No DirectX 12 graphics card"), "{code} {err}");
    for on in if ov { &["cpu", "ov"][..] } else { &["cpu"][..] } {
        let (code, out, err) = filter_py(&c, &pictures, &[check.clone(), format!("on={on}")]);
        assert!(code == 0 && String::from_utf8_lossy(&out).trim().ends_with(&format!(" {on}")), "{on} {code} {err}");
    }
    // the rows, and a script of the user's own that asks for OpenVINO, which gives way where there is none
    let text = format!("clip = ai_model(clip, r'{}', 2, False, 0, matrix, on='ov')\nclip.set_output()\n", model.display());
    let rows = Filters { model: Some(model.clone()), ..Default::default() };
    for (at, (filters, slowly)) in [(rows, true), (own_script(&c, "own.vpy", &text), false)].into_iter().enumerate() {
        let d = c.dir.join(format!("out{at}"));
        let (out, note) = done(run(&c, &job(&c, &src), &filter_opts(&d, filters), &[]));
        let v = video_of(&c, &out);
        assert_eq!((v.width, v.height, frames_of(&c, &out)), (640, 480, 24), "{}", ff_text(&c.t, &out));
        assert_eq!(note.contains("runs on the processor, slowly"), slowly, "{note}");
    }
    // too little memory to load it
    let (code, _, said) = python(&c, PATCHED, &["START = 4 << 30", "START = 1 << 60", &check, "on=cpu"], None);
    assert_eq!((code, said.as_str()), (4, NO_ROOM));
    // another failure of the card is its own: not the line that sends the model to the processor
    let raised = "raise RuntimeError(\"No DirectX 12 graphics card\")\n\n    class Desc";
    let (code, _, said) = python(&c, PATCHED, &[raised, "raise RuntimeError(\"broken card\")\n\n    class Desc", &check], None);
    assert_eq!((code, said.as_str()), (2, "Filters: AI model: broken card"));
}

#[cfg(windows)]
#[test]
fn ai_the_processor_gives_the_cards_picture() {
    let Some(c) = ai_ctx("ai_processor") else { return };
    let model = model_file(&c, "blur.onnx", &blurring_model());
    let on: &[&str] = if Engine::find(&c.t).unwrap().ov { &["cpu", "ov"] } else { &["cpu"] };
    let code = format!(
        r#"{IMPORT}import numpy, vapoursynth as vs
core = vs.core
core.max_cache_size = 1024  # MB, as main() sets it for a model on the processor
blank = core.std.BlankClip(width=640, height=384, format=vs.RGBS, length=1)
picture = blank.std.ModifyFrame(blank, f.texture)
def made(on):
    with f.enlarge(picture, sys.argv[2], False, 256, on=on)[0].get_frame(0) as frame:
        return numpy.stack([numpy.asarray(frame[p]) for p in range(3)])
try:
    want = made(None)
except RuntimeError as e:
    assert 'No DirectX 12 graphics card' in str(e), e
    sys.exit(0)
assert not f.shared
def card(*a):
    raise AssertionError('card() for the processor')
f.card = card
for on in sys.argv[3:]:
    assert numpy.abs(made(on) - want).max() <= 0.02, on
assert f.shared
"#
    );
    let args: Vec<&str> = [model.to_str().unwrap()].iter().chain(on).copied().collect();
    let (code, _, said) = python(&c, &code, &args, None);
    assert_eq!(code, 0, "{said}");
}

#[cfg(windows)]
#[test]
fn ai_the_memory_watchdog_ends_the_process_on_windows() {
    let Some(c) = ai_ctx("ai_watchdog") else { return };
    let code = format!("{IMPORT}f.FLOOR = 1 << 60; f.step = 'AI model'; f.guard(); time.sleep(10)");
    let (code, _, said) = python(&c, &code, &[], None);
    assert_eq!((code, said.as_str()), (4, NO_ROOM));
}

#[cfg(target_os = "linux")]
#[test]
fn ai_openvino_that_fails_gives_way_to_onnx_runtime() {
    const LOAD: &str = "out = core.ov.Model(";
    const MADE: &str = "                            **how)";
    let check = "*' check='*' on=ov'";
    let cases = [
        ("ai_ov_used", check, LOAD, LOAD.to_string()),
        ("ai_ov_raises", check, LOAD, format!("raise RuntimeError(1); {LOAD}")),
        ("ai_ov_wrong", check, MADE, format!("{MADE}.std.Expr(\"x 0.5 +\")")),
        ("ai_ov_aborts", check, LOAD, format!("import resource; resource.setrlimit(resource.RLIMIT_CORE, (0, 0)); os.kill(os.getpid(), 6); {LOAD}")),
        ("ai_ov_memory", "*' fit='*':ov'", NO_START.0, NO_START.1.to_string()),
    ];
    for (name, when, old, new) in cases {
        let Some(mut c) = ov_ctx(name) else { return };
        let src = filter_clip(&c, PREVIEW_CLIP, &[]);
        let log = short_of_memory(&mut c, when, old, &new);
        let d = c.dir.join("out");
        done(run(&c, &job(&c, &src), &filter_opts(&d, x2(&c)), &[]));
        let (tries, filtered) = runs_of(&log);
        assert_eq!(filtered.len(), 1, "{name}: {filtered:?}");
        assert_eq!(filtered[0].contains(":ov"), name == "ai_ov_used", "{name}: {tries:?} {filtered:?}");
        no_temp(&d);
    }
}
