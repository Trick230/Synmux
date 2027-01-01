use std::path::Path;

use synmux_core::batch::scripts;
use synmux_core::tools::engine::Engine;
use synmux_core::media::model::*;
use synmux_core::media::probe;
use synmux_core::convert::run::{read_script, run_job, write_script, Control};

use crate::support::*;

fn script_arg(c: &Ctx, name: &str, text: &str) -> String {
    let p = c.dir.join(name);
    std::fs::write(&p, text).unwrap();
    format!("script={}", p.display())
}

/// Runs a script that must work; the pictures that came out.
fn scripted(c: &Ctx, src: &Path, text: &str, more: &[&str]) -> (String, Vec<Vec<u8>>, String) {
    let mut args = vec![script_arg(c, "s.vpy", text)];
    args.extend(more.iter().map(|a| a.to_string()));
    let (code, out, err) = filter_py(c, src, &args);
    assert_eq!(code, 0, "{text}: {err}");
    let (head, pictures) = y4m(&out);
    let n = pictures.len();
    assert!(err.contains(&format!("\nsynmux_frame={n}\nframe={n}\n")) && err.trim_end().ends_with("progress=end"), "{err}");
    (head, pictures.into_iter().map(<[u8]>::to_vec).collect(), err)
}

#[test]
fn a_script_cannot_reach_the_pictures() {
    let Some(c) = filter_ctx("filter_script_pipes") else { return };
    let src = y4m_clip(&c);
    let (code, plain, err) = filter_py(&c, &src, &[]);
    assert_eq!(code, 0, "{err}");
    let folder = c.dir.join("my scripts \u{e1}\u{e7}");
    std::fs::create_dir_all(&folder).unwrap();
    std::fs::write(folder.join("sibling_of_mine.py"), "VALUE = 7\n").unwrap();
    let text = r#"import io, os, subprocess, sys
from sibling_of_mine import VALUE
assert VALUE == 7 and __name__ == "__vapoursynth__" and full_height == 240 and par == 1 and not gpu
assert os.path.samefile(os.getcwd(), os.path.dirname(__file__))
subprocess.run([sys.executable, "-c", "import sys; sys.stdin.buffer.read(); print('child')"], check=True)
os.system("echo shell")
print("frame=12")
sys.__stdout__.write("original stdout")
print("no newline", end="")
sys.stderr = io.StringIO()
clip.set_output()
"#;
    // the BOM some editors write
    let script = script_arg(&c, "my scripts \u{e1}\u{e7}/na\u{ef}ve one.vpy", &format!("\u{feff}{text}"));
    let (code, out, err) = filter_py(&c, &src, &[script]);
    assert_eq!(code, 0, "{err}");
    assert!(out == plain, "the pictures changed");
    for line in ["child", "shell", "frame=12", "synmux_frame=30"] {
        assert!(err.lines().any(|l| l == line), "{line}: {err}");
    }
    // text without a newline does not swallow the line that says why
    let script = script_arg(&c, "s.vpy", "print('no newline', end='')\nraise ValueError('boom')\n");
    let (code, out, err) = filter_py(&c, &src, &[script]);
    assert_eq!((code, out.len()), (2, 0), "{err}");
    assert_eq!(err.trim_end().lines().last(), Some("Filters: script: line 2: boom"), "{err}");
}

