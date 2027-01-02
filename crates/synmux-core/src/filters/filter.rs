// The video filters: what comes out of them, what filter.py is asked for and what the crop detection says.
// Pure logic: no process is started here.
use crate::convert::encode;
use crate::filters::{grade, preview};
use crate::media::model::{Aa, Crop, Deband, Deint, Denoise, Field, Filters, Kernel, Rotate, Row, VideoInfo};
use std::path::Path;

pub struct Plan {
    /// What comes out of the filters.
    pub info: VideoInfo,
    pub fps: (u32, u32),
    /// filter.py's arguments.
    pub args: Vec<String>,
    /// What ffmpeg is told about the source.
    pub decoded: VideoInfo,
    /// Left, top, right, bottom taken off by the crop, in pixels of the turned source.
    pub kept: [u32; 4],
    /// An AI model makes the picture bigger.
    pub enlarged: bool,
    /// The source after the crop and the turn.
    pub input: (u32, u32),
    /// What each AI model is given, in the order they run: `input`, or the size a resize before it gives, times
    /// the factors of the models since.
    pub model_inputs: Vec<(u32, u32)>,
}

/// filter.py as it is written and run: guard.py in front of it.
pub(crate) const FILTER_PY: &str = concat!(include_str!("guard.py"), "\n", include_str!("filter.py"));

/// What a script makes of the decoder's pictures, as filter.py's probe says it.
pub struct Answer {
    pub size: (u32, u32),
    pub fps: (u32, u32),
    /// Pixel aspect.
    pub par: (u32, u32),
    /// The script changed the size and did not say what shape the pixels are: square.
    pub assumed: bool,
    /// An AI model made the picture bigger.
    pub enlarged: bool,
}

/// What filter.py's check says of an AI model.
#[derive(Clone, Debug, PartialEq)]
pub struct Model {
    /// How many times it enlarges.
    pub factor: u32,
    pub half: bool,
    /// The most pixels a side of the pieces the picture is cut into may have, 0 for the whole picture.
    pub tile: u32,
    /// How many pictures it reads for each one it gives.
    pub pictures: u32,
    pub place: Place,
    /// The file that was checked: `len:time`.
    pub stamp: String,
}

/// Where a model runs.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Place {
    /// Where filter.py puts it by itself: the card in Windows and macOS, ONNX Runtime on the processor in Linux.
    Plain,
    /// On the graphics card with the plugin Linux has for that.
    Card,
    /// On the processor with OpenVINO, on Linux and on Windows without a DirectX 12 card.
    OpenVino,
    /// On the processor with ONNX Runtime, on Windows without a DirectX 12 card.
    Processor,
}

impl Place {
    /// Whether the model takes the PC's memory.
    pub(crate) fn on_processor(self) -> bool {
        match self {
            Place::Plain => cfg!(target_os = "linux"),
            Place::Card => false,
            Place::OpenVino | Place::Processor => true,
        }
    }

    /// The same place with ONNX Runtime where OpenVINO was.
    pub(crate) fn without_openvino(self) -> Place {
        match self {
            Place::OpenVino if cfg!(windows) => Place::Processor,
            Place::OpenVino => Place::Plain,
            place => place,
        }
    }
}

/// The model's `_run` text for filter.py: `factor:half:tile`, then `:card` when it runs there, `:ov` for OpenVINO or
/// `:cpu` for Windows's processor.
pub(crate) fn run_text(m: &Model, tile: u32) -> String {
    let place = match m.place {
        Place::Plain => "",
        Place::Card => ":card",
        Place::OpenVino => ":ov",
        Place::Processor => ":cpu",
    };
    format!("{}:{}:{tile}{place}", m.factor, u8::from(m.half))
}

/// `factor half tile`, then the pictures it reads and `card`, `ov` or `cpu` when it says so, on the last line.
pub fn parse_model(text: &str, stamp: &str) -> Option<Model> {
    let line = text.trim_end().lines().last()?;
    let said = |word| line.split_whitespace().any(|w| w == word);
    let place = match () {
        () if said("card") => Place::Card,
        () if said("ov") => Place::OpenVino,
        // Linux says it too, and needs no word for it
        () if said("cpu") && cfg!(windows) => Place::Processor,
        () => Place::Plain,
    };
    let mut words = line.split_whitespace().map(|w| w.parse::<u32>().ok());
    let (factor, half, tile) = (words.next()??, words.next()??, words.next()??);
    let pictures = words.next().flatten().unwrap_or(1);
    (factor > 0).then(|| Model { factor, half: half == 1, tile, pictures, place, stamp: stamp.into() })
}

/// `WxH@num:den par=n:d`, then `assumed` and `enlarged`, each when it is so.
pub fn parse_answer(text: &str) -> Option<Answer> {
    fn pair(t: &str, at: char) -> Option<(u32, u32)> {
        let (a, b) = t.split_once(at)?;
        Some((a.parse().ok()?, b.parse().ok()?))
    }
    let mut words = text.split_whitespace();
    let (size, fps) = words.next()?.split_once('@')?;
    let par = pair(words.next()?.strip_prefix("par=")?, ':')?;
    let said: Vec<&str> = words.collect();
    let (assumed, enlarged) = (said.contains(&"assumed"), said.contains(&"enlarged"));
    Some(Answer { size: pair(size, 'x')?, fps: pair(fps, ':')?, par, assumed, enlarged })
}

/// Inverse telecine only undoes a 29.97 fps source's pulldown.
pub fn telecined(fps: (u32, u32)) -> bool {
    (29.9..=30.1).contains(&(fps.0 as f64 / fps.1 as f64))
}

/// The source as it is after the turn.
pub fn turned(v: &VideoInfo, turn: Rotate) -> VideoInfo {
    let (width, height, dar) = if turn.quarter() { (v.height, v.width, v.dar.map(|(n, d)| (d, n))) } else { (v.width, v.height, v.dar) };
    VideoInfo { width, height, dar, turn, ..v.clone() }
}

