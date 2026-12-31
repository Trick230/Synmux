use std::path::Path;
use std::process::Command;
use std::sync::Mutex;

use synmux_core::media::model::*;
use synmux_core::convert::run::{run_job, Control};
use synmux_core::filters::{filter, grade};

use crate::support::*;

#[test]
fn automatic_crop_ignores_a_black_scene() {
    let Some(c) = filter_ctx("filter_crop") else { return };
    // letterboxed, black during the first two seconds
    let graph = "testsrc2=size=320x132:rate=24:duration=8,pad=320:180:0:24:black,drawbox=color=black:t=fill:enable='lt(t,2)'";
    let src = filter_clip(&c, graph, &[]);
    let d = c.dir.join("out");
    let f = Filters { crop: Crop::Auto, ..Default::default() };
    let (out, note) = done(run(&c, &job(&c, &src), &filter_opts(&d, f), &[]));
    assert!(note.contains("Cropped to 320x132"), "{note}");
    let v = video_of(&c, &out);
    assert_eq!((v.width, v.height), (320, 132));
    assert_eq!(frames_of(&c, &out), 192);
    no_temp(&d);
}

#[test]
fn crop_and_resize_set_the_output_size() {
    let Some(c) = filter_ctx("filter_resize") else { return };
    let src = filter_clip(&c, "testsrc2=size=960x720:rate=24:duration=1", &[]);
    let d = c.dir.join("out");
    let f = Filters { crop: Crop::Custom, crop_px: [0, 90, 0, 90], height: 540, ..Default::default() };
    let (out, _) = done(run(&c, &job(&c, &src), &filter_opts(&d, f), &[]));
    let v = video_of(&c, &out);
    assert_eq!((v.width, v.height), (720, 406));
    assert_eq!(frames_of(&c, &out), 24);
}

#[test]
fn inverse_telecine_gives_film_frames() {
    let Some(c) = filter_ctx("filter_ivtc") else { return };
    let graph = "testsrc2=size=320x240:rate=24000/1001,telecine=pattern=23";
    let src = filter_clip(&c, graph, &["-frames:v", "60", "-flags", "+ilme+ildct", "-x264-params", "tff=1"]);
    let d = c.dir.join("out");
    let f = Filters { deint: Deint::Ivtc, ..Default::default() };
    let (out, _) = done(run(&c, &job(&c, &src), &filter_opts(&d, f), &[]));
    assert_eq!(video_of(&c, &out).fps, Some((24000, 1001)));
    assert_eq!(frames_of(&c, &out), 48);
}

#[test]
fn inverse_telecine_leaves_no_stripes_where_video_was_put_over_film() {
    let Some(c) = filter_ctx("filter_ivtc_credits") else { return };
    // film with white strokes that move at every field, as rolling credits do, and the same film alone; the second
    // height gives the colour an odd number of lines
    for (high, stroke, step) in [(240, 12, 5), (246, 2, 3)] {
        let film = format!("testsrc2=size=320x{high}:rate=24000/1001,fps=60000/1001,format=yuv420p");
        let text = format!("lt(mod(X\\,12)\\,{stroke})*between(X\\,36\\,119)*lt(mod(Y+99000-N*{step}\\,60)\\,20)");
        let text = format!("geq=lum=if({text}\\,235\\,lum(X\\,Y)):cb=cb(X\\,Y):cr=cr(X\\,Y)");
        let made = |graph: &str| {
            let src = c.dir.join("src.y4m");
            let graph = format!("{graph},tinterlace=interleave_bottom");
            ff(&c.t, &[&"-f", &"lavfi", &"-i", &graph, &"-frames:v", &"60", &"-pix_fmt", &"yuv420p", &src]);
            let (code, out, err) = filter_py(&c, &src, &["deint=ivtc".into(), "field=bff".into()]);
            assert_eq!(code, 0, "{err}");
            out
        };
        let (alone, with) = (made(&film), made(&format!("{film},{text}")));
        let (alone, with) = (y4m(&alone).1, y4m(&with).1);
        assert_eq!((alone.len(), with.len()), (48, 48));
        let at = |p: &[u8], x: usize, y: usize| p["FRAME\n".len() + y * 320 + x] as i32;
        let stripes = |p: &[u8]| {
            let alternates = |x, y| {
                let (up, down) = (at(p, x, y) - at(p, x, y - 1), at(p, x, y) - at(p, x, y + 1));
                up.min(down) > 40 || up.max(down) < -40
            };
            (36..120).map(|x| (20..high - 20).filter(|&y| alternates(x, y)).count()).sum::<usize>()
        };
        // how far the strokes went from each picture to the next: two or three fields, never four
        let drawn = |i: usize, x, y| (at(&alone[i], x, y) - at(&with[i], x, y)).abs() > 40;
        for i in 3..43 {
            let same = |by: usize| (36..120).map(|x| (30..high - 30).filter(|&y| drawn(i, x, y) && drawn(i + 1, x, y + by)).count()).sum::<usize>();
            let by = (0..30).max_by_key(|&by| same(by)).unwrap();
            assert!(by == 2 * step || by == 3 * step, "{high} lines, picture {i}: the strokes moved {by} lines, {step} a field");
        }
        for (i, (a, b)) in alone.iter().zip(&with).enumerate() {
            // too few pictures around the first and the last ones to tell, and too few lines at the edges for fast text
            let (film, both) = (stripes(a), stripes(b));
            assert!(both < film + 84 || !(3..44).contains(&i), "{high} lines, picture {i}: {both} striped pixels, {film} without the text");
            // the film beside the text stays as it was
            assert!((0..high).all(|y| (160..320).all(|x| at(a, x, y) == at(b, x, y))), "{high} lines, picture {i}");
        }
    }
}