#[test]
fn a_script_ends_at_the_right_picture() {
    let Some(c) = filter_ctx("filter_script_end") else { return };
    let src = y4m_clip(&c);
    let (_, all, _) = scripted(&c, &src, "clip.set_output()", &[]);
    assert_eq!(all.len(), 30);
    let blank = "clip = core.std.BlankClip(clip)";
    assert_eq!(scripted(&c, &src, blank, &[]).1.len(), 30);
    let still = "clip = core.std.Loop(clip[12], 0)[:clip.num_frames]";
    let (_, got, _) = scripted(&c, &src, still, &[]);
    assert!(got.len() == 30 && got.iter().all(|p| *p == all[12]));
    let ivtc = "low = clip.resize.Point(format=vs.YUV420P8)\nclip = core.vivtc.VDecimate(core.vivtc.VFM(low, order=1))";
    let (head, got, _) = scripted(&c, &src, ivtc, &[]);
    assert!(got.len() == 24 && head.contains("F24000:1001"), "{head}");
    let four = "clip = clip.std.SelectEvery(5, [0, 1, 2, 3])";
    assert_eq!(scripted(&c, &src, four, &[]).1.len(), 24);
    let half = format!("{four}\nclip = clip.std.SelectEvery(2, 0)");
    assert_eq!(scripted(&c, &src, &half, &[]).1.len(), 12);

    // the input's first picture is number 10
    assert!(scripted(&c, &src, "clip.set_output()", &["start=10"]).1 == all);
    for (n, at) in [(12, 2), (3, 0)] {
        let still = format!("clip = core.std.Loop(clip[{n}], 0)[:clip.num_frames]");
        assert!(scripted(&c, &src, &still, &["start=10"]).1[0] == all[at], "picture {n}");
    }
    let (_, got, _) = scripted(&c, &src, "clip = clip.std.SelectEvery(2, 0)", &["start=10"]);
    assert!(got == all.iter().step_by(2).cloned().collect::<Vec<_>>());
}

#[test]
fn a_script_that_cannot_be_used_says_why() {
    let Some(c) = filter_ctx("filter_script_refused") else { return };
    let src = y4m_clip(&c);
    let cases = [
        ("x = 1", "The script sets no output"),
        ("par = 8//9\nclip.set_output()", "The script's par is not a pixel aspect"),
        ("clip = 1", "The script gives no video"),
        ("clip = clip.std.Trim(0, 100)", "The script changes the duration"),
        ("clip = clip.std.SetFrameProps(_Matrix=1)", "The script changes the colours (matrix 6 to 1); Synmux would label the video wrong"),
        ("clip = clip.resize.Point(format=vs.RGB24, matrix_in=6)", "The script's video is not YUV"),
        ("clip = clip.resize.Point(format=vs.YUV444P16).std.Crop(1, 0)", "The script's video has an odd size (319x240)"),
        ("clip = clip.std.Crop(0, 260)", "The script's video is under 64x64 (60x240)"),
        ("clip.set_output(alpha=clip.std.ShufflePlanes(0, vs.GRAY))", "The script's video has alpha"),
        ("import sys\nsys.exit(0)", "line 2: SystemExit 0"),
        ("raise KeyboardInterrupt", "line 1: KeyboardInterrupt"),
        ("x = 1\ny = (", "line 2: '(' was never closed"),
        ("def f():\n    core.std.Crop(clip, 500)\nf()", "line 2: "),
    ];
    for (text, why) in cases {
        let script = script_arg(&c, "s.vpy", text);
        let (code, out, err) = filter_py(&c, &src, &[script]);
        let last = err.trim_end().lines().last().unwrap_or_default();
        assert!(code == 2 && out.is_empty() && last.starts_with(&format!("Filters: script: {why}")), "{text}: {code} {err}");
    }
    // raised while a picture is made: the traceback's last line says why
    let text = "def f(n, f):\n    raise ValueError('boom')\nclip = core.std.ModifyFrame(clip, clip, f)\nclip.set_output()\n";
    let (code, _, err) = filter_py(&c, &src, &[script_arg(&c, "s.vpy", text)]);
    assert_eq!((code, err.trim_end().lines().last()), (2, Some("Filters: filters: ValueError: boom")), "{err}");
    // a script that leaves on its own gives nothing, which the app refuses
    let (code, out, _) = filter_py(&c, &src, &[script_arg(&c, "s.vpy", "import os\nos._exit(0)")]);
    assert_eq!((code, out.len()), (0, 0));
    // a picture header that is something else
    let bad = c.dir.join("bad.y4m");
    std::fs::write(&bad, b"YUV4MPEG2 W64 H64 F25:1\nnoise\n").unwrap();
    let (code, _, err) = filter_py(&c, &bad, &[]);
    assert!(code == 3 && err.contains("Filters: filters: what arrived is not a picture"), "{code} {err}");
}