/// What is taken off each side, after the turn.
pub fn turned_sides([left, top, right, bottom]: [u32; 4], turn: Rotate) -> [u32; 4] {
    match turn {
        Rotate::Off => [left, top, right, bottom],
        Rotate::Right => [bottom, left, top, right],
        Rotate::Half => [right, bottom, left, top],
        Rotate::Left => [top, right, bottom, left],
        Rotate::FlipH => [right, top, left, bottom],
        Rotate::FlipV => [left, bottom, right, top],
    }
}

/// The source as ffmpeg is told about it: it deinterlaces for BWDIF only, and it turns the pictures when the
/// engine is not there to do it.
pub fn decoded(v: &VideoInfo, f: &Filters) -> VideoInfo {
    let bwdif = f.deint == Deint::Bwdif;
    let interlaced = v.interlaced && !bwdif;
    let turn = if f.needs_engine() { Rotate::Off } else { f.rotate };
    let v = turned(v, turn);
    // a turn moves the lines or swaps the fields, and x264 takes interlaced video only at heights divisible by 4;
    // the engine reads the field order from the mark and does not pass it on
    let wrong = !matches!(turn, Rotate::Off | Rotate::FlipH) || (v.height & !1) % 4 != 0;
    VideoInfo { interlaced, bwdif, unmark: interlaced && wrong && !f.needs_engine(), ..v }
}

/// Whether every line of the picture has its own colour, which 4:2:0 has not.
fn full_lines(v: &VideoInfo) -> bool {
    v.color.rgb || ["411", "422", "444"].iter().any(|s| v.pix_fmt.contains(s))
}

fn gcd(a: u64, b: u64) -> u64 {
    if b == 0 {
        a
    } else {
        gcd(b, a % b)
    }
}

/// The fraction in lowest terms; halved, when needed, until both numbers fit.
pub(crate) fn reduced(n: u64, d: u64) -> (u32, u32) {
    let g = gcd(n, d).max(1);
    let (mut n, mut d) = (n / g, d / g);
    while n > u32::MAX as u64 || d > u32::MAX as u64 {
        (n, d) = ((n / 2).max(1), (d / 2).max(1));
    }
    (n as u32, d as u32)
}

fn nearest_even(x: f64) -> u32 {
    ((x / 2.0).round() as u32 * 2).max(2)
}

/// Each model in use with its row and file, the first one's before the second's. `models`: one for each of
/// `f.models()`, in that order.
fn in_fields<'a>(f: &'a Filters, models: &'a [Model]) -> Vec<(Row, &'a Path, &'a Model)> {
    let mut used: Vec<_> = f.models().into_iter().zip(models).map(|((row, path), m)| (row, path, m)).collect();
    used.sort_by_key(|u| u.0 != Row::Model);
    used
}

/// The product of the models' factors.
fn times(models: &[Model]) -> u32 {
    models.iter().fold(1, |n, m| n.saturating_mul(m.factor))
}

/// The rows after the crop as filter.py's arguments; `resize`: its key and value.
fn rows(f: &Filters, models: &[Model], resize: Option<(&str, String)>, arg: &mut dyn FnMut(&str, String)) {
    if f.reordered() {
        // a second model that does not run is not named
        let two = f.models().len() > 1;
        let order: Vec<&str> = f.order.iter().filter(|&&r| two || r != Row::Model2).map(|r| r.key()).collect();
        arg("order", order.join(","));
    }
    let denoise = match f.denoise {
        Denoise::Off => None,
        Denoise::Dfttest => Some("dfttest"),
        Denoise::Nlmeans => Some("nlmeans"),
        Denoise::Bm3d => Some("bm3d"),
        Denoise::Degrain => Some("degrain"),
    };
    if let Some(way) = denoise {
        arg("denoise", way.into());
        arg("denoise_strength", f.denoise_strength.to_string());
    }
    if f.dehalo {
        arg("dehalo", f.dehalo_strength.to_string());
    }
    if f.aa != Aa::Off {
        arg("aa", if f.aa == Aa::Eedi3 { "eedi3" } else { "nnedi3" }.into());
        arg("aa_strength", f.aa_strength.to_string());
    }
    for (row, path, m) in in_fields(f, models) {
        arg(row.key(), path.to_string_lossy().into_owned());
        arg(&format!("{}_run", row.key()), run_text(m, m.tile));
    }
    if let Some((key, value)) = resize {
        arg(key, value);
        match f.kernel {
            Kernel::Neutral => {}
            Kernel::Soft => arg("kernel", "soft".into()),
            Kernel::Sharp => arg("kernel", "sharp".into()),
        }
    }
    if f.sharpen {
        arg("sharpen", f.sharpen_strength.to_string());
    }
    if f.grade.on {
        let n = grade::numbers(&f.grade);
        let all = n.lift.into_iter().chain(n.gain).chain([n.gamma, n.contrast, n.saturation]);
        arg("color", all.map(|x| format!("{x:.6}")).collect::<Vec<_>>().join(","));
    }
    if f.deband != Deband::Off {
        arg("deband", "f3k".into());
        arg("deband_strength", f.deband_strength.to_string());
    }
    if f.grain {
        arg("grain", f.grain_strength.to_string());
    }
}

/// filter.py's arguments that describe the rows for a script of the user's own.
pub fn row_args(f: &Filters, models: &[Model]) -> Vec<String> {
    let mut args = Vec::new();
    let resize = (f.height > 0).then(|| ("height", f.height.to_string()));
    rows(f, models, resize, &mut |k, value| args.push(format!("{k}={value}")));
    args
}

