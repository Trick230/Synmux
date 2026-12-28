use std::path::{Path, PathBuf};
use std::process::Command;

use synmux_core::tools::engine::Engine;
use synmux_core::media::model::*;
use synmux_core::media::probe;
use synmux_core::convert::run::Control;
#[cfg(windows)]
use synmux_core::media::script::Host;
#[cfg(windows)]
use synmux_core::tools::Tools;

use crate::support::*;

struct Scripts {
    #[cfg(windows)]
    _link: Link, // dropped before the lock is
    c: Ctx,
}

/// Elsewhere nothing is put beside anything, and BestSource is the engine's.
#[cfg(not(windows))]
fn script_ctx(name: &str) -> Option<Scripts> {
    let c = ctx(name, &["x264"])?;
    if Engine::find(&c.t).is_none() || !c.t.avisynth.is_file() {
        eprintln!("SKIP {name}: the filter engine or AviSynth+ is not installed");
        return None;
    }
    Some(Scripts { c })
}

/// A context whose tools are a folder of its own: an ffmpeg that opens scripts, AviSynth, BestSource and the engine.
#[cfg(windows)]
fn script_ctx(name: &str) -> Option<Scripts> {
    let mut c = ctx(name, &["x264"])?;
    let filters = c.t.dir().join("filters");
    // the two DLLs are the installed ones, or put into build/test/script-tools by hand
    let dir = root().join("build").join("test").join("script-tools");
    let mut t = Tools::at(&dir);
    let there = |from: &Path, to: &Path| from.is_file() || to.is_file();
    if Engine::find(&c.t).is_none() || !there(&c.t.avisynth, &t.avisynth) || !there(&c.t.bestsource, &t.bestsource) {
        eprintln!("SKIP {name}: the filter engine, AviSynth+ or BestSource is not installed");
        return None;
    }
    for (from, to) in [(&c.t.ffmpeg, &t.ffmpeg), (&c.t.avisynth, &t.avisynth), (&c.t.bestsource, &t.bestsource)] {
        if !to.is_file() {
            std::fs::create_dir_all(to.parent().unwrap()).unwrap();
            std::fs::copy(from, to).unwrap();
        }
    }
    let demuxers = Command::new(&t.ffmpeg).args(["-hide_banner", "-demuxers"]).output().unwrap();
    let demuxers = String::from_utf8_lossy(&demuxers.stdout).into_owned();
    if !demuxers.contains("avisynth") {
        eprintln!("SKIP {name}: this ffmpeg does not open scripts");
        return None;
    }
    let link = Link(dir.join("filters"));
    let _ = std::fs::remove_dir(&link.0);
    let made = Command::new("cmd").args(["/c", "mklink", "/J"]).arg(&link.0).arg(&filters).output().unwrap();
    assert!(made.status.success(), "mklink: {}", String::from_utf8_lossy(&made.stderr));
    t.mkvmerge = c.t.mkvmerge.clone();
    t.mkvextract = c.t.mkvextract.clone();
    t.x264 = c.t.x264.clone();
    t.opusenc = c.t.opusenc.clone();
    c.t = t;
    Some(Scripts { _link: link, c })
}

const SCRIPT_CLIP: &str = "testsrc2=size=320x180:rate=24000/1001:duration=2";

fn put(dir: &Path, name: &str, text: &str) -> PathBuf {
    std::fs::create_dir_all(dir).unwrap();
    let p = dir.join(name);
    std::fs::write(&p, text).unwrap();
    p
}

fn lossless(out: &Path) -> Options {
    let mut o = opts(VideoCodec::X264, false, AudioCodec::Copy, Container::Mkv, out);
    o.vo_mut().extra = "--qp 0".into();
    o
}

fn converted_pictures(c: &Ctx, src: &Path, out: &str) -> Vec<String> {
    let (file, note) = done(run(c, &job(c, src), &lossless(&c.dir.join(out)), &[]));
    assert_eq!(note, "", "{}", src.display());
    no_temp(&c.dir.join(out));
    pictures(c, &file)
}