#[test]
fn a_script_and_its_probe_agree_on_shape_and_aspect() {
    let Some(c) = filter_ctx("filter_script_probe") else { return };
    let src = y4m_clip(&c);
    let smaller = "clip = clip.resize.Point(160, 120)";
    let cases = [
        ("clip.set_output()", "16:15", "320x240@30000:1001 par=16:15"),
        ("from fractions import Fraction\npar = Fraction(8, 9)", "16:15", "320x240@30000:1001 par=8:9"),
        (smaller, "16:15", "160x120@30000:1001 par=1:1 assumed"),
        ("clip = clip.std.SelectEvery(2, 0)", "0:0", "320x240@15000:1001 par=1:1"),
    ];
    for (text, par, want) in cases {
        let text = if text.starts_with("from") { format!("{text}\nclip.set_output()") } else { text.to_string() };
        let par = format!("par={par}");
        let (head, _, _) = scripted(&c, &src, &text, &[&par]);
        let script = script_arg(&c, "s.vpy", &text);
        let (code, out, err) = filter_py(&c, &src, &["probe=320x240@30000:1001:8".into(), par, script]);
        assert_eq!((code, String::from_utf8_lossy(&out).into_owned()), (0, format!("{want}\n")), "{text}: {err}");
        let of = |t: &str| head.split(' ').find_map(|p| p.strip_prefix(t)).unwrap().to_string();
        assert_eq!(format!("{}x{}@{} par={}", of("W"), of("H"), of("F"), of("A")), want.trim_end_matches(" assumed"), "{text}");
    }
}

#[test]
fn a_written_script_gives_what_the_rows_give() {
    let Some(c) = filter_ctx("filter_script_written") else { return };
    let src = y4m_clip(&c);
    let rows: Vec<String> = [
        "deblock=32", "denoise=dfttest", "denoise_strength=20", "dehalo=70", "aa=nnedi3", "aa_strength=60", "kernel=soft", "sharpen=10", "deband=f3k",
        "deband_strength=48", "grain=10", "par=16:15",
    ]
    .map(String::from)
    .to_vec();
    let file = c.dir.join("written.vpy");
    let mut args = rows.clone();
    args.extend(["height=180".to_string(), format!("write={}", file.display())]);
    let (code, out, err) = filter_py(&c, &src, &args);
    assert_eq!((code, out.len()), (0, 0), "{err}");
    let mut args = rows.clone();
    args.push("size=256x180".into());
    let (code, by_rows, err) = filter_py(&c, &src, &args);
    assert_eq!(code, 0, "{err}");
    // Deblock is not part of the written script: it runs before it, as with the rows
    let (code, by_script, err) = filter_py(&c, &src, &[format!("script={}", file.display()), "par=16:15".into(), "deblock=32".into()]);
    assert_eq!(code, 0, "{err}");
    assert!(y4m(&by_rows).0.starts_with("YUV4MPEG2 W256 H180 "));
    assert!(by_rows == by_script, "the written script differs from the rows");
}