/// `crop`: what the detection found, used when the crop is automatic. `answer`: the probe's, with a script; None
/// gives the arguments the probe is asked with. `models`: the checks', one for each of `f.models()`.
#[allow(clippy::too_many_arguments)]
pub fn plan(
    v: &VideoInfo,
    fps: (u32, u32),
    f: &Filters,
    crop: Option<[u32; 4]>,
    gpu: bool,
    models: &[Model],
    answer: Option<&Answer>,
    notes: &mut Vec<String>,
) -> Result<Plan, String> {
    let script = f.script.is_some();
    let ivtc = f.deint == Deint::Ivtc && telecined(fps);
    if f.deint == Deint::Ivtc && !ivtc {
        notes.push("Inverse telecine skipped: the source is not 29.97 fps".into());
    }
    let out_fps = if ivtc { reduced(fps.0 as u64 * 4, fps.1 as u64 * 5) } else { reduced(fps.0 as u64, fps.1 as u64) };
    let (w, h) = (v.width & !1, v.height & !1);
    let cut = match f.crop {
        Crop::Off => None,
        Crop::Auto => crop,
        Crop::Custom => Some(f.crop_px),
    }
    .map(|c| c.map(|n| n & !1));
    let [left, top, right, bottom] = cut.unwrap_or_default();
    let (mut cw, mut ch) = (w.saturating_sub(left.saturating_add(right)), h.saturating_sub(top.saturating_add(bottom)));
    // a detection that leaves next to nothing is not followed
    if f.crop == Crop::Auto && (cw < 64 || ch < 64) {
        (cw, ch) = (w, h);
    }
    let cropped = (cw, ch) != (w, h);
    if cropped && (cw < 64 || ch < 64) {
        return Err("The crop leaves no picture".into());
    }
    if cropped && f.crop == Crop::Auto {
        notes.push(format!("Cropped to {cw}x{ch}"));
    }
    // from here on everything is about the turned picture
    let t = turned(v, f.rotate);
    let (tw, th) = (t.width & !1, t.height & !1);
    if f.rotate.quarter() {
        (cw, ch) = (ch, cw);
    }
    let run = f.models();
    let models = &models[..models.len().min(run.len())];
    let factor = times(models);
    // a resize is given what the models before it give, and the ones after it enlarge what it gives
    let place = |row| f.order.iter().position(|r| *r == row);
    let first = run.iter().take(models.len()).take_while(|&&(m, _)| place(m) < place(Row::Resize)).count();
    let (before, after) = (times(&models[..first]), times(&models[first..]));
    // after a model that enlarges, the height is exact; else it is a maximum
    let resizes = if before > 1 { th.saturating_mul(before) != f.height } else { th > f.height };
    let size = (!script && f.height > 0 && resizes).then(|| {
        let s = f.height as f64 / th as f64;
        let aspect = t.dar.map_or(1.0, |(n, d)| (n as f64 * th as f64) / (d as f64 * tw as f64));
        (nearest_even(cw as f64 * aspect * s), nearest_even(ch as f64 * s))
    });
    let model_inputs = (0..models.len())
        .map(|i| {
            let ((w, h), from) = size.filter(|_| i >= first).map_or(((cw, ch), 0), |s| (s, first));
            let n = times(&models[from..i]);
            (w.saturating_mul(n), h.saturating_mul(n))
        })
        .collect();
    let resized = size.map(|(w, h)| (w.saturating_mul(after), h.saturating_mul(after)));
    let (width, height) = answer.map(|a| a.size).or(resized).unwrap_or((cw.saturating_mul(factor), ch.saturating_mul(factor)));
    let out_fps = answer.map_or(out_fps, |a| a.fps);
    let par = t.dar.map_or((1, 1), |(n, d)| reduced(n as u64 * th as u64, d as u64 * tw as u64));
    let dar = match answer {
        Some(a) if (a.size, a.par) == ((tw, th), par) => t.dar,
        Some(a) => (a.par.0 != a.par.1).then(|| reduced(a.par.0 as u64 * width as u64, a.par.1 as u64 * height as u64)),
        None => match t.dar {
            _ if size.is_some() => None,
            Some((n, d)) if cropped => Some(reduced(n as u64 * cw as u64 * th as u64, d as u64 * ch as u64 * tw as u64)),
            dar => dar,
        },
    };
    if answer.is_some_and(|a| a.assumed) && par.0 != par.1 {
        notes.push("The script changed the size: square pixels assumed".into());
    }
    let enlarged = factor > 1 || answer.is_some_and(|a| a.enlarged);
    let mut color = encode::effective_color(v);
    // filter.py guesses the matrix from the source's height; players would guess it from the bigger one
    if enlarged && color.matrix.is_none_or(|n| n == 0 || n == 2) {
        color.matrix = Some(if h > 576 { 1 } else { 6 });
    }
    let info = VideoInfo { width, height, dar, fps: Some(out_fps), interlaced: false, bwdif: false, unmark: false, color: color.clone(), ..v.clone() };

    let mut args = Vec::new();
    let mut arg = |k: &str, value: String| args.push(format!("{k}={value}"));
    if gpu {
        arg("gpu", "1".into());
    }
    // Color works with the matrix the preview is shown with, which the eyedropper reads
    let matrix = if f.grade.on && !script { Some(preview::matrix(v)) } else { color.matrix };
    for (key, code) in [("matrix", matrix), ("transfer", color.transfer), ("primaries", color.primaries)] {
        if let Some(n) = code.filter(|n| *n != 0 && *n != 2) {
            arg(key, n.to_string());
        }
    }
    if ivtc || f.deint == Deint::Qtgmc {
        arg("deint", if ivtc { "ivtc" } else { "qtgmc" }.into());
        match f.field {
            Field::Auto => {}
            Field::Top => arg("field", "tff".into()),
            Field::Bottom => arg("field", "bff".into()),
        }
    }
    if f.deblock {
        arg("deblock", f.deblock_strength.to_string());
    }
    if cropped {
        arg("crop", format!("{left},{top},{right},{bottom}"));
    }
    let turn = match f.rotate {
        Rotate::Off => None,
        Rotate::Right => Some("right"),
        Rotate::Half => Some("180"),
        Rotate::Left => Some("left"),
        Rotate::FlipH => Some("fliph"),
        Rotate::FlipV => Some("flipv"),
    };
    if let Some(turn) = turn {
        arg("rotate", turn.into());
    }
    if script {
        // filter.py turns it with the picture
        let (n, d) = if f.rotate.quarter() { (par.1, par.0) } else { par };
        arg("par", format!("{n}:{d}"));
    } else {
        // the colour adjustment is for SDR only
        let hdr = matches!(color.transfer, Some(16 | 18));
        if hdr && f.grade.on {
            notes.push("Color skipped: the video is HDR".into());
        }
        rows(f, models, size.map(|(w, h)| ("size", format!("{w}x{h}"))), &mut |k, value| {
            if !(hdr && k == "color") {
                arg(k, value);
            }
        });
        for (row, _, m) in in_fields(f, models) {
            arg(&format!("{}_stamp", row.key()), m.stamp.clone());
        }
    }
    if !script || answer.is_some() {
        arg("source", format!("{w}x{h}"));
        let aspect = answer.map_or_else(String::new, |a| format!(" par={}:{}", a.par.0, a.par.1));
        arg("expect", format!("{width}x{height}@{}:{}{aspect}", out_fps.0, out_fps.1));
    }
    let kept = if cropped { turned_sides([left, top, right, bottom], f.rotate) } else { [0; 4] };
    let decoded = VideoInfo { tall: (ivtc || f.deint == Deint::Qtgmc) && full_lines(v), ..decoded(v, f) };
    Ok(Plan { info, fps: out_fps, args, decoded, kept, enlarged, input: (cw, ch), model_inputs })
}