fn listing(dir: &Path) -> Vec<String> {
    let mut v: Vec<String> = std::fs::read_dir(dir).map(|d| d.filter_map(|e| e.ok()).map(|e| e.file_name().to_string_lossy().into_owned()).collect()).unwrap_or_default();
    v.sort();
    v
}

fn no_host(c: &Ctx) {
    assert_eq!(listing(&c.t.dir().join("scripts")), Vec::<String>::new(), "a script folder is left");
}

#[cfg(not(windows))]
fn running_of(filter: &str) -> usize {
    match filter.strip_prefix("PID eq ") {
        // a dead one that nobody waited for is not running
        Some(id) => {
            let o = Command::new("ps").args(["-o", "stat=", "-p", id]).output().unwrap();
            usize::from(!o.stdout.trim_ascii().is_empty() && !o.stdout.trim_ascii().starts_with(b"Z"))
        }
        None => ids_naming("").iter().filter(|(_, name)| filter.ends_with(name.as_str())).count(),
    }
}

#[cfg(windows)]
fn running_of(filter: &str) -> usize {
    let o = Command::new("tasklist").args(["/FI", filter, "/NH"]).output().unwrap();
    String::from_utf8_lossy(&o.stdout).lines().filter(|l| l.contains(".exe") || l.contains(".EXE")).count()
}

const VPY: &str = "import vapoursynth as vs\nvs.core.bs.VideoSource(\"src.mkv\", cachemode=0).set_output()\n";
const AVS: &str = "BSVideoSource(\"src.mkv\", cachemode=0)\n";

#[test]
fn a_script_gives_the_pictures_of_the_clip_it_reads() {
    let Some(s) = script_ctx("script_same") else { return };
    let c = &s.c;
    let src = filter_clip(c, SCRIPT_CLIP, &[]);
    let noisy = "import os, vapoursynth as vs\nprint(\"NOISE\")\nos.write(2, b\"Error: noise\\n\")\nvs.core.bs.VideoSource(\"src.mkv\", cachemode=0).set_output()\n";
    let vpy = put(&c.dir, "one.vpy", noisy);
    let avs = put(&c.dir, "two.avs", AVS);
    let direct = converted_pictures(c, &src, "direct");
    assert_eq!(direct.len(), 48);
    assert_eq!(converted_pictures(c, &vpy, "vpy"), direct);
    assert_eq!(converted_pictures(c, &avs, "avs"), direct);
    no_host(c);
}

#[test]
fn a_script_works_in_its_own_folder_and_leaves_nothing_there() {
    let Some(s) = script_ctx("script_folder") else { return };
    let c = &s.c;
    let src = filter_clip(c, "testsrc2=size=320x140:rate=24000/1001:duration=2,pad=320:180:0:20", &[]);
    let dir = c.dir.join("my scripts ç");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::copy(&src, dir.join("src.mkv")).unwrap();
    put(&dir, "helper.py", "import vapoursynth as vs\ndef load():\n    return vs.core.bs.VideoSource(\"src.mkv\", cachemode=0)\n");
    let vpy = put(&dir, "uses helper.vpy", "import sys\nsys.dont_write_bytecode = True\nimport helper\nhelper.load().set_output()\n");
    let other = c.dir.join("elsewhere");
    std::fs::create_dir_all(&other).unwrap();
    let avs = put(&dir, "moves ç.avs", &format!("v = {}SetWorkingDir(\"{}\")\nreturn v\n", AVS, other.to_string_lossy().replace('\\', "/")));
    let before = listing(&dir);
    let direct = converted_pictures(c, &src, "direct");
    assert_eq!(converted_pictures(c, &vpy, "vpy"), direct);
    assert_eq!(converted_pictures(c, &avs, "avs"), direct);
    let cropped = Filters { crop: Crop::Auto, ..Default::default() };
    for p in [&vpy, &avs] {
        let (file, _) = done(run(c, &job(c, p), &filter_opts(&c.dir.join("crop"), cropped.clone()), &[]));
        assert_eq!(video_of(c, &file).height, 140, "{}", p.display());
    }
    assert_eq!(listing(&dir), before);
    assert_eq!(listing(&other), Vec::<String>::new());
    no_host(c);
}