#[test]
fn degrain_deblock_and_sharpen_filter_the_picture() {
    let Some(c) = filter_ctx("filter_degrain_deblock_sharpen") else { return };
    let src = y4m_clip(&c);
    let (code, plain, err) = filter_py(&c, &src, &[]);
    assert_eq!(code, 0, "{err}");
    let cards: &[&str] = if Engine::find(&c.t).unwrap().gpu { &["gpu=0", "gpu=1"] } else { &["gpu=0"] };
    let every = [
        "deint=qtgmc", "crop=2,2,2,2", "deblock=32", "denoise=degrain", "denoise_strength=400", "dehalo=70", "aa=nnedi3",
        "aa_strength=60", "size=256x180", "kernel=soft", "sharpen=10", "deband=f3k", "deband_strength=48", "grain=10",
    ];
    let cases: [(&[&str], &str); 4] = [
        (&["sharpen=10"], "W320 H240 "),
        (&["denoise=degrain", "denoise_strength=400"], "W320 H240 "),
        (&["deblock=32"], "W320 H240 "),
        (&every, "W256 H180 "),
    ];
    for card in cards {
        for (rows, size) in cases {
            let args: Vec<String> = rows.iter().chain([card]).map(|a| a.to_string()).collect();
            let (code, out, err) = filter_py(&c, &src, &args);
            assert_eq!(code, 0, "{args:?}: {err}");
            let (head, pictures) = y4m(&out);
            assert!(head.contains(size) && pictures.len() == 30, "{args:?}: {head}, {} pictures", pictures.len());
            assert!(out != plain, "{args:?} changed nothing");
        }
    }
}

#[test]
fn deblock_runs_before_the_crop() {
    let Some(c) = filter_ctx("filter_deblock_crop") else { return };
    // MPEG-2 at its lowest quality, every picture on its own: hard 8x8 edges
    let coded = c.dir.join("blocks.m2v");
    ff(&c.t, &[&"-f", &"lavfi", &"-i", &"testsrc2=size=320x240:rate=30000/1001:duration=1", &"-c:v", &"mpeg2video", &"-q:v", &"31", &"-g", &"1", &coded]);
    let src = c.dir.join("blocks.y4m");
    ff(&c.t, &[&"-i", &coded, &"-pix_fmt", &"yuv420p", &"-f", &"yuv4mpegpipe", &src]);
    let run = |args: &[&str]| {
        let args: Vec<String> = args.iter().map(|a| a.to_string()).collect();
        let (code, out, err) = filter_py(&c, &src, &args);
        assert_eq!(code, 0, "{args:?}: {err}");
        out
    };
    let (plain, whole, cut) = (run(&[]), run(&["deblock=32"]), run(&["deblock=32", "crop=4,4,4,4"]));
    assert!(whole != plain, "deblock changed nothing");
    let ((_, whole), (head, cut)) = (y4m(&whole), y4m(&cut));
    assert!(head.contains("W312 H232 "), "{head}");
    assert_eq!((whole.len(), cut.len()), (30, 30));
    let mut worst = 0;
    for (a, b) in whole.iter().zip(&cut) {
        // each plane: where it starts in both pictures, its width and height, the cropped ones and the margin
        let (mut from, mut to) = ("FRAME\n".len(), "FRAME\n".len());
        for (w, h, cw, ch, m) in [(320, 240, 312, 232, 4), (160, 120, 156, 116, 2), (160, 120, 156, 116, 2)] {
            for y in 0..ch {
                for x in 0..cw {
                    worst = worst.max(a[from + (y + m) * w + x + m].abs_diff(b[to + y * cw + x]));
                }
            }
            (from, to) = (from + w * h, to + cw * ch);
        }
    }
    assert!(worst <= 2, "the cropped picture differs by {worst}");
}