#[test]
fn video_put_over_film_keeps_the_film_behind_it() {
    let Some(c) = filter_ctx("filter_ivtc_behind") else { return };
    // moving film that starts where even steps of the text would take every second picture's film from the one before
    let film = "testsrc2=size=640x240:rate=24000/1001,scroll=horizontal=0.0125,fps=60000/1001,trim=start_frame=4,setpts=PTS-STARTPTS,format=yuv420p";
    let text = "lt(mod(X\\,12)\\,2)*between(X\\,36\\,119)*lt(mod(Y+99000-N*3\\,60)\\,20)";
    let text = format!("geq=lum=if({text}\\,235\\,lum(X\\,Y)):cb=cb(X\\,Y):cr=cr(X\\,Y)");
    let made = |graph: &str| {
        let src = c.dir.join("src.y4m");
        let graph = format!("{graph},tinterlace=interleave_bottom");
        ff(&c.t, &[&"-f", &"lavfi", &"-i", &graph, &"-frames:v", &"60", &"-pix_fmt", &"yuv420p", &src]);
        let (code, out, err) = filter_py(&c, &src, &["deint=ivtc".into(), "field=bff".into()]);
        assert_eq!(code, 0, "{err}");
        out
    };
    let (alone, with) = (made(film), made(&format!("{film},{text}")));
    let (alone, with) = (y4m(&alone).1, y4m(&with).1);
    assert_eq!((alone.len(), with.len()), (48, 48));
    let at = |p: &[u8], x: usize, y: usize| p["FRAME\n".len() + y * 640 + x] as i32;
    for i in 3..44 {
        // the text itself is brighter
        let other = |x, y| at(&with[i], x, y) < 180 && (at(&alone[i], x, y) - at(&with[i], x, y)).abs() > 40;
        let wrong = (36..120).map(|x| (20..220).filter(|&y| other(x, y)).count()).sum::<usize>();
        assert!(wrong < 800, "picture {i}: {wrong} pixels of another picture of the film");
    }
}

#[test]
fn color_with_nothing_set_changes_nothing() {
    let Some(c) = filter_ctx("filter_color_zero") else { return };
    let src = y4m_clip(&c);
    let args = filter::row_args(&Filters { grade: Grade { on: true, ..Default::default() }, ..Default::default() }, &[]);
    assert!(args.iter().any(|a| a.starts_with("color=")), "{args:?}");
    let (code, out, err) = filter_py(&c, &src, &args);
    assert_eq!(code, 0, "{err}");
    assert!(y4m(&out).1 == y4m(&std::fs::read(&src).unwrap()).1, "the pictures changed");
}