#[test]
fn a_failing_script_says_its_own_message() {
    let Some(s) = script_ctx("script_error") else { return };
    let c = &s.c;
    let ffmpegs = running_of("IMAGENAME eq ffmpeg.exe");
    let vpy = put(&c.dir, "bad.vpy", "import vapoursynth as vs\ndef f():\n    raise ValueError(\"boom here\")\nf()\n");
    let e = probe::probe(&c.t, &vpy).unwrap_err();
    assert!(e.contains("boom here") && e.contains("bad.vpy") && e.contains("line 3"), "{e}");
    let avs = put(&c.dir, "bad.avs", "c = BlankClip(length=5)\nAssert(false, \"boom there\")\n");
    let e = probe::probe(&c.t, &avs).unwrap_err();
    assert!(e.contains("boom there") && e.contains("bad.avs") && e.contains("line 2"), "{e}");
    // the same when it fails only once the job starts
    filter_clip(c, SCRIPT_CLIP, &[]);
    let later = put(&c.dir, "later.vpy", &format!("import os\nif os.path.exists(\"fail\"):\n    raise ValueError(\"boom later\")\n{VPY}"));
    let j = job(c, &later);
    std::fs::write(c.dir.join("fail"), "").unwrap();
    let e = failed(run(c, &j, &lossless(&c.dir.join("out")), &[]));
    assert!(e.contains("boom later") && e.contains("later.vpy") && e.contains("line 3"), "{e}");
    no_temp(&c.dir.join("out"));
    no_host(c);
    assert_eq!(running_of("IMAGENAME eq ffmpeg.exe"), ffmpegs);
}