#[test]
fn vulkan_gives_about_the_processors_picture_and_gives_way_to_it() {
    let Some(c) = filter_ctx("filter_vulkan") else { return };
    let packages = Engine::find(&c.t).unwrap().vspipe.ancestors().nth(2).unwrap().to_path_buf();
    let plugin = std::fs::read_dir(packages).unwrap().flatten().any(|e| e.file_name().to_string_lossy().starts_with("vapoursynth_bm3dvk2-"));
    if !plugin || (cfg!(windows) && !Path::new(r"C:\Windows\System32\vulkan-1.dll").is_file()) {
        eprintln!("SKIP filter_vulkan: no Vulkan, or an engine without its BM3D");
        return;
    }
    let src = y4m_clip(&c);
    for rows in [&["denoise=bm3d", "denoise_strength=20", "aa=nnedi3", "aa_strength=60"][..], &["deint=qtgmc", "field=tff"]] {
        let cpu: Vec<String> = rows.iter().map(|r| r.to_string()).collect();
        let mut vulkan = cpu.clone();
        vulkan.push("vulkan=bm3d,nnedi3,qtgmc".into());
        let (code, by_cpu, err) = filter_py(&c, &src, &cpu);
        assert_eq!(code, 0, "{err}");
        // on Linux the tests hide the card (NO_CARD)
        if cfg!(windows) {
            let (code, by_vulkan, err) = filter_py(&c, &src, &vulkan);
            assert_eq!(code, 0, "{err}");
            assert!(!err.contains("Vulkan failed"), "{err}");
            let (a, b) = (y4m(&by_cpu).1, y4m(&by_vulkan).1);
            assert_eq!((a.len(), b.len()), (30, 30));
            for (x, y) in a.iter().zip(&b) {
                let sum: u64 = x.iter().zip(y.iter()).map(|(p, q)| u64::from(p.abs_diff(*q))).sum();
                assert!(sum < 2 * x.len() as u64, "mean difference {}", sum as f64 / x.len() as f64);
            }
        }
        // a machine whose loader finds no Vulkan driver
        let e = Engine::find(&c.t).unwrap();
        let none = c.dir.join("none.json");
        let o = synmux_core::tools::engine::engine_command(&e.dir, &e.python)
            .arg(filter_file(&c))
            .args(&vulkan)
            .env("VK_DRIVER_FILES", &none)
            .env("VK_ICD_FILENAMES", &none)
            .stdin(std::fs::File::open(&src).unwrap())
            .output()
            .unwrap();
        let err = String::from_utf8_lossy(&o.stderr);
        assert_eq!(o.status.code(), Some(0), "{err}");
        assert!(err.contains("Vulkan failed"), "{err}");
        assert!(o.stdout == by_cpu, "the processor's picture was expected");
        if rows[0] == "deint=qtgmc" {
            // a usable NVIDIA GPU alone does not take it to Vulkan, which may be missing there
            let (code, by_gpu, err) = filter_py(&c, &src, &[&cpu[..], &["gpu=1".to_string()]].concat());
            assert_eq!(code, 0, "{err}");
            assert!(cfg!(windows) || by_gpu == by_cpu, "the processor's picture was expected");
        }
    }
}

#[test]
fn with_cuda_vulkan_gives_about_its_picture_and_gives_way_to_it() {
    let Some(c) = filter_ctx("filter_vulkan_cuda") else { return };
    let e = Engine::find(&c.t).unwrap();
    let packages = e.vspipe.ancestors().nth(2).unwrap();
    let plugin = std::fs::read_dir(packages).unwrap().flatten().any(|e| e.file_name().to_string_lossy().starts_with("vapoursynth_bm3dvk2-"));
    if !e.gpu || !plugin {
        eprintln!("SKIP filter_vulkan_cuda: no usable NVIDIA GPU, or an engine without its Vulkan BM3D");
        return;
    }
    let src = y4m_clip(&c);
    let run = |args: &[&str]| {
        let args: Vec<String> = args.iter().map(|a| a.to_string()).collect();
        let (code, out, err) = filter_py(&c, &src, &args);
        assert_eq!(code, 0, "{args:?}: {err}");
        assert!(!err.contains("Vulkan failed"), "{err}");
        out
    };
    let rows = ["gpu=1", "vulkan=bm3d", "denoise=bm3d", "denoise_strength=20"];
    let (by_cuda, by_vulkan) = (run(&["gpu=1", "denoise=bm3d", "denoise_strength=20"]), run(&rows));
    let (a, b) = (y4m(&by_cuda).1, y4m(&by_vulkan).1);
    assert_eq!((a.len(), b.len()), (30, 30));
    for (x, y) in a.iter().zip(&b) {
        let sum: u64 = x.iter().zip(y.iter()).map(|(p, q)| u64::from(p.abs_diff(*q))).sum();
        assert!(sum < 2 * x.len() as u64, "mean difference {}", sum as f64 / x.len() as f64);
    }
    // a machine whose loader finds no Vulkan driver
    let none = c.dir.join("none.json");
    let o = synmux_core::tools::engine::engine_command(&e.dir, &e.python)
        .arg(filter_file(&c))
        .args(rows)
        .env("VK_DRIVER_FILES", &none)
        .env("VK_ICD_FILENAMES", &none)
        .stdin(std::fs::File::open(&src).unwrap())
        .output()
        .unwrap();
    let err = String::from_utf8_lossy(&o.stderr);
    assert_eq!(o.status.code(), Some(0), "{err}");
    assert!(err.contains("Vulkan failed, using CUDA"), "{err}");
    // two runs with CUDA differ by one step here and there
    let c = y4m(&o.stdout).1;
    assert_eq!(c.len(), 30);
    let worst = a.iter().zip(&c).flat_map(|(x, y)| x.iter().zip(y.iter())).map(|(p, q)| p.abs_diff(*q)).max();
    assert!(worst <= Some(1), "CUDA's picture was expected: {worst:?}");

    let dfttest = ["denoise=dfttest", "denoise_strength=20"];
    let by_cpu = run(&[&["gpu=0"][..], &dfttest].concat());
    assert!(run(&[&["gpu=1", "cpu=dfttest"][..], &dfttest].concat()) == by_cpu, "the processor's picture was expected");
}