#[test]
fn color_takes_all_the_color_away_and_leaves_hdr_alone() {
    let Some(c) = filter_ctx("filter_color_grey") else { return };
    let src = c.dir.join("src.y4m");
    // colour noise: every chroma sample differs from the next
    ff(&c.t, &[&"-f", &"lavfi", &"-i", &"color=c=0x908070:size=64x64:rate=24:duration=0.2,noise=c1s=60:c2s=60:allf=t", &"-pix_fmt", &"yuv420p", &"-f", &"yuv4mpegpipe", &src]);
    let mut grade = Grade { on: true, ..Default::default() };
    grade.values[Grade::SATURATION] = -100;
    let mut args = filter::row_args(&Filters { grade, ..Default::default() }, &[]);
    args.push("matrix=1".into());
    let (code, out, err) = filter_py(&c, &src, &args);
    assert_eq!(code, 0, "{err}");
    let (_, pictures) = y4m(&out);
    let chroma = &pictures[0]["FRAME\n".len() + 64 * 64..];
    assert!(chroma.iter().all(|&b| b == 128), "colour left: {:?}", chroma.iter().filter(|&&b| b != 128).take(8).collect::<Vec<_>>());
    args.push("transfer=16".into());
    let (code, out, err) = filter_py(&c, &src, &args);
    assert_eq!(code, 0, "{err}");
    assert!(y4m(&out).1 == y4m(&std::fs::read(&src).unwrap()).1, "an HDR video changed");
}

#[test]
fn a_cast_picked_as_neutral_comes_out_grey() {
    let Some(c) = filter_ctx("filter_color_cast") else { return };
    let src = c.dir.join("src.y4m");
    ff(&c.t, &[&"-f", &"lavfi", &"-i", &"color=c=0x908070:size=64x64:rate=24:duration=0.2", &"-pix_fmt", &"yuv420p", &"-f", &"yuv4mpegpipe", &src]);
    // Y, U and V of the first picture's first pixel
    let pixel = |data: &[u8]| {
        let (_, pictures) = y4m(data);
        [0, 64 * 64, 64 * 64 * 5 / 4].map(|at| pictures[0]["FRAME\n".len() + at] as f64)
    };
    let [y, u, v] = pixel(&std::fs::read(&src).unwrap());
    assert!((u - 128.).abs() > 5. && (v - 128.).abs() > 5., "no cast: {u} {v}");
    // its RGB by BT.601, what the filter is told the video is
    let (y, u, v) = ((y - 16.) / 219., (u - 128.) / 224., (v - 128.) / 224.);
    let shown = [y + 1.402 * v, y - 0.344136 * u - 0.714136 * v, y + 1.772 * u];
    let picked = grade::neutral(&Grade { on: true, ..Default::default() }, shown, 6).unwrap();
    let mut args = filter::row_args(&Filters { grade: picked, ..Default::default() }, &[]);
    args.push("matrix=6".into());
    let (code, out, err) = filter_py(&c, &src, &args);
    assert_eq!(code, 0, "{err}");
    let [_, u, v] = pixel(&out);
    assert!((u - 128.).abs() <= 1. && (v - 128.).abs() <= 1., "{picked:?}: {u} {v}");
}

#[test]
fn a_failing_filter_says_why() {
    let Some(c) = filter_ctx("filter_fails") else { return };
    // NLMeans cannot search a picture this small
    let src = filter_clip(&c, "testsrc2=size=8x8:rate=24:duration=1", &[]);
    let d = c.dir.join("out");
    let f = Filters { denoise: Denoise::Nlmeans, denoise_strength: 20, ..Default::default() };
    let e = failed(rerun(&c, &job(&c, &src), &filter_opts(&d, f)));
    assert!(e.starts_with("Filters: denoise: ") && e.contains("NLMeans"), "{e}");
    no_temp(&d);
}

#[test]
fn cancel_during_filtering_leaves_nothing() {
    let Some(c) = filter_ctx("filter_cancel") else { return };
    let src = filter_clip(&c, "testsrc2=size=640x360:rate=24:duration=60", &[]);
    let d = c.dir.join("out");
    let j = job(&c, &src);
    let o = filter_opts(&d, Filters { denoise: Denoise::Nlmeans, denoise_strength: 20, ..Default::default() });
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
    // the script's path lies in the job's temp folder
    let dir = c.dir.file_name().unwrap().to_string_lossy().into_owned();
    assert!(processes_naming(&dir).contains("python.exe"), "the script is not running");
    ctl.cancel();
    let st = h.join().unwrap();
    assert!(matches!(st, State::Cancelled), "{st:?}");
    assert_eq!(processes_naming(&dir), "");
    no_temp(&d);
}