/// The last x, y, w, h that cropdetect wrote.
pub fn parse_crop(text: &str) -> Option<[i64; 4]> {
    let mut last = [None; 4];
    for line in text.lines() {
        let Some((key, v)) = line.trim().split_once('=') else { continue };
        let at = ["x", "y", "w", "h"].iter().position(|k| key.strip_prefix("lavfi.cropdetect.") == Some(*k));
        if let (Some(i), Ok(n)) = (at, v.parse::<i64>()) {
            last[i] = Some(n);
        }
    }
    let [x, y, w, h] = last;
    Some([x?, y?, w?, h?])
}

/// What every picture that shows something agrees is border (left, top, right, bottom); None: nothing to cut.
pub fn merge_crop(places: &[[i64; 4]], width: u32, height: u32) -> Option<[u32; 4]> {
    let (width, height) = (width as i64, height as i64);
    let border = places
        .iter()
        .filter(|[_, _, w, h]| *w > 0 && *h > 0) // black
        .map(|&[x, y, w, h]| [x, y, width - x - w, height - y - h])
        .reduce(|a, b| std::array::from_fn(|i| a[i].min(b[i])))?;
    let crop = border.map(|n| n.max(0) as u32 & !1);
    (crop != [0; 4]).then_some(crop)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::media::model::{Color, Grade};

    const NTSC: (u32, u32) = (30000, 1001);
    const FILM: (u32, u32) = (24000, 1001);

    fn video(width: u32, height: u32, dar: Option<(u32, u32)>) -> VideoInfo {
        VideoInfo { width, height, dar, fps: Some(FILM), ..Default::default() }
    }

    fn crop(px: [u32; 4]) -> Filters {
        Filters { crop: Crop::Custom, crop_px: px, ..Default::default() }
    }

    fn planned(v: &VideoInfo, fps: (u32, u32), f: &Filters) -> Plan {
        plan(v, fps, f, None, false, &[], None, &mut Vec::new()).unwrap()
    }

    fn size(p: &Plan) -> (u32, u32) {
        (p.info.width, p.info.height)
    }

    #[test]
    fn crop_and_resize_give_even_sizes_and_never_enlarge() {
        let v = video(1920, 1080, None);
        let mut f = crop([0, 140, 0, 140]);
        assert_eq!(size(&planned(&v, FILM, &f)), (1920, 800));
        f.height = 720;
        assert_eq!(size(&planned(&v, FILM, &f)), (1280, 534));
        f.height = 1080;
        assert_eq!(size(&planned(&v, FILM, &f)), (1920, 800));
        assert!(!planned(&v, FILM, &f).args.iter().any(|a| a.starts_with("size=")));
        let odd = planned(&video(321, 181, Some((4, 3))), FILM, &Filters::default());
        assert_eq!((size(&odd), odd.info.dar), ((320, 180), Some((4, 3))));
    }

    #[test]
    fn non_square_pixels_keep_their_shape() {
        let v = video(720, 576, Some((16, 9)));
        assert_eq!(planned(&v, FILM, &crop([0, 72, 0, 72])).info.dar, Some((64, 27)));
        let p = planned(&v, FILM, &Filters { height: 480, ..Default::default() });
        assert_eq!((size(&p), p.info.dar), ((854, 480), None));
    }

    #[test]
    fn a_script_gets_the_crop_and_the_probe_gives_the_shape() {
        let v = video(720, 576, Some((16, 9)));
        let f = Filters { script: Some("a.vpy".into()), height: 480, grain: true, ..crop([0, 72, 0, 72]) };
        let probe = planned(&v, FILM, &f);
        assert_eq!(probe.args, ["crop=0,72,0,72", "par=64:45"]);
        let answer = parse_answer("640x360@12000:1001 par=1:1 assumed\r\n").unwrap();
        let mut notes = Vec::new();
        let p = plan(&v, FILM, &f, None, false, &[], Some(&answer), &mut notes).unwrap();
        assert_eq!((size(&p), p.fps, p.info.dar), ((640, 360), (12000, 1001), None));
        assert_eq!(p.args, ["crop=0,72,0,72", "par=64:45", "source=720x576", "expect=640x360@12000:1001 par=1:1"]);
        assert_eq!(notes, ["The script changed the size: square pixels assumed"]);
        // the source's own shape, kept
        let same = parse_answer("720x432@24000:1001 par=64:45").unwrap();
        let p = plan(&v, FILM, &f, None, false, &[], Some(&same), &mut Vec::new()).unwrap();
        assert_eq!(p.info.dar, Some((64, 27)));
        assert!(parse_answer("").is_none() && parse_answer("640x360 par=1:1").is_none());
    }

    #[test]
    fn the_check_says_how_many_pictures_a_model_reads() {
        let read = |t: &str| parse_model(t, "1:1").map(|m| (m.factor, m.half, m.tile, m.pictures));
        assert_eq!(read("2 1 0"), Some((2, true, 0, 1)));
        assert_eq!(read("1 0 256 9"), Some((1, false, 256, 9)));
        assert_eq!(read("2 1"), None);
    }

    #[test]
    fn a_model_enlarges_and_the_resize_brings_it_to_its_height() {
        let v = video(720, 576, Some((16, 9)));
        let mut f = Filters { model: Some("D:\\m.onnx".into()), ..crop([0, 72, 0, 72]) };
        let m = parse_model("2 1 0\r\n", "9:7").unwrap();
        let run = |f: &Filters| plan(&v, FILM, f, None, false, std::slice::from_ref(&m), None, &mut Vec::new()).unwrap();
        // no resize: the crop, times the factor, in the source's shape
        let p = run(&f);
        assert_eq!(size(&p), (1440, 864));
        assert_eq!(p.info.dar, Some((64, 27)));
        assert_eq!(p.args, ["matrix=6", "crop=0,72,0,72", "model=D:\\m.onnx", "model_run=2:1:0", "model_stamp=9:7", "source=720x576", "expect=1440x864@24000:1001"]);
        // above the source's height and below the model's: still a resize
        f.height = 720;
        let p = run(&f);
        assert_eq!((size(&p), p.info.dar), ((1280, 540), None));
        assert!(p.args.contains(&"size=1280x540".into()), "{:?}", p.args);
        // above the model's height too
        f.height = 2160;
        assert_eq!(size(&run(&f)), (3840, 1620));
        // the model's input: after the crop and the turn, before the resize
        assert_eq!(run(&f).input, (720, 432));
        let turned = Filters { rotate: Rotate::Right, ..f.clone() };
        assert_eq!(run(&turned).input, (432, 720));
        let tiled = Model { tile: 512, ..m.clone() };
        // the answer of Linux's check, after its marker
        let card = parse_model("on-card\non-card\n2 1 0 1 card\n", "9:7").unwrap();
        assert_eq!((card.place, m.place), (Place::Card, Place::Plain));
        // Windows without a DirectX 12 card says `cpu` too, and must be told where to run the model
        let cpu = parse_model("2 0 256 1 cpu", "9:7").unwrap();
        let (place, text) = if cfg!(windows) { (Place::Processor, "2:0:256:cpu") } else { (Place::Plain, "2:0:256") };
        assert_eq!((cpu.place, run_text(&cpu, 256).as_str()), (place, text));
        assert_eq!((run_text(&card, 256), run_text(&m, 0)), ("2:1:256:card".to_string(), "2:1:0".to_string()));
        assert_eq!(parse_model("on-card\n", "9:7"), None);
        let ov = parse_model("2 0 256 1 ov\n", "9:7").unwrap();
        assert_eq!(ov.place, Place::OpenVino);
        assert_eq!(ov.place.without_openvino(), if cfg!(windows) { Place::Processor } else { Place::Plain });
        assert!(ov.place.on_processor() && !card.place.on_processor() && m.place.on_processor() == cfg!(target_os = "linux"));
        assert_eq!(run_text(&ov, 256), "2:0:256:ov");
        let p = plan(&v, FILM, &f, None, false, std::slice::from_ref(&tiled), None, &mut Vec::new()).unwrap();
        assert!(p.args.contains(&"model_run=2:1:512".into()), "{:?}", p.args);
        assert_eq!(row_args(&f, std::slice::from_ref(&m)), ["model=D:\\m.onnx", "model_run=2:1:0", "height=2160"]);
        // a script replaces the model
        f.script = Some("D:\\s.vpy".into());
        assert!(plan(&v, FILM, &f, None, false, std::slice::from_ref(&m), None, &mut Vec::new()).unwrap().args.iter().all(|a| !a.starts_with("model")));
        assert!(parse_model("", "1:1").is_none() && parse_model("0 0 0", "1:1").is_none() && parse_model("2 1", "1:1").is_none());
    }

    #[test]
    fn a_resize_after_a_model_that_enlarges_gives_exactly_its_height() {
        let run = |v: &VideoInfo, f: &Filters, said: &str| {
            let m = parse_model(said, "9:7").unwrap();
            plan(v, FILM, f, None, false, std::slice::from_ref(&m), None, &mut Vec::new()).unwrap()
        };
        let no_size = |p: &Plan| p.args.iter().all(|a| !a.starts_with("size="));
        let mut f = Filters { model: Some("D:\\m.onnx".into()), height: 1080, ..Default::default() };
        for (w, h, expected) in [(720, 480, (1620, 1080)), (1920, 1080, (1920, 1080))] {
            let p = run(&video(w, h, None), &f, "2 1 0");
            assert_eq!(size(&p), expected);
            assert!(p.args.contains(&format!("size={}x{}", expected.0, expected.1)), "{:?}", p.args);
        }
        let p = run(&video(960, 540, None), &f, "2 1 0");
        assert_eq!(size(&p), (1920, 1080));
        assert!(no_size(&p), "{:?}", p.args);
        let p = run(&video(720, 480, None), &f, "1 1 0");
        assert_eq!(size(&p), (720, 480));
        assert!(no_size(&p), "{:?}", p.args);
        // cropped: 704x360 by 1080/480
        let cropped = Filters { crop: Crop::Custom, crop_px: [8, 60, 8, 60], ..f.clone() };
        assert_eq!(size(&run(&video(720, 480, None), &cropped, "2 1 0")), (1584, 810));
        // anamorphic
        let p = run(&video(720, 480, Some((16, 9))), &f, "2 1 0");
        assert_eq!((size(&p), p.info.dar), ((1920, 1080), None));
        f.move_row(Row::Resize, Row::Model);
        let p = run(&video(720, 480, None), &f, "2 1 0");
        assert_eq!(size(&p), (1440, 960));
        assert!(no_size(&p), "{:?}", p.args);
    }

    #[test]
    fn a_resize_before_the_model_gives_it_a_smaller_picture() {
        let m = parse_model("2 1 0", "9:7").unwrap();
        let run = |v: &VideoInfo, f: &Filters| plan(v, FILM, f, None, false, std::slice::from_ref(&m), None, &mut Vec::new()).unwrap();
        let v = video(1920, 1080, None);
        let mut f = Filters { model: Some("D:\\m.onnx".into()), height: 540, ..Default::default() };
        // the default order: after the model, and no `order=`
        let p = run(&v, &f);
        assert_eq!((size(&p), p.model_inputs[0]), ((960, 540), (1920, 1080)));
        assert!(p.args.iter().all(|a| !a.starts_with("order=")), "{:?}", p.args);
        f.move_row(Row::Resize, Row::Model);
        let p = run(&v, &f);
        assert_eq!((size(&p), p.model_inputs[0], p.input), ((1920, 1080), (960, 540), (1920, 1080)));
        assert!(p.args.contains(&"order=denoise,dehalo,aa,resize,model,sharpen".into()) && p.args.contains(&"size=960x540".into()), "{:?}", p.args);
        assert_eq!(row_args(&f, std::slice::from_ref(&m))[0], "order=denoise,dehalo,aa,resize,model,sharpen");
        // not smaller than the source: no size, whatever the factor
        for height in [1080, 2160] {
            let p = run(&v, &Filters { height, ..f.clone() });
            assert_eq!((size(&p), p.model_inputs[0]), ((3840, 2160), (1920, 1080)));
            assert!(p.args.iter().all(|a| !a.starts_with("size=")), "{:?}", p.args);
        }
        // anamorphic: the resize squares the pixels
        let p = run(&video(720, 576, Some((16, 9))), &Filters { height: 480, ..f.clone() });
        assert_eq!((size(&p), p.info.dar, p.model_inputs[0]), ((1708, 960), None, (854, 480)));
        // a quarter turn and a crop
        let p = run(&v, &Filters { rotate: Rotate::Right, ..f.clone() });
        assert_eq!((size(&p), p.model_inputs[0], p.input), ((608, 1080), (304, 540), (1080, 1920)));
        let p = run(&v, &Filters { crop: Crop::Custom, crop_px: [0, 140, 0, 140], ..f.clone() });
        assert_eq!((size(&p), p.model_inputs[0], p.input), ((1920, 800), (960, 400), (1920, 800)));
    }

    #[test]
    fn two_models_run_one_after_the_other_around_the_resize() {
        let (one, two) = (parse_model("1 1 0", "1:1").unwrap(), parse_model("2 1 0", "2:2").unwrap());
        let v = video(1920, 1080, None);
        let run = |f: &Filters, m: [&Model; 2]| plan(&v, FILM, f, None, false, &m.map(Clone::clone), None, &mut Vec::new()).unwrap();
        let mut f = Filters { model: Some("D:\\a.onnx".into()), model2: Some("D:\\b.onnx".into()), ..Default::default() };
        let p = run(&f, [&one, &two]);
        assert_eq!((size(&p), p.model_inputs, p.enlarged), ((3840, 2160), vec![(1920, 1080), (1920, 1080)], true));
        assert_eq!(p.args, ["matrix=1", "model=D:\\a.onnx", "model_run=1:1:0", "model2=D:\\b.onnx", "model2_run=2:1:0", "model_stamp=1:1", "model2_stamp=2:2", "source=1920x1080", "expect=3840x2160@24000:1001"]);
        let p = run(&f, [&two, &two]);
        assert_eq!((size(&p), p.model_inputs), ((7680, 4320), vec![(1920, 1080), (3840, 2160)]));
        // after both: the height is exact
        f.height = 2160;
        let p = run(&f, [&two, &two]);
        assert_eq!((size(&p), p.model_inputs), ((3840, 2160), vec![(1920, 1080), (3840, 2160)]));
        assert!(p.args.contains(&"size=3840x2160".into()), "{:?}", p.args);
        // between them: exact after the first, and the second enlarges it
        f.move_row(Row::Resize, Row::Model2);
        f.height = 1440;
        let p = run(&f, [&two, &two]);
        assert_eq!((size(&p), p.model_inputs), ((5120, 2880), vec![(1920, 1080), (2560, 1440)]));
        assert!(p.args.contains(&"order=denoise,dehalo,aa,model,resize,model2,sharpen".into()) && p.args.contains(&"size=2560x1440".into()), "{:?}", p.args);
        // before both: a maximum
        f.move_row(Row::Resize, Row::Model);
        f.height = 540;
        let p = run(&f, [&two, &two]);
        assert_eq!((size(&p), p.model_inputs), ((3840, 2160), vec![(960, 540), (1920, 1080)]));
        // the second moved to run first: the arguments keep their names, the sizes follow the order
        f.height = 0;
        f.move_row(Row::Model2, Row::Model);
        let p = run(&f, [&two, &one]);
        assert_eq!(p.model_inputs, [(1920, 1080), (3840, 2160)]);
        assert!(p.args.contains(&"model_run=1:1:0".into()) && p.args.contains(&"model2_run=2:1:0".into()), "{:?}", p.args);
        let huge = parse_model("65536 0 0", "3:3").unwrap();
        let p = run(&f, [&huge, &huge]);
        assert_eq!(size(&p), (u32::MAX, u32::MAX));
    }

    #[test]
    fn an_untagged_source_a_model_enlarges_gets_its_matrix() {
        let f = Filters { model: Some("D:\\m.onnx".into()), ..Default::default() };
        let matrix = |height, tagged, run: &str| {
            let v = VideoInfo { color: Color { matrix: tagged, ..Default::default() }, ..video(720, height, None) };
            let m = parse_model(run, "9:7").unwrap();
            let p = plan(&v, FILM, &f, None, false, std::slice::from_ref(&m), None, &mut Vec::new()).unwrap();
            assert_eq!(p.args.contains(&format!("matrix={}", p.info.color.matrix.unwrap_or(0))), p.info.color.matrix.is_some());
            p.info.color.matrix
        };
        assert_eq!(matrix(480, None, "2 1 0"), Some(6));
        assert_eq!(matrix(576, Some(2), "2 1 0"), Some(6));
        assert_eq!(matrix(720, None, "2 1 0"), Some(1));
        assert_eq!(matrix(480, Some(1), "2 1 0"), Some(1));
        assert_eq!(matrix(480, None, "1 1 0"), None);
        // the same from a script that runs a model
        let f = Filters { script: Some("D:\\s.vpy".into()), ..Default::default() };
        let v = video(720, 480, None);
        for (said, expected) in [("1440x960@24000:1001 par=1:1 enlarged", Some(6)), ("1440x960@24000:1001 par=1:1 assumed", None)] {
            let answer = parse_answer(said).unwrap();
            let p = plan(&v, FILM, &f, None, false, &[], Some(&answer), &mut Vec::new()).unwrap();
            assert_eq!(p.info.color.matrix, expected, "{said}");
        }
    }

    #[test]
    fn a_crop_that_leaves_nothing_is_an_error() {
        let v = video(320, 180, None);
        for px in [[128, 0, 130, 0], [0, 60, 0, 60], [2000, 2000, 2000, 2000]] {
            assert_eq!(plan(&v, FILM, &crop(px), None, false, &[], None, &mut Vec::new()).err().unwrap(), "The crop leaves no picture");
        }
        assert_eq!(size(&planned(&v, FILM, &crop([128, 58, 128, 58]))), (64, 64));
    }

    #[test]
    fn an_automatic_crop_that_leaves_too_little_is_not_used() {
        let v = video(320, 180, None);
        let f = Filters { crop: Crop::Auto, ..Default::default() };
        for px in [[130, 0, 128, 0], [0, 60, 0, 60]] {
            let mut notes = Vec::new();
            let p = plan(&v, FILM, &f, Some(px), false, &[], None, &mut notes).unwrap();
            assert_eq!(size(&p), (320, 180));
            assert!(!p.args.iter().any(|a| a.starts_with("crop=")));
            assert!(notes.is_empty(), "{notes:?}");
        }
        let mut notes = Vec::new();
        plan(&v, FILM, &f, Some([0, 24, 0, 24]), false, &[], None, &mut notes).unwrap();
        assert_eq!(notes, ["Cropped to 320x132"]);
    }

    #[test]
    fn inverse_telecine_takes_29_97_to_film_and_skips_the_rest() {
        let mut v = video(720, 480, None);
        v.interlaced = true;
        let f = Filters { deint: Deint::Ivtc, field: Field::Bottom, ..Default::default() };
        let p = planned(&v, NTSC, &f);
        assert_eq!(p.fps, FILM);
        assert!(!p.decoded.bwdif);
        assert_eq!(p.args, ["deint=ivtc", "field=bff", "source=720x480", "expect=720x480@24000:1001"]);
        let mut notes = Vec::new();
        let p = plan(&v, (25, 1), &f, None, false, &[], None, &mut notes).unwrap();
        assert_eq!((p.fps, p.decoded.bwdif), ((25, 1), false));
        assert_eq!(p.args, ["source=720x480", "expect=720x480@25:1"]);
        assert_eq!(notes, ["Inverse telecine skipped: the source is not 29.97 fps"]);
    }

    #[test]
    fn deinterlacing_choices_set_what_ffmpeg_is_told() {
        let mut v = video(720, 480, None);
        v.interlaced = true;
        for (deint, expected) in [(Deint::Off, false), (Deint::Bwdif, true), (Deint::Qtgmc, false)] {
            let f = Filters { deint, ..Default::default() };
            assert_eq!(decoded(&v, &f).bwdif, expected, "{deint:?}");
        }
        // a source flagged interlaced is left as it is unless the filter is added
        assert_eq!(decoded(&v, &Filters::default()), v);
        // its mark goes when a turn makes it wrong or x264 would refuse the height, but never on the engine's way
        let unmark = |height: u32, f: Filters| decoded(&VideoInfo { height, ..v.clone() }, &f).unmark;
        let turn = |rotate: Rotate| Filters { rotate, ..Default::default() };
        assert!(!unmark(480, turn(Rotate::FlipH)) && unmark(480, turn(Rotate::FlipV)) && unmark(480, turn(Rotate::Right)));
        assert!(unmark(486, turn(Rotate::Off)) && !unmark(485, turn(Rotate::Off)));
        assert!(!unmark(486, Filters { deint: Deint::Qtgmc, ..Default::default() }));
        assert!(!unmark(486, Filters { deint: Deint::Bwdif, ..Default::default() }));
    }

    #[test]
    fn the_engine_deinterlaces_with_every_colour_line() {
        let tall = |pix_fmt: &str, fps: (u32, u32), deint: Deint| {
            let v = VideoInfo { pix_fmt: pix_fmt.into(), interlaced: true, ..video(720, 486, None) };
            let p = planned(&v, fps, &Filters { deint, grain: true, ..Default::default() });
            assert!(!p.info.tall);
            p.decoded.tall
        };
        for pix_fmt in ["yuv422p10le", "uyvy422", "yuv444p", "yuv411p"] {
            assert!(tall(pix_fmt, NTSC, Deint::Qtgmc) && tall(pix_fmt, NTSC, Deint::Ivtc), "{pix_fmt}");
            // inverse telecine is skipped at other rates, and ffmpeg's filter needs no help
            assert!(!tall(pix_fmt, (25, 1), Deint::Ivtc) && !tall(pix_fmt, NTSC, Deint::Bwdif) && !tall(pix_fmt, NTSC, Deint::Off), "{pix_fmt}");
        }
        for pix_fmt in ["yuv420p", "yuv420p10le", "nv12", "yuv410p", "yuv440p", ""] {
            assert!(!tall(pix_fmt, NTSC, Deint::Qtgmc), "{pix_fmt}");
        }
    }

    #[test]
    fn a_turn_swaps_the_size_and_the_pixel_aspect() {
        let right = |f: Filters| Filters { rotate: Rotate::Right, ..f };
        let p = planned(&video(1920, 1080, None), FILM, &right(crop([2, 4, 6, 8])));
        assert_eq!((size(&p), p.kept), ((1068, 1912), [8, 2, 4, 6]));
        assert_eq!(p.args, ["crop=2,4,6,8", "rotate=right", "source=1920x1080", "expect=1068x1912@24000:1001"]);
        let p = planned(&video(1920, 1080, None), FILM, &right(Filters { height: 720, ..Default::default() }));
        assert_eq!(size(&p), (406, 720));
        let v = video(720, 576, Some((16, 9)));
        let p = planned(&v, FILM, &right(crop([0; 4])));
        assert_eq!((size(&p), p.info.dar), ((576, 720), Some((9, 16))));
        let p = planned(&v, FILM, &right(Filters { height: 480, ..Default::default() }));
        assert_eq!((size(&p), p.info.dar), ((270, 480), None));
        let p = planned(&v, FILM, &Filters { rotate: Rotate::FlipH, ..crop([2, 0, 0, 0]) });
        assert_eq!((size(&p), p.kept), ((718, 576), [0, 0, 2, 0]));
        let script = right(Filters { script: Some("a.vpy".into()), ..Default::default() });
        assert_eq!(planned(&v, FILM, &script).args, ["rotate=right", "par=64:45"]);
    }

    #[test]
    fn ffmpeg_turns_only_without_the_engine() {
        let v = video(720, 576, Some((16, 9)));
        let mut f = Filters { rotate: Rotate::Left, ..Default::default() };
        let d = decoded(&v, &f);
        assert_eq!((d.width, d.height, d.dar, d.turn), (576, 720, Some((9, 16)), Rotate::Left));
        f.grain = true;
        assert_eq!(decoded(&v, &f), v);
        assert_eq!(planned(&v, FILM, &f).decoded, v);
    }

    #[test]
    fn the_script_gets_every_filter() {
        let mut v = video(1920, 1080, None);
        v.color = Color { matrix: Some(1), transfer: Some(2), primaries: Some(1), ..Default::default() };
        let f = Filters {
            crop: Crop::Auto,
            deint: Deint::Qtgmc,
            field: Field::Top,
            deblock: true,
            deblock_strength: 32,
            denoise: Denoise::Nlmeans,
            denoise_strength: 20,
            dehalo: true,
            dehalo_strength: 50,
            aa: Aa::Eedi3,
            aa_strength: 35,
            height: 720,
            kernel: Kernel::Soft,
            sharpen: true,
            sharpen_strength: 10,
            grade: Grade { on: true, values: [0, 0, 0, 0, 0, 0, 0, 0, 50] },
            deband: Deband::F3k,
            deband_strength: 32,
            grain: true,
            grain_strength: 5,
            ..Default::default()
        };
        let p = plan(&v, NTSC, &f, Some([0, 140, 0, 140]), true, &[], None, &mut Vec::new()).unwrap();
        let expected = "gpu=1 matrix=1 primaries=1 deint=qtgmc field=tff deblock=32 crop=0,140,0,140 denoise=nlmeans \
                        denoise_strength=20 dehalo=50 aa=eedi3 aa_strength=35 size=1280x534 kernel=soft sharpen=10 \
                        color=0.000000,0.000000,0.000000,1.000000,1.000000,1.000000,1.000000,0.000000,1.500000 deband=f3k deband_strength=32 grain=5 \
                        source=1920x1080 expect=1280x534@30000:1001";
        assert_eq!(p.args.join(" "), expected);
    }

    #[test]
    fn color_is_left_out_of_an_hdr_video() {
        let mut v = video(1920, 1080, None);
        v.color = Color { transfer: Some(16), ..Default::default() };
        let f = Filters { grade: Grade { on: true, ..Default::default() }, grain: true, ..Default::default() };
        let mut notes = Vec::new();
        let p = plan(&v, FILM, &f, None, false, &[], None, &mut notes).unwrap();
        assert!(p.args.iter().any(|a| a.starts_with("grain=")) && !p.args.iter().any(|a| a.starts_with("color=")), "{:?}", p.args);
        assert_eq!(notes, ["Color skipped: the video is HDR"]);
        // an untagged video: the preview's matrix
        let p = plan(&video(1280, 534, None), FILM, &f, None, false, &[], None, &mut Vec::new()).unwrap();
        assert!(p.args.contains(&"matrix=1".to_string()), "{:?}", p.args);
    }

    #[test]
    fn the_crop_is_what_every_picture_calls_border() {
        let text = "frame:2    pts:2\nlavfi.cropdetect.x1=0\nlavfi.cropdetect.w=300\nlavfi.cropdetect.h=100\nlavfi.cropdetect.x=10\n\
                    lavfi.cropdetect.y=40\nframe:3\nlavfi.cropdetect.w=320\nlavfi.cropdetect.h=132\nlavfi.cropdetect.x=0\nlavfi.cropdetect.y=24\n";
        assert_eq!(parse_crop(text), Some([0, 24, 320, 132]));
        assert_eq!(parse_crop("frame:0\n"), None);
        let black = [322, 182, -320, -180];
        assert_eq!(merge_crop(&[[0, 24, 320, 132], black, [2, 30, 316, 124]], 320, 180), Some([0, 24, 0, 24]));
        assert_eq!(merge_crop(&[[0, 0, 320, 180]], 320, 180), None);
        assert_eq!(merge_crop(&[black], 320, 180), None);
    }
}