/// A script line that starts a child which outlives it; `dir` names it for `processes_naming`.
fn sleeper(dir: &str, more: &str) -> String {
    format!("import pathlib, subprocess, sys, time\nsubprocess.Popen([sys.executable, '-c', 'import time; time.sleep(60)  # {dir}'], stdout=subprocess.DEVNULL{more})\n")
}

#[test]
fn a_script_does_a_whole_batch() {
    let Some(c) = filter_ctx("filter_script_batch") else { return };
    let one = make(&c, "one.mkv", &Spec::default());
    let two = make(&c, "two.mkv", &Spec::default());
    let long = make(&c, "long.mkv", &Spec { frames: 360, subs: false, chapters: false, ..Default::default() });
    let d = c.dir.join("out");
    let mut o = filter_opts(&d, own_script(&c, "half.vpy", "clip = clip.std.SelectEvery(2, 0)\nclip.set_output()\n"));
    for src in [&one, &two] {
        let (out, _) = done(run(&c, &job(&c, src), &o, &[]));
        assert_eq!((video_of(&c, &out).fps, frames_of(&c, &out)), (Some((12000, 1001)), frames_of(&c, src) / 2));
        assert_eq!(kinds(&probe::probe(&c.t, &out).unwrap()), kinds(&job(&c, src).media));
        assert_eq!(job(&c, &out).media.chapters, 2);
        // an edit during the batch changes nothing
        std::fs::write(o.filters.script.as_ref().unwrap(), "raise ValueError('edited')\n").unwrap();
    }
    // the quality samples are filtered by it too
    o.auto_quality = true;
    let (out, note) = done(run(&c, &job(&c, &long), &o, &[]));
    assert!(note.contains("Auto quality: CRF "), "{note}");
    assert_eq!(frames_of(&c, &out), 180);
    no_temp(&d);
}