#[test]
fn auto_quality_reads_filtered_samples() {
    let Some(c) = filter_ctx("filter_quality") else { return };
    let src = make(&c, "src.mkv", &Spec { frames: 360, subs: false, chapters: false, ..Default::default() });
    let d = c.dir.join("out");
    let mut o = filter_opts(&d, Filters { crop: Crop::Custom, crop_px: [0, 10, 0, 10], ..Default::default() });
    o.auto_quality = true;
    let (out, note) = done(run(&c, &job(&c, &src), &o, &[]));
    assert!(note.contains("Auto quality: CRF "), "{note}");
    assert_eq!(video_of(&c, &out).height, 160);
    assert_eq!(frames_of(&c, &out), 360);
    no_temp(&d);
}

#[test]
fn a_failing_encoder_is_not_blamed_on_the_filters() {
    let Some(c) = filter_ctx("filter_encoder_fails") else { return };
    let src = filter_clip(&c, "testsrc2=size=320x180:rate=24:duration=2", &[]);
    let d = c.dir.join("out");
    let mut o = filter_opts(&d, Filters { grain: true, grain_strength: 5, ..Default::default() });
    o.vo_mut().extra = "--no-such-option".into();
    let e = failed(run(&c, &job(&c, &src), &o, &[]));
    assert!(e.starts_with("x264") && e.contains("no-such-option"), "{e}");
    no_temp(&d);
}

#[test]
fn a_turned_clip_is_resized_as_it_is_seen() {
    let Some(c) = filter_ctx("filter_turned") else { return };
    let flat = filter_clip(&c, "testsrc2=size=960x720:rate=24:duration=1", &[]);
    let src = c.dir.join("turned.mp4");
    ff(&c.t, &[&"-display_rotation", &"90", &"-i", &flat, &"-c", &"copy", &src]);
    let j = job(&c, &src);
    let seen = j.media.tracks[0].video.as_ref().unwrap();
    assert_eq!((seen.width, seen.height), (720, 960), "{}", ff_text(&c.t, &src));
    let d = c.dir.join("out");
    let (out, _) = done(run(&c, &j, &filter_opts(&d, Filters { height: 540, ..Default::default() }), &[]));
    let v = video_of(&c, &out);
    assert_eq!((v.width, v.height), (406, 540));
    assert_eq!(frames_of(&c, &out), 24);
}

/// A white box in the top left corner of a black picture.
const CORNER_CLIP: &str = "color=c=black:size=320x180:rate=24:duration=1,drawbox=w=64:h=48:color=white:t=fill";

/// Which corners of the first picture are lit: top left, top right, bottom left, bottom right.
fn lit(c: &Ctx, p: &Path, (w, h): (usize, usize)) -> [bool; 4] {
    let o = Command::new(&c.t.ffmpeg)
        .args(["-hide_banner", "-loglevel", "error", "-nostdin", "-i"])
        .arg(p)
        .args(["-frames:v", "1", "-f", "rawvideo", "-pix_fmt", "gray", "pipe:1"])
        .output()
        .unwrap();
    assert_eq!(o.stdout.len(), w * h, "{}", String::from_utf8_lossy(&o.stderr));
    [(10, 10), (w - 11, 10), (10, h - 11), (w - 11, h - 11)].map(|(x, y)| o.stdout[y * w + x] > 128)
}

/// Converts and checks the output's size and lit corners.
fn turned_to(c: &Ctx, src: &Path, out: &str, f: Filters, size: (usize, usize), corners: [bool; 4]) {
    let d = c.dir.join(out);
    let (made, _) = done(run(c, &job(c, src), &filter_opts(&d, f), &[]));
    let v = video_of(c, &made);
    assert_eq!((v.width as usize, v.height as usize), size, "{out}");
    assert_eq!(lit(c, &made, size), corners, "{out}");
    assert_eq!(frames_of(c, &made), 24);
}