#[test]
fn a_script_that_never_ends_is_stopped_with_all_it_started() {
    let Some(s) = script_ctx("script_loop") else { return };
    let c = &s.c;
    let vpy = put(
        &c.dir,
        "loop.vpy",
        "import os, subprocess\np = subprocess.Popen([\"ping\", \"-n\", \"600\", \"127.0.0.1\"] if os.name == \"nt\" else [\"sleep\", \"600\"], stdout=subprocess.DEVNULL, creationflags=0x08000000 if os.name == \"nt\" else 0)\nopen(\"pid.tmp\", \"w\").write(str(p.pid))\nos.replace(\"pid.tmp\", \"pid\")\nwhile True:\n    pass\n",
    );
    let ctl = Control::new();
    let (t, c2, p) = (c.t.clone(), ctl.clone(), vpy.clone());
    let reading = std::thread::spawn(move || probe::probe_with(&t, &p, &c2));
    let pid = c.dir.join("pid");
    for _ in 0..600 {
        if pid.is_file() || reading.is_finished() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    let started = pid.is_file();
    ctl.cancel();
    let e = reading.join().unwrap();
    assert!(started, "the script did not start: {e:?}");
    assert!(e.is_err());
    let id = std::fs::read_to_string(&pid).unwrap();
    std::thread::sleep(std::time::Duration::from_millis(300));
    assert_eq!(running_of(&format!("PID eq {id}")), 0, "what the script started still runs");
    no_host(c);
}

#[test]
fn scripts_are_added_by_name_not_with_their_folder() {
    let Some(c) = ctx("script_add", &[]) else { return };
    let a = put(&c.dir, "a.vpy", "");
    let b = put(&c.dir, "b.avs", "");
    let v = put(&c.dir, "v.mkv", "");
    assert_eq!(synmux_core::media::files::expand(std::slice::from_ref(&c.dir)).0, vec![v]);
    assert_eq!(synmux_core::media::files::expand(&[a.clone(), b.clone()]).0, vec![a.clone(), b]);
    assert_eq!(probe::probe_external(&c.t, &a, "und").unwrap_err(), "Add a script as a source, not as a track");
}

#[test]
fn a_changed_script_and_a_copy_of_its_video_are_refused() {
    let Some(s) = script_ctx("script_changed") else { return };
    let c = &s.c;
    filter_clip(c, SCRIPT_CLIP, &[]);
    let vpy = put(&c.dir, "one.vpy", VPY);
    let j = job(c, &vpy);
    let copy = opts(VideoCodec::Copy, false, AudioCodec::Copy, Container::Mkv, &c.dir.join("out"));
    let refused = "A script's video cannot be copied: choose a video codec";
    assert_eq!(failed(run(c, &j, &copy, &[])), refused);
    let extract = Options { mode: Mode::Extract, ..lossless(&c.dir.join("out")) };
    assert_eq!(failed(run(c, &j, &extract, &[])), refused);
    let r = request(c, &vpy, Filters::default(), 10);
    put(&c.dir, "one.vpy", "import vapoursynth as vs\nvs.core.bs.VideoSource(\"src.mkv\", cachemode=0)[:30].set_output()\n");
    let changed = "The script changed since it was added: add it again";
    assert_eq!(failed(run(c, &j, &lossless(&c.dir.join("out")), &[])), changed);
    assert_eq!(previewed(c, &r, &Control::new()).err(), Some(synmux_core::filters::preview::Error::Failed(changed.into())));
    no_temp(&c.dir.join("out"));
    no_host(c);
}

/// Seconds of the first and the last audio sample louder than 0.3.
fn loud(c: &Ctx, p: &Path) -> (f64, f64) {
    let o = Command::new(&c.t.ffmpeg)
        .args(["-hide_banner", "-loglevel", "error", "-nostdin", "-i"])
        .arg(p)
        .args(["-map", "0:a:0", "-af", "aresample=async=1:first_pts=0", "-ac", "1", "-ar", "48000", "-f", "f32le", "pipe:1"])
        .output()
        .unwrap();
    assert!(o.status.success(), "decode failed: {}", String::from_utf8_lossy(&o.stderr));
    let at: Vec<usize> = o.stdout.chunks_exact(4).enumerate().filter(|(_, b)| f32::from_le_bytes([b[0], b[1], b[2], b[3]]).abs() > 0.3).map(|(i, _)| i).collect();
    (at[0] as f64 / 48000.0, at[at.len() - 1] as f64 / 48000.0)
}

#[test]
fn the_sound_of_an_avs_script_stays_in_step() {
    let Some(s) = script_ctx("script_sound") else { return };
    let c = &s.c;
    let src = make(c, "src.mkv", &Spec { subs: false, chapters: false, ..Default::default() });
    let avs = put(&c.dir, "av.avs", "AudioDub(BSVideoSource(\"src.mkv\", cachemode=0), BSAudioSource(\"src.mkv\", cachemode=0))\n");
    let want = loud(c, &src);
    let j = job(c, &avs);
    assert_eq!(kinds(&j.media), [Kind::Video, Kind::Audio]);
    let mut codecs = vec![AudioCodec::Copy];
    if c.t.opusenc.is_file() {
        codecs.push(AudioCodec::Opus);
    }
    for (i, a) in codecs.into_iter().enumerate() {
        let d = c.dir.join(format!("out{i}"));
        let (file, _) = done(run(c, &j, &opts(VideoCodec::X264, false, a, Container::Mkv, &d), &[]));
        let got = loud(c, &file);
        assert!((got.0 - want.0).abs() < 0.03 && (got.1 - want.1).abs() < 0.03, "{got:?} against {want:?}");
    }
    no_host(c);
}

#[test]
fn auto_quality_of_a_script_is_found() {
    let Some(s) = script_ctx("script_quality") else { return };
    let c = &s.c;
    // long enough to be measured
    filter_clip(c, "testsrc2=size=320x180:rate=24000/1001:duration=12", &[]);
    let vpy = put(&c.dir, "one.vpy", VPY);
    let mut o = opts(VideoCodec::X264, false, AudioCodec::Copy, Container::Mkv, &c.dir.join("out"));
    o.auto_quality = true;
    let (file, note) = done(run(c, &job(c, &vpy), &o, &[]));
    eprintln!("note: {note}");
    assert!(note.contains("Auto quality: CRF ") && !note.contains("packets"), "{note}");
    assert_eq!(frames_of(c, &file), 288);
    no_temp(&c.dir.join("out"));
    no_host(c);
}

#[cfg(windows)]
#[test]
fn the_original_ffmpeg_is_left_alone() {
    let Some(s) = script_ctx("script_links") else { return };
    let c = &s.c;
    let links = || {
        let o = Command::new("fsutil").args(["hardlink", "list"]).arg(&c.t.ffmpeg).output().unwrap();
        String::from_utf8_lossy(&o.stdout).lines().count()
    };
    let (bytes, count) = (std::fs::read(&c.t.ffmpeg).unwrap(), links());
    let avs = put(&c.dir, "one.avs", AVS);
    let one = Host::open(&c.t, &avs, None).unwrap();
    // a second opens (and sweeps) while the first is held and the original runs
    let mut running = Command::new(&c.t.ffmpeg).args(["-hide_banner", "-loglevel", "error", "-re", "-f", "lavfi", "-i", SCRIPT_CLIP, "-f", "null", "-"]).spawn().unwrap();
    let two = Host::open(&c.t, &avs, None).unwrap();
    assert_eq!(listing(&c.t.dir().join("scripts")).len(), 2);
    drop(one);
    drop(two);
    no_host(c);
    assert!(running.wait().unwrap().success());
    assert!(std::fs::read(&c.t.ffmpeg).unwrap() == bytes, "ffmpeg.exe changed");
    assert_eq!(links(), count);
}

#[test]
fn a_script_that_fails_late_fails_the_job() {
    let Some(s) = script_ctx("script_late") else { return };
    let c = &s.c;
    let late = "import vapoursynth as vs\nc = vs.core.std.BlankClip(width=320, height=180, format=vs.YUV420P8, length=48, fpsnum=24)\ndef f(n):\n    if n == 40:\n        raise ValueError(\"boom late\")\n    return c\nc.std.FrameEval(f).set_output()\n";
    let vpy = put(&c.dir, "late.vpy", late);
    let e = failed(run(c, &job(c, &vpy), &lossless(&c.dir.join("out")), &[]));
    assert!(e.contains("boom late"), "{e}");
    let avs = put(&c.dir, "late.avs", "function boom(clip c, float n) {\nAssert(n < 40 || n == 47, \"boom late\")\nreturn c\n}\nBlankClip(length=48, width=320, height=180, pixel_type=\"YV12\", fps=24, audio_rate=0)\nAnimate(0, 47, \"boom\", 0.0, 47.0)\n");
    let e = failed(run(c, &job(c, &avs), &lossless(&c.dir.join("out")), &[]));
    assert!(e.contains("boom late"), "{e}");
    // a plugin that ends the process, with the codes of a good end
    for code in [0, 1] {
        let text = late.replace("raise ValueError(\"boom late\")", &format!("import os; os._exit({code})"));
        let vpy = put(&c.dir, &format!("exit{code}.vpy"), &text);
        let e = failed(run(c, &job(c, &vpy), &lossless(&c.dir.join("out")), &[]));
        assert!(e.contains("Script"), "{code}: {e}");
    }
    no_temp(&c.dir.join("out"));
}

#[test]
fn a_script_of_any_format_is_read_with_its_colours() {
    let Some(s) = script_ctx("script_formats") else { return };
    let c = &s.c;
    for (i, f) in ["YUV420P10", "YUV422P8", "YUV444P16", "YUV444PS", "YUV410P8", "GRAY8", "GRAY10", "GRAYS", "RGB24", "RGBS"].iter().enumerate() {
        let text = format!("import vapoursynth as vs\nc = vs.core.std.BlankClip(width=320, height=180, format=vs.YUV444P16, color=[235 << 8, 1 << 15, 1 << 15], length=12, fpsnum=30000, fpsden=1001)\nc = c.resize.Bicubic(format=vs.{f}, matrix_in=1)\nc.std.SetFrameProps(_Primaries=9, _Transfer=16, _SARNum=4, _SARDen=3).set_output()\n");
        let vpy = put(&c.dir, &format!("f{i}.vpy"), &text);
        let j = job(c, &vpy);
        let v = j.media.tracks[0].video.clone().unwrap();
        assert_eq!((v.fps, v.dar, v.color.primaries, v.color.transfer), (Some((30000, 1001)), Some((64, 27)), Some(9), Some(16)), "{f}");
        let (file, note) = done(run(c, &j, &lossless(&c.dir.join("out")), &[]));
        assert_eq!((note.as_str(), pictures(c, &file).len()), ("", 12), "{f}");
        assert!(luma(c, &file) == 235, "{f}");
    }
    // full range, made limited by the job, and a plane that still says it is RGB
    for (i, last) in ["c.resize.Bicubic(format=vs.GRAY8, matrix_s=\"709\", range=1)", "c.std.ShufflePlanes(0, vs.GRAY)"].iter().enumerate() {
        let text = format!("import vapoursynth as vs\nc = vs.core.std.BlankClip(width=320, height=180, format=vs.RGB24, color=[255] * 3, length=12, fpsnum=24, fpsden=1)\nc = c.std.SetFrameProps(_Matrix=0, _Range=1)\n{last}.set_output()\n");
        let vpy = put(&c.dir, &format!("full{i}.vpy"), &text);
        let (file, _) = done(run(c, &job(c, &vpy), &lossless(&c.dir.join("out")), &[]));
        assert_eq!(luma(c, &file), 235, "{last}");
    }
    for (i, f) in ["YV12", "Y8", "Y10", "Y32"].iter().enumerate() {
        let text = format!("BlankClip(length=12, width=320, height=180, pixel_type=\"YV12\", color_yuv=$EB8080, fps=24, audio_rate=0)\n{}", match *f {
            "YV12" => "",
            "Y8" => "ConvertToY()\n",
            "Y10" => "ConvertToY().ConvertBits(10)\n",
            _ => "ConvertToY().ConvertBits(32)\n",
        });
        let avs = put(&c.dir, &format!("f{i}.avs"), &text);
        let (file, _) = done(run(c, &job(c, &avs), &lossless(&c.dir.join("out")), &[]));
        assert!(luma(c, &file) == 235, "{f}");
    }
}

/// The mean luma of the first picture, in 8 bits.
fn luma(c: &Ctx, p: &Path) -> i32 {
    let o = Command::new(&c.t.ffmpeg)
        .args(["-hide_banner", "-loglevel", "error", "-nostdin", "-i"])
        .arg(p)
        .args(["-frames:v", "1", "-vf", "signalstats,metadata=print:key=lavfi.signalstats.YAVG:file=-", "-f", "null", "-"])
        .output()
        .unwrap();
    let said = String::from_utf8_lossy(&o.stdout).into_owned();
    let y: f64 = said.lines().find_map(|l| l.split_once("YAVG=")).unwrap().1.parse().unwrap();
    eprintln!("{}: luma {y}", p.display());
    (if y > 255. { y / 4. } else { y }).round() as i32
}

#[test]
fn the_preview_of_a_script_shows_the_wanted_picture() {
    let Some(s) = script_ctx("script_preview") else { return };
    let c = &s.c;
    let src = filter_clip(c, SCRIPT_CLIP, &[]);
    for p in [put(&c.dir, "one.vpy", VPY), put(&c.dir, "two.avs", AVS)] {
        job(c, &p);
        for frame in [0, 5, 23, 47] {
            let shown = |p: &Path| previewed(c, &request(c, p, Filters::default(), frame), &Control::new()).unwrap();
            let (want, got) = (shown(&src), shown(&p));
            assert!(want.after.bgra == got.after.bgra, "{} picture {frame}", p.display());
            assert!(want.before.unwrap().bgra == got.before.unwrap().bgra, "{} picture {frame} before", p.display());
        }
    }
    no_host(c);
}