#[test]
fn a_stored_copy_runs_as_its_original_does() {
    let Some(c) = filter_ctx("filter_script_copy") else { return };
    let src = make(&c, "one.mkv", &Spec::default());
    let folder = c.dir.join("mine");
    std::fs::create_dir_all(&folder).unwrap();
    std::fs::write(folder.join("sibling_of_mine.py"), "EVERY = 2\n").unwrap();
    let text = "from sibling_of_mine import EVERY\nclip = clip.std.SelectEvery(EVERY, 0)\nclip.set_output()\n";
    let original = folder.join("s.vpy");
    std::fs::write(&original, text).unwrap();
    // the copy's folder has no sibling: it runs under the original's name
    let copy = scripts::store(&c.dir.join("scripts"), text, Some(&original)).unwrap();
    let [was, is] = [original, copy].map(|script| {
        let filters = Filters { script_text: Some(read_script(&script).unwrap()), script: Some(script), ..Default::default() };
        let o = filter_opts(&c.dir.join(if filters.script == Some(folder.join("s.vpy")) { "a" } else { "b" }), filters);
        let (out, _) = done(run(&c, &job(&c, &src), &o, &[]));
        let md5 = std::process::Command::new(&c.t.ffmpeg).args(["-v", "error", "-i"]).arg(&out).args(["-map", "0:v:0", "-f", "framemd5", "-"]).output().unwrap();
        assert!(md5.status.success() && !md5.stdout.is_empty());
        md5.stdout
    });
    assert!(was == is, "the copy's pictures differ from the original's");
}

#[test]
fn a_script_that_fails_a_job_leaves_nothing() {
    let Some(c) = filter_ctx("filter_script_fails") else { return };
    let src = filter_clip(&c, "testsrc2=size=320x180:rate=24:duration=2", &[]);
    let d = c.dir.join("out");
    let j = job(&c, &src);
    let why = |f: Filters| {
        let e = failed(run(&c, &j, &filter_opts(&d, f), &[]));
        no_temp(&d);
        assert!(!d.exists() || std::fs::read_dir(&d).unwrap().next().is_none(), "something was left in the output folder");
        e
    };
    let written = c.dir.join("rows.vpy");
    write_script(&c.t, &Filters { grain: true, grain_strength: 5, height: 90, ..Default::default() }, &written).unwrap();
    assert!(std::fs::read_to_string(&written).unwrap().contains("set_output"));
    let e = write_script(&c.t, &Filters::default(), &c.dir.join("no").join("rows.vpy")).unwrap_err();
    assert!(e.starts_with("Filters: ") && !e.contains('\n'), "{e}");
    let gone = c.dir.join("gone.vpy");
    assert_eq!(read_script(&gone).err().unwrap(), "The script is gone: gone.vpy");
    assert_eq!(why(Filters { script: Some(gone), ..Default::default() }), "The script is gone: gone.vpy");
    let e = why(own_script(&c, "s.vpy", "raise ValueError('boom')\n"));
    assert_eq!(e, "Filters: script: line 1: boom");
    let e = why(own_script(&c, "s.vpy", "import os\nos._exit(0)\n"));
    assert_eq!(e, "Filters: script: it ended without an answer");
    let midway = "import os\ndef f(n, f):\n    if n == 10:\n        os._exit(0)\n    return f\nclip = core.std.ModifyFrame(clip, clip, f)\nclip.set_output()\n";
    let e = why(own_script(&c, "s.vpy", midway));
    assert!(e.starts_with("The filters lost pictures"), "{e}");
}

#[test]
fn a_child_a_script_leaves_behind_does_not_hang_the_job() {
    let Some(c) = filter_ctx("filter_script_leftover") else { return };
    let src = filter_clip(&c, "testsrc2=size=320x180:rate=24:duration=2", &[]);
    let d = c.dir.join("out");
    let dir = c.dir.file_name().unwrap().to_string_lossy().into_owned();
    // it holds the script's standard error open
    let text = sleeper(&dir, ", stderr=2") + "clip.set_output()\n";
    let start = std::time::Instant::now();
    // the queue's control stays: what the script left goes with its job
    let ctl = Control::new();
    let o = filter_opts(&d, own_script(&c, "s.vpy", &text));
    let (out, _) = done(run_job(&c.t, &job(&c, &src), &o, &[], &ctl, &mut |_, _, _| {}));
    assert!(start.elapsed().as_secs() < 45, "{:?}", start.elapsed());
    assert_eq!(frames_of(&c, &out), 48);
    assert_eq!(processes_naming(&dir), "");
    no_temp(&d);
}