#[test]
fn rotate_alone_turns_without_the_engine() {
    let Some(c) = ctx("rotate_plain", &["x264"]) else { return };
    let src = filter_clip(&c, CORNER_CLIP, &[]);
    let turn = |rotate| Filters { rotate, ..Default::default() };
    turned_to(&c, &src, "right", turn(Rotate::Right), (180, 320), [false, true, false, false]);
    turned_to(&c, &src, "left", turn(Rotate::Left), (180, 320), [false, false, true, false]);
    turned_to(&c, &src, "half", turn(Rotate::Half), (320, 180), [false, false, false, true]);
}

#[test]
fn the_engine_turns_as_ffmpeg_does() {
    let Some(c) = filter_ctx("filter_rotate") else { return };
    let src = filter_clip(&c, CORNER_CLIP, &[]);
    let turn = |rotate| Filters { rotate, grain: true, grain_strength: 5, ..Default::default() };
    turned_to(&c, &src, "right", turn(Rotate::Right), (180, 320), [false, true, false, false]);
    turned_to(&c, &src, "left", turn(Rotate::Left), (180, 320), [false, false, true, false]);
    turned_to(&c, &src, "half", turn(Rotate::Half), (320, 180), [false, false, false, true]);
    turned_to(&c, &src, "fliph", turn(Rotate::FlipH), (320, 180), [false, true, false, false]);
    turned_to(&c, &src, "flipv", turn(Rotate::FlipV), (320, 180), [false, false, true, false]);
    // the crop comes first: the box loses its left half, and is turned with what is left
    let f = Filters { rotate: Rotate::Right, crop: Crop::Custom, crop_px: [32, 0, 0, 0], ..Default::default() };
    turned_to(&c, &src, "cropped", f, (180, 288), [false, true, false, false]);
}

#[test]
fn a_turn_goes_on_top_of_the_rotation_flag() {
    let Some(c) = ctx("rotate_flag", &["x264"]) else { return };
    let flat = filter_clip(&c, CORNER_CLIP, &[]);
    let src = c.dir.join("turned.mp4");
    ff(&c.t, &[&"-display_rotation", &"90", &"-i", &flat, &"-c", &"copy", &src]);
    // shown a quarter anticlockwise; turning it right gives the flat picture back
    turned_to(&c, &src, "upright", Filters::default(), (180, 320), [false, false, true, false]);
    turned_to(&c, &src, "back", Filters { rotate: Rotate::Right, ..Default::default() }, (320, 180), [true, false, false, false]);
}

#[test]
fn a_preview_turns_both_pictures() {
    let Some(c) = ctx("preview_rotate", &[]) else { return };
    let src = filter_clip(&c, PREVIEW_CLIP, &[]);
    let s = shown(&c, &request(&c, &src, Filters { rotate: Rotate::Right, ..Default::default() }, 30));
    let before = s.before.unwrap();
    assert_eq!((before.width, before.height, s.after.width, s.after.height), (180, 320, 180, 320));
    assert!(before.bgra == s.after.bgra, "before and after differ");
}

#[test]
fn deinterlacing_4_2_2_keeps_every_colour_line() {
    let Some(c) = filter_ctx("filter_tall") else { return };
    let src = c.dir.join("src.mkv");
    // each field of a height like this has an odd number of 4:2:0 colour lines, which QTGMC does not take
    let graph = "testsrc2=size=320x242:rate=60000/1001,format=yuv422p10le,tinterlace=interleave_top,setfield=tff";
    ff(&c.t, &[&"-f", &"lavfi", &"-i", &graph, &"-c:v", &"ffv1", &"-frames:v", &"30", &src]);
    for deint in [Deint::Qtgmc, Deint::Ivtc] {
        let f = Filters { deint, ..Default::default() };
        let (out, _) = done(run(&c, &job(&c, &src), &filter_opts(&c.dir.join(format!("{deint:?}")), f.clone()), &[]));
        let v = video_of(&c, &out);
        assert_eq!((v.width, v.height, v.interlaced), (320, 242, false), "{deint:?}");
        assert!(v.pix_fmt.starts_with("yuv420p"), "{}", v.pix_fmt);
        assert_eq!(frames_of(&c, &out), if deint == Deint::Ivtc { 24 } else { 30 });
        // the preview's kept process reads the same pictures
        let both = shown(&c, &request(&c, &src, f, 5));
        assert_eq!((both.after.width, both.after.height), (320, 242), "{deint:?}");
    }
}