#[test]
fn cancel_in_a_sleeping_script_ends_its_children() {
    let Some(c) = filter_ctx("filter_script_cancel") else { return };
    let src = filter_clip(&c, "testsrc2=size=320x180:rate=24:duration=2", &[]);
    let d = c.dir.join("out");
    let j = job(&c, &src);
    let dir = c.dir.file_name().unwrap().to_string_lossy().into_owned();
    let flag = c.dir.join("asleep");
    let nap = format!("pathlib.Path(r'{}').touch()\n    time.sleep(60)", flag.display());
    // asleep while it is probed, then while its pictures are made
    let probed = sleeper(&dir, "") + &nap.replace("\n    ", "\n") + "\n";
    let running = sleeper(&dir, "") + &format!("def f(n, f):\n  if n == 10:\n    {nap}\n  return f\nclip = core.std.ModifyFrame(clip, clip, f)\nclip.set_output()\n");
    for text in [probed, running] {
        let _ = std::fs::remove_file(&flag);
        let o = filter_opts(&d, own_script(&c, "s.vpy", &text));
        let ctl = Control::new();
        let (c2, t, j2) = (ctl.clone(), c.t.clone(), j.clone());
        let h = std::thread::spawn(move || run_job(&t, &j2, &o, &[], &c2, &mut |_, _, _| {}));
        let start = std::time::Instant::now();
        while !flag.exists() && !h.is_finished() {
            assert!(start.elapsed().as_secs() < 60, "the script never slept");
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        assert!(processes_naming(&dir).contains("python.exe"), "the script is not running");
        ctl.cancel();
        let st = h.join().unwrap();
        assert!(matches!(st, State::Cancelled), "{st:?}");
        drop(ctl);
        assert_eq!(processes_naming(&dir), "");
        no_temp(&d);
    }
}

#[test]
fn a_preview_follows_a_script_that_changes_the_rate() {
    let Some(c) = filter_ctx("preview_script") else { return };
    let src = filter_clip(&c, &format!("{PREVIEW_CLIP},noise=alls=4:allf=t"), &[]);
    let pictures = |f: &Filters, frame: u64| {
        let s = shown(&c, &request(&c, &src, f.clone(), frame));
        (s.before.unwrap().bgra, s.after.bgra)
    };
    let half = own_script(&c, "half.vpy", "clip = clip.std.SelectEvery(2, 0)\nclip.set_output()\n");
    let (at20, after) = pictures(&half, 20);
    assert!(at20 == after, "not the picture asked for");
    // the picture in between was dropped: the one before it is shown
    assert!(pictures(&half, 21).1 == at20);
    // the script counts the source's pictures, wherever the preview starts reading
    let still = own_script(&c, "still.vpy", "clip = core.std.Loop(clip[12], 0)[:clip.num_frames]\nclip.set_output()\n");
    assert!(pictures(&still, 16).1 == pictures(&half, 12).0, "not picture 12");
}

#[test]
fn a_preview_of_a_rate_change_starts_anywhere() {
    let Some(c) = filter_ctx("preview_script_rate") else { return };
    let src = filter_clip(&c, "testsrc2=size=320x180:rate=24000/1001:duration=5,noise=alls=4:allf=t", &[]);
    let text = "src = clip
blank = core.std.BlankClip(src, length=src.num_frames * 1001 // 400, fpsnum=60, fpsden=1)
clip = core.std.FrameEval(blank, lambda n: core.std.Loop(src[n * 400 // 1001], 0))
clip.set_output()
";
    let sixty = own_script(&c, "sixty.vpy", text);
    for frame in [100, 102, 104] {
        let got = shown(&c, &request(&c, &src, sixty.clone(), frame)).after.bgra;
        // the script's picture at that time, and the source's it repeats
        let at = frame * 1001 / 400 * 400 / 1001;
        let want = shown(&c, &request(&c, &src, Filters::default(), at)).after.bgra;
        assert!(got == want, "picture {frame} is not the source's {at}");
    }
}
