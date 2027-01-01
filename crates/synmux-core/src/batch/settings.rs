// The options as a `key=value` text file: settings.txt beside the exe. Where it cannot be there (a
// folder that cannot be written, an exe run from the temp folder): %APPDATA%\Synmux, else
// $XDG_CONFIG_HOME/synmux or ~/.config/synmux (macOS: ~/Library/Application Support/Synmux), whose
// files are copied beside the exe the first time that can be done; $SYNMUX_SETTINGS names the file itself.
// Unknown keys and invalid values fall back to the defaults; presets are saved by name.
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use crate::convert::run::move_noreplace;
use crate::media::model::{
    Aa, AudioCodec, Container, Content, Crop, Deband, Deint, Denoise, Field, Filters, Grade, Kernel, Mode, Options, Rate, RateMode, Rotate, Row, Strength, VideoCodec,
    Volume, follow_model, AAC_LEVELS, BITRATES, CROP_MAX, FLAC_BITS, FLAC_LEVELS, FRAME_RATES, HEIGHTS,
};

const CODECS: [(VideoCodec, &str); 15] = [
    (VideoCodec::Copy, "copy"),
    (VideoCodec::X264, "x264"),
    (VideoCodec::X265, "x265"),
    (VideoCodec::SvtAv1, "svtav1"),
    (VideoCodec::NvencAv1, "nvencav1"),
    (VideoCodec::NvencHevc, "nvenchevc"),
    (VideoCodec::NvencH264, "nvench264"),
    (VideoCodec::AmfAv1, "amfav1"),
    (VideoCodec::AmfHevc, "amfhevc"),
    (VideoCodec::AmfH264, "amfh264"),
    (VideoCodec::QsvAv1, "qsvav1"),
    (VideoCodec::QsvHevc, "qsvhevc"),
    (VideoCodec::QsvH264, "qsvh264"),
    (VideoCodec::VtH264, "vth264"),
    (VideoCodec::VtHevc, "vthevc"),
];

const CONTENTS: [(Content, &str); 3] = [(Content::Anime, "anime"), (Content::Film, "film"), (Content::Grain, "grain")];

const CROPS: [(Crop, &str); 3] = [(Crop::Off, "off"), (Crop::Auto, "auto"), (Crop::Custom, "custom")];
const ROTATES: [(Rotate, &str); 6] = [
    (Rotate::Off, "off"),
    (Rotate::Right, "right"),
    (Rotate::Half, "180"),
    (Rotate::Left, "left"),
    (Rotate::FlipH, "fliph"),
    (Rotate::FlipV, "flipv"),
];
const DEINTS: [(Deint, &str); 4] =
    [(Deint::Off, "off"), (Deint::Bwdif, "bwdif"), (Deint::Qtgmc, "qtgmc"), (Deint::Ivtc, "ivtc")];
const FIELDS: [(Field, &str); 3] = [(Field::Auto, "auto"), (Field::Top, "top"), (Field::Bottom, "bottom")];
const DENOISES: [(Denoise, &str); 5] = [
    (Denoise::Off, "off"),
    (Denoise::Dfttest, "dfttest"),
    (Denoise::Nlmeans, "nlmeans"),
    (Denoise::Bm3d, "bm3d"),
    (Denoise::Degrain, "degrain"),
];
const AAS: [(Aa, &str); 3] = [(Aa::Off, "off"), (Aa::Nnedi3, "nnedi3"), (Aa::Eedi3, "eedi3")];
const KERNELS: [(Kernel, &str); 3] = [(Kernel::Neutral, "neutral"), (Kernel::Soft, "soft"), (Kernel::Sharp, "sharp")];
const DEBANDS: [(Deband, &str); 2] = [(Deband::Off, "off"), (Deband::F3k, "f3k")];

const RATES: [(RateMode, &str); 4] = [(RateMode::Vbr, "vbr"), (RateMode::Cvbr, "cvbr"), (RateMode::Abr, "abr"), (RateMode::Cbr, "cbr")];

fn name<T: PartialEq>(all: &[(T, &'static str)], v: T) -> &'static str {
    all.iter().find(|(x, _)| *x == v).map_or("", |(_, k)| *k)
}

fn set<T: Copy>(all: &[(T, &str)], v: &str, to: &mut T) {
    if let Some((x, _)) = all.iter().find(|(_, k)| *k == v) {
        *to = *x;
    }
}

fn flag(v: &str, to: &mut bool) {
    match v {
        "1" => *to = true,
        "0" => *to = false,
        _ => {}
    }
}

fn number(v: &str, to: &mut u32) {
    if let Ok(n) = v.parse() {
        *to = n;
    }
}

/// A rate mode the codec does not offer is ignored.
fn set_rate(codec: AudioCodec, v: &str, to: &mut RateMode) {
    let mut r = *to;
    set(&RATES, v, &mut r);
    if codec.rates().contains(&r) {
        *to = r;
    }
}

/// The f3kdb strength that stands for an old Placebo one (tenths), on straight lines between matching pairs.
fn from_placebo(n: u32) -> u32 {
    const POINTS: [(u32, u32); 6] = [(0, 0), (10, 96), (20, 160), (40, 300), (70, 400), (100, 512)];
    POINTS.windows(2).find(|p| n <= p[1].0).map_or(Strength::F3K.profiles[1], |p| {
        let ((x0, y0), (x1, y1)) = (p[0], p[1]);
        (y0 + ((n - x0) * (y1 - y0) + (x1 - x0) / 2) / (x1 - x0)).max(1)
    })
}

/// Strengths the chosen method does not take go back to the default.
fn check_strengths(f: &mut Filters) {
    for (v, s) in [
        (&mut f.deblock_strength, Strength::DEBLOCK),
        (&mut f.denoise_strength, f.denoise.strength()),
        (&mut f.dehalo_strength, Strength::DEHALO),
        (&mut f.aa_strength, Strength::AA),
        (&mut f.sharpen_strength, Strength::SHARPEN),
        (&mut f.deband_strength, f.deband.strength()),
        (&mut f.grain_strength, Strength::GRAIN),
    ] {
        if !(1..=s.max).contains(v) {
            *v = s.profiles[1];
        }
    }
}

/// Decided once, so that a run reads and saves in one place.
fn path() -> Option<PathBuf> {
    static PATH: OnceLock<Option<PathBuf>> = OnceLock::new();
    PATH.get_or_init(find).clone()
}

fn var(k: &str) -> Option<PathBuf> {
    std::env::var_os(k).filter(|v| !v.is_empty()).map(PathBuf::from)
}

/// The settings file where it cannot be beside the exe.
fn usual_place(appdata: Option<&Path>) -> Option<PathBuf> {
    appdata.map(|d| d.join("Synmux").join("settings.txt")).or_else(|| {
        if cfg!(target_os = "macos") {
            return Some(var("HOME")?.join("Library/Application Support/Synmux/settings.txt"));
        }
        let dir = var("XDG_CONFIG_HOME").or_else(|| var("HOME").or_else(|| var("USERPROFILE")).map(|h| h.join(".config")))?;
        Some(dir.join("synmux").join("settings.txt"))
    })
}

/// The settings and profiles files the window would read, by looking only: nothing is made or copied.
pub fn read_paths() -> (Option<PathBuf>, Option<PathBuf>) {
    if let Some(p) = var("SYNMUX_SETTINGS") {
        let profiles = beside(&p);
        return (Some(p), profiles);
    }
    let usual = usual_place(var("APPDATA").as_deref());
    match std::env::current_exe().ok().as_deref().and_then(Path::parent) {
        Some(exe_dir) => look(exe_dir, &std::env::temp_dir(), usual),
        None => {
            let profiles = usual.as_deref().and_then(beside);
            (usual, profiles)
        }
    }
}

/// `choose` without `bring`: what it would copy is read where it is, and a file beside the exe wins.
fn look(exe_dir: &Path, temp: &Path, usual: Option<PathBuf>) -> (Option<PathBuf>, Option<PathBuf>) {
    let old = usual.as_deref().and_then(beside);
    if in_temp(exe_dir, temp) {
        return (usual, old);
    }
    let there = |p: &Path| p.try_exists().unwrap_or(true);
    let (settings, profiles) = (exe_dir.join("settings.txt"), exe_dir.join("profiles.txt"));
    if there(&settings) {
        (Some(settings), Some(profiles))
    } else {
        let profiles = if there(&profiles) { Some(profiles) } else { old };
        (usual, profiles)
    }
}

/// Run from inside a zip: what is beside the exe is thrown away.
pub(crate) fn in_temp(exe_dir: &Path, temp: &Path) -> bool {
    matches!((exe_dir.canonicalize(), temp.canonicalize()), (Ok(d), Ok(t)) if d.starts_with(&t))
}

/// settings.txt for a run without the window: absent, empty and unreadable are each an error.
pub fn read_strict(path: &Path) -> Result<String, String> {
    match std::fs::read_to_string(path) {
        Ok(t) if t.trim().is_empty() => Err("settings.txt is empty".into()),
        Ok(t) => Ok(t),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Err("there is no settings.txt".into()),
        Err(e) => Err(format!("cannot read settings.txt: {e}")),
    }
}

/// Whether the text says what to encode with: `parse` would not fall back to the default.
pub fn has_video(text: &str) -> bool {
    without_bom(text).lines().filter_map(|l| l.split_once('=')).any(|(k, v)| k.trim() == "video" && CODECS.iter().any(|(_, n)| *n == v.trim_end_matches('\r')))
}

fn find() -> Option<PathBuf> {
    if let Some(p) = var("SYNMUX_SETTINGS") {
        return Some(p);
    }
    let appdata = var("APPDATA");
    let usual = usual_place(appdata.as_deref());
    match std::env::current_exe().ok().as_deref().and_then(Path::parent) {
        Some(exe_dir) => choose(exe_dir, &std::env::temp_dir(), usual, appdata.as_deref(), move_noreplace),
        None => usual,
    }
}

/// The settings file for an exe in `exe_dir`: the one beside it, else `usual`. `holds` is the folder
/// `usual` is under, when its absence means it cannot be reached rather than that nothing is there.
fn choose(
    exe_dir: &Path,
    temp: &Path,
    usual: Option<PathBuf>,
    holds: Option<&Path>,
    rename: impl Fn(&Path, &Path) -> io::Result<()>,
) -> Option<PathBuf> {
    if in_temp(exe_dir, temp) {
        return usual;
    }
    let here = exe_dir.join("settings.txt");
    let bring = || !crate::tools::installed(exe_dir) && bring(exe_dir, usual.as_deref(), holds, rename).is_ok();
    if here.try_exists().unwrap_or(true) || bring() {
        Some(here)
    } else {
        usual
    }
}

/// Copies the settings and profiles of `old` into `dir`. settings.txt is put there last: it marks
/// the choice as made. The old files are only read; a file already in `dir` wins.
fn bring(dir: &Path, old: Option<&Path>, holds: Option<&Path>, rename: impl Fn(&Path, &Path) -> io::Result<()>) -> io::Result<()> {
    let read = |p: &Path| match std::fs::read(p) {
        Ok(bytes) => Ok(Some(bytes)),
        Err(e) if e.kind() == io::ErrorKind::NotFound && holds.is_none_or(Path::is_dir) => Ok(None),
        Err(e) => Err(e),
    };
    let settings = old.map(read).transpose()?.flatten().unwrap_or_default();
    let profiles = old.and_then(beside).map(|p| read(&p)).transpose()?.flatten();
    // true when this run put the file there
    let put = |from: &Path, to: &Path| match rename(from, to) {
        Ok(()) => Ok(true),
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => Ok(false),
        Err(e) => Err(e),
    };
    let tmp = |name: &str| dir.join(format!("{name}.{}.tmp", std::process::id()));
    let (settings_tmp, profiles_tmp) = (tmp("settings.txt"), tmp("profiles.txt"));
    let (settings_to, profiles_to) = (dir.join("settings.txt"), dir.join("profiles.txt"));
    let mut staged = vec![];
    let mut stage = |tmp: &Path, bytes: &[u8]| {
        let mut f = std::fs::File::create_new(tmp)?;
        staged.push(tmp.to_path_buf());
        f.write_all(bytes).and_then(|()| f.sync_all())
    };
    let mut made_profiles = false;
    let done = (|| {
        if let Some(bytes) = &profiles {
            stage(&profiles_tmp, bytes)?;
        }
        stage(&settings_tmp, &settings)?;
        if profiles.is_some() {
            made_profiles = put(&profiles_tmp, &profiles_to)?;
        }
        put(&settings_tmp, &settings_to).map(|_| ())
    })();
    // those renamed are no longer under these names
    for t in staged {
        let _ = std::fs::remove_file(t);
    }
    if done.is_err() && made_profiles && matches!(settings_to.try_exists(), Ok(false)) {
        let _ = std::fs::remove_file(profiles_to);
    }
    done
}

/// profiles.txt beside the settings; none when there is no place for it, or when the settings
/// file itself has that name.
pub fn profiles_path() -> Option<PathBuf> {
    path().and_then(|p| beside(&p))
}

/// The code window's folder, `scripts` beside the settings; none as for the profiles.
pub fn scripts_path() -> Option<PathBuf> {
    path().filter(|p| !p.file_name().is_some_and(|n| n.eq_ignore_ascii_case("scripts"))).map(|p| p.with_file_name("scripts"))
}

/// The saved list, queue.json beside the settings; none as for the profiles.
pub fn queue_path() -> Option<PathBuf> {
    path().filter(|p| !p.file_name().is_some_and(|n| n.eq_ignore_ascii_case("queue.json"))).map(|p| p.with_file_name("queue.json"))
}

fn beside(settings: &Path) -> Option<PathBuf> {
    let taken = settings.file_name().is_some_and(|n| n.eq_ignore_ascii_case("profiles.txt"));
    (!taken).then(|| settings.with_file_name("profiles.txt"))
}

/// The options and where they are saved.
pub struct Loaded {
    pub options: Options,
    /// None when there is no place, or when the file cannot be read: defaults never go over it.
    pub save_to: Option<PathBuf>,
    pub off: Option<String>, // why it could not be read
}

pub fn load() -> Loaded {
    open(path())
}

fn open(path: Option<PathBuf>) -> Loaded {
    let (options, off) = match path.as_deref().map(std::fs::read_to_string) {
        Some(Ok(t)) => (parse(&t), None),
        Some(Err(e)) if e.kind() != io::ErrorKind::NotFound => (Options::default(), Some(format!("Cannot read settings.txt: {e}"))),
        _ => (Options::default(), None),
    };
    let save_to = path.filter(|_| off.is_none());
    Loaded { options, save_to, off }
}

/// Written beside it and renamed over it: a failure leaves the old file.
pub fn save(path: &Path, o: &Options) -> io::Result<()> {
    let mut tmp = path.as_os_str().to_owned();
    tmp.push(".new");
    let tmp = PathBuf::from(tmp);
    path.parent()
        .map_or(Ok(()), std::fs::create_dir_all)
        .and_then(|()| std::fs::File::create(&tmp))
        // the file is closed at the end of this, before the rename
        .and_then(|mut f| f.write_all(render(o).as_bytes()).and_then(|()| f.sync_all()))
        .and_then(|()| std::fs::rename(&tmp, path))
        .inspect_err(|_| {
            let _ = std::fs::remove_file(&tmp);
        })
}

fn codec_key(c: VideoCodec) -> &'static str {
    CODECS.iter().find(|(v, _)| *v == c).map_or("copy", |(_, k)| *k)
}

pub fn render(o: &Options) -> String {
    let mut s = String::new();
    let mut put = |k: &str, v: &str| s.push_str(&format!("{k}={v}\n"));
    put("mode", if o.mode == Mode::Extract { "extract" } else { "convert" });
    put("video", codec_key(o.video));
    put("audio", match o.audio {
        AudioCodec::Copy => "copy",
        AudioCodec::Opus => "opus",
        AudioCodec::Aac => "aac",
        AudioCodec::Flac => "flac",
    });
    put("bitrate", &o.bitrate.to_string());
    put("opus.rate", name(&RATES, o.opus_rate));
    put("aac.rate", name(&RATES, o.aac_rate));
    put("aac_level", &o.aac_level.to_string());
    put("flac_level", &o.flac_level.to_string());
    put("flac_bits", &o.flac_bits.to_string());
    put("audio_stereo", if o.stereo { "1" } else { "0" });
    put("volume", &match o.volume {
        Volume::Original => "original".to_string(),
        Volume::Normalize => "normalize".to_string(),
        Volume::Gain(db) => format!("{db:+}"),
    });
    put("opus.extra", &o.opus_extra);
    put("qaac.extra", &o.qaac_extra);
    put("container", if o.container == Container::Mp4 { "mp4" } else { "mkv" });
    put("rate", match o.rate {
        Rate::Keep => "keep",
        Rate::Convert => "convert",
        Rate::Speed => "speed",
    });
    put("rate_to", &format!("{}/{}", o.rate_to.0, o.rate_to.1));
    put("rate_pitch", if o.rate_pitch { "1" } else { "0" });
    put("out_dir", &o.out_dir);
    put("content", CONTENTS.iter().find(|(c, _)| *c == o.content).map_or("anime", |(_, k)| *k));
    put("auto_quality", if o.auto_quality { "1" } else { "0" });
    put("auto_update", if o.auto_update { "1" } else { "0" });
    for (c, key) in CODECS.iter().filter(|(c, _)| *c != VideoCodec::Copy) {
        let i = VideoCodec::ALL.iter().position(|v| v == c).unwrap_or(0);
        let v = &o.video_options[i];
        put(&format!("{key}.quality"), &v.quality.to_string());
        put(&format!("{key}.preset"), c.presets().get(v.preset).copied().unwrap_or(""));
        put(&format!("{key}.ten_bit"), if v.ten_bit { "1" } else { "0" });
        put(&format!("{key}.extra"), &v.extra);
    }
    let f = &o.filters;
    put("crop", name(&CROPS, f.crop));
    put("crop_px", &f.crop_px.map(|n| n.to_string()).join(","));
    put("rotate", name(&ROTATES, f.rotate));
    put("deint", name(&DEINTS, f.deint));
    put("field", name(&FIELDS, f.field));
    put("deblock", if f.deblock { "1" } else { "0" });
    put("deblock_strength", &f.deblock_strength.to_string());
    put("denoise", name(&DENOISES, f.denoise));
    put("denoise_strength", &f.denoise_strength.to_string());
    put("dehalo", if f.dehalo { "1" } else { "0" });
    put("dehalo_strength", &f.dehalo_strength.to_string());
    put("aa", name(&AAS, f.aa));
    put("aa_strength", &f.aa_strength.to_string());
    put("height", &f.height.to_string());
    put("kernel", name(&KERNELS, f.kernel));
    put("sharpen", if f.sharpen { "1" } else { "0" });
    put("sharpen_strength", &f.sharpen_strength.to_string());
    put("color", if f.grade.on { "1" } else { "0" });
    for ((key, _), value) in Grade::NAMES.iter().zip(f.grade.values) {
        put(&format!("color_{key}"), &value.to_string());
    }
    put("deband", name(&DEBANDS, f.deband));
    put("deband_strength", &f.deband_strength.to_string());
    put("grain", if f.grain { "1" } else { "0" });
    put("grain_strength", &f.grain_strength.to_string());
    put("sdr", if f.sdr { "1" } else { "0" });
    put("model", &f.model.as_ref().map_or_else(String::new, |p| p.to_string_lossy().into_owned()));
    put("model2", &f.model2.as_ref().map_or_else(String::new, |p| p.to_string_lossy().into_owned()));
    put("script", &f.script.as_ref().map_or_else(String::new, |p| p.to_string_lossy().into_owned()));
    put("order", &f.order.map(Row::key).join(","));
    s
}

/// What a profile keeps: the lines of `render` but for what is done to the files, where they go,
/// the updates and the other encoders' options.
pub fn render_profile(o: &Options) -> String {
    let own = codec_key(o.video);
    render(o)
        .split_inclusive('\n')
        .filter(|line| {
            let key = line.split_once('=').map_or("", |(k, _)| k);
            let other = key.split_once('.').is_some_and(|(c, _)| c != own && CODECS.iter().any(|(_, n)| *n == c));
            !matches!(key, "mode" | "out_dir" | "auto_update") && !other
        })
        .collect()
}

/// The options a profile gives: what it lacks is the default, never the current value, and what it
/// does not keep stays as it is.
pub fn apply_profile(text: &str, current: &Options) -> Options {
    let mut o = parse(text);
    // the slot of the profile's encoder, not of the current one
    let own = o.vo().clone();
    o.video_options = current.video_options.clone();
    *o.vo_mut() = own;
    o.mode = current.mode;
    o.out_dir = current.out_dir.clone();
    o.auto_update = current.auto_update;
    o
}

/// Without what a filter that is off leaves behind: it changes nothing.
fn comparable(mut o: Options) -> Options {
    if o.rate == Rate::Keep {
        o.rate_to = FRAME_RATES[0];
    }
    if o.rate != Rate::Speed {
        o.rate_pitch = false;
    }
    let d = Filters::default();
    let f = &mut o.filters;
    // the place of a row that is off changes nothing
    let mut order = f.rows();
    order.extend(Row::ALL.into_iter().filter(|r| !f.rows().contains(r)));
    f.order.copy_from_slice(&order);
    if !f.deblock {
        f.deblock_strength = d.deblock_strength;
    }
    if f.denoise == Denoise::Off {
        f.denoise_strength = d.denoise_strength;
    }
    if !f.dehalo {
        f.dehalo_strength = d.dehalo_strength;
    }
    if f.aa == Aa::Off {
        f.aa_strength = d.aa_strength;
    }
    if !f.sharpen {
        f.sharpen_strength = d.sharpen_strength;
    }
    if !f.grade.on {
        f.grade.values = d.grade.values;
    }
    if f.deband == Deband::Off {
        f.deband_strength = d.deband_strength;
    }
    if !f.grain {
        f.grain_strength = d.grain_strength;
    }
    if f.crop != Crop::Custom {
        f.crop_px = d.crop_px;
    }
    if f.height == 0 {
        f.kernel = d.kernel;
    }
    if !matches!(f.deint, Deint::Qtgmc | Deint::Ivtc) {
        f.field = d.field;
    }
    f.script_text = None;
    o
}

/// Whether choosing the profile would leave the options as they are.
pub fn matches_profile(text: &str, current: &Options) -> bool {
    comparable(apply_profile(text, current)) == comparable(current.clone())
}

/// `to` with what differs from `before` to `after`, line by line of `render`: the rest keeps its own values.
pub fn apply_changes(before: &Options, after: &Options, to: &Options) -> Options {
    change(before, after).apply(to)
}

/// What a choice brings along: set or shown together with it, so it goes with it even when the
/// source it was made on had it already. The first is the start of the choice's new line.
const LINKED: [(&str, &[&str]); 17] = [
    ("deblock=", &["deblock_strength"]),
    ("denoise=", &["denoise_strength"]),
    ("dehalo=", &["dehalo_strength"]),
    ("aa=", &["aa_strength"]),
    ("sharpen=", &["sharpen_strength"]),
    ("deband=", &["deband_strength"]),
    (
        "color=",
        &[
            "color_temperature",
            "color_tint",
            "color_shadow_temperature",
            "color_shadow_tint",
            "color_blacks",
            "color_whites",
            "color_gamma",
            "color_contrast",
            "color_saturation",
        ],
    ),
    ("grain=", &["grain_strength"]),
    ("deint=", &["field"]),
    ("height=", &["kernel"]),
    ("crop=", &["crop_px"]),
    ("rate=", &["rate_to", "rate_pitch"]),
    ("audio=opus", &["opus.rate", "bitrate"]),
    ("audio=aac", &["aac.rate", "aac_level", "bitrate"]),
    ("audio=flac", &["flac_level", "flac_bits"]),
    ("opus.rate=", &["bitrate"]),
    ("aac.rate=", &["bitrate", "aac_level"]),
];

/// A change of the options, found once and then given to any number of sources.
pub struct Change {
    lines: Vec<(usize, String)>, // of `render`: the place and the new line
    sides: [Option<u32>; 4],     // of a custom crop, each by itself
}

pub fn change(before: &Options, after: &Options) -> Change {
    let (old, new) = (render(before), render(after));
    let pairs: Vec<(&str, &str)> = old.lines().zip(new.lines()).collect();
    let chosen = || pairs.iter().filter(|(old, new)| old != new).map(|(_, new)| *new);
    let follows: Vec<&str> = LINKED.iter().filter(|(lead, _)| chosen().any(|l| l.starts_with(lead))).flat_map(|(_, f)| f.iter().copied()).collect();
    let cropped = chosen().any(|l| l.starts_with("crop="));
    let lines = pairs
        .iter()
        .enumerate()
        .filter(|(_, (old, new))| {
            let key = new.split_once('=').map_or("", |(k, _)| k);
            follows.contains(&key) || (old != new && key != "crop_px")
        })
        .map(|(i, (_, new))| (i, new.to_string()))
        .collect();
    let (old, new) = (before.filters.crop_px, after.filters.crop_px);
    let sides = std::array::from_fn(|i| (!cropped && old[i] != new[i]).then_some(new[i]));
    Change { lines, sides }
}

impl Change {
    pub fn apply(&self, to: &Options) -> Options {
        let mut o = if self.lines.is_empty() {
            to.clone()
        } else {
            let mut text: Vec<String> = render(to).lines().map(String::from).collect();
            for (i, line) in &self.lines {
                text[*i].clone_from(line);
            }
            parse(&text.join("\n"))
        };
        for (side, new) in o.filters.crop_px.iter_mut().zip(self.sides) {
            *side = new.unwrap_or(*side);
        }
        o
    }
}

/// Whether the two give the same files: what a profile keeps, without what is off, the mode and the folder.
pub fn same_result(a: &Options, b: &Options) -> bool {
    let of = |o: &Options| (render_profile(&comparable(o.clone())), o.mode, o.out_dir.clone());
    of(a) == of(b)
}

/// What decides how fast a job runs: only jobs that share it say something about each other's time.
pub fn speed_key(o: &Options) -> (Mode, VideoCodec, usize, Filters) {
    let o = comparable(o.clone());
    let preset = o.vo().preset;
    (o.mode, o.video, preset, o.filters)
}

/// Without the mark some editors put first: it would hide the first line's key.
fn without_bom(text: &str) -> &str {
    text.strip_prefix('\u{feff}').unwrap_or(text)
}

pub fn parse(text: &str) -> Options {
    let mut o = Options::default();
    let mut placebo = false;
    for line in without_bom(text).lines() {
        let Some((k, v)) = line.split_once('=') else { continue };
        let v = v.trim_end_matches('\r');
        match k.trim() {
            "mode" => match v {
                "convert" => o.mode = Mode::Convert,
                "extract" => o.mode = Mode::Extract,
                _ => {}
            },
            "video" => {
                if let Some((c, _)) = CODECS.iter().find(|(_, k)| *k == v) {
                    o.video = *c;
                }
            }
            "audio" => match v {
                "copy" => o.audio = AudioCodec::Copy,
                "opus" => o.audio = AudioCodec::Opus,
                "aac" => o.audio = AudioCodec::Aac,
                "flac" => o.audio = AudioCodec::Flac,
                _ => {}
            },
            "opus.rate" => set_rate(AudioCodec::Opus, v, &mut o.opus_rate),
            "aac.rate" => set_rate(AudioCodec::Aac, v, &mut o.aac_rate),
            "aac_level" => {
                if let Some(n) = v.parse().ok().filter(|n| AAC_LEVELS.contains(n)) {
                    o.aac_level = n;
                }
            }
            "flac_level" => {
                if let Some(n) = v.parse().ok().filter(|n| FLAC_LEVELS.contains(n)) {
                    o.flac_level = n;
                }
            }
            "flac_bits" => {
                if let Some(n) = v.parse().ok().filter(|n| FLAC_BITS.contains(n)) {
                    o.flac_bits = n;
                }
            }
            // before there was a choice of 24
            "flac_16" if v == "1" => o.flac_bits = 16,
            "audio_stereo" => flag(v, &mut o.stereo),
            "volume" => match v {
                "original" => o.volume = Volume::Original,
                "normalize" => o.volume = Volume::Normalize,
                _ => {
                    if let Some(g) = v.parse().ok().map(Volume::Gain).filter(|g| Volume::ALL.contains(g)) {
                        o.volume = g;
                    }
                }
            },
            "opus.extra" => o.opus_extra = v.to_string(),
            "qaac.extra" => o.qaac_extra = v.to_string(),
            "bitrate" => {
                if let Some(b) = v.parse().ok().filter(|b| BITRATES.contains(b)) {
                    o.bitrate = b;
                }
            }
            "container" => match v {
                "mkv" => o.container = Container::Mkv,
                "mp4" => o.container = Container::Mp4,
                _ => {}
            },
            "rate" => match v {
                "keep" => o.rate = Rate::Keep,
                "convert" => o.rate = Rate::Convert,
                "speed" => o.rate = Rate::Speed,
                _ => {}
            },
            "rate_to" => {
                if let Some(r) = FRAME_RATES.into_iter().find(|r| v == format!("{}/{}", r.0, r.1)) {
                    o.rate_to = r;
                }
            }
            "rate_pitch" => flag(v, &mut o.rate_pitch),
            "out_dir" => o.out_dir = v.to_string(),
            "content" => {
                if let Some((c, _)) = CONTENTS.iter().find(|(_, k)| *k == v) {
                    o.content = *c;
                }
            }
            "auto_quality" => match v {
                "1" => o.auto_quality = true,
                "0" => o.auto_quality = false,
                _ => {}
            },
            "auto_update" => match v {
                "1" => o.auto_update = true,
                "0" => o.auto_update = false,
                _ => {}
            },
            "crop" => set(&CROPS, v, &mut o.filters.crop),
            "crop_px" => {
                let px: Vec<u32> = v.split(',').filter_map(|n| n.parse().ok()).filter(|n| *n <= CROP_MAX && n % 2 == 0).collect();
                match <[u32; 4]>::try_from(px) {
                    Ok(px) if v.split(',').count() == 4 => o.filters.crop_px = px,
                    _ => {}
                }
            }
            "rotate" => set(&ROTATES, v, &mut o.filters.rotate),
            "deint" => set(&DEINTS, v, &mut o.filters.deint),
            "field" => set(&FIELDS, v, &mut o.filters.field),
            "deblock" => flag(v, &mut o.filters.deblock),
            "deblock_strength" => number(v, &mut o.filters.deblock_strength),
            "denoise" => set(&DENOISES, v, &mut o.filters.denoise),
            "denoise_strength" => number(v, &mut o.filters.denoise_strength),
            "dehalo" => flag(v, &mut o.filters.dehalo),
            "dehalo_strength" => number(v, &mut o.filters.dehalo_strength),
            "aa" => set(&AAS, v, &mut o.filters.aa),
            "aa_strength" => number(v, &mut o.filters.aa_strength),
            "height" => {
                if let Some(h) = v.parse().ok().filter(|h| HEIGHTS.contains(h)) {
                    o.filters.height = h;
                }
            }
            "kernel" => set(&KERNELS, v, &mut o.filters.kernel),
            "sharpen" => flag(v, &mut o.filters.sharpen),
            "sharpen_strength" => number(v, &mut o.filters.sharpen_strength),
            "color" => flag(v, &mut o.filters.grade.on),
            "deband" => {
                placebo = v == "placebo";
                set(&DEBANDS, if placebo { "f3k" } else { v }, &mut o.filters.deband);
            }
            "deband_strength" => number(v, &mut o.filters.deband_strength),
            "grain" => flag(v, &mut o.filters.grain),
            "grain_strength" => number(v, &mut o.filters.grain_strength),
            "sdr" => flag(v, &mut o.filters.sdr),
            "model" => o.filters.model = Some(PathBuf::from(v)).filter(|p| p.is_absolute()),
            "model2" => o.filters.model2 = Some(PathBuf::from(v)).filter(|p| p.is_absolute()),
            "script" => o.filters.script = Some(PathBuf::from(v)).filter(|p| p.is_absolute()),
            "order" => {
                let names: Vec<&str> = v.split(',').collect();
                let mut rows: Vec<Row> = names.iter().filter_map(|n| Row::ALL.into_iter().find(|r| r.key() == *n)).collect();
                // from before the second model: it goes right after the first
                let old = names.len() == 6 && !rows.contains(&Row::Model2);
                if old {
                    rows.push(Row::Model2);
                }
                if (old || names.len() == 7) && Row::ALL.iter().all(|r| rows.contains(r)) {
                    o.filters.order.copy_from_slice(&rows);
                    if old {
                        follow_model(&mut o.filters.order);
                    }
                }
            }
            key if key.starts_with("color_") => {
                let i = Grade::NAMES.iter().position(|(k, _)| key.strip_prefix("color_") == Some(*k));
                if let (Some(i), Some(n)) = (i, v.parse().ok().filter(|n| (-100..=100).contains(n))) {
                    o.filters.grade.values[i] = n;
                }
            }
            key => {
                let Some((name, field)) = key.split_once('.') else { continue };
                let Some((c, _)) = CODECS.iter().find(|(c, n)| *n == name && *c != VideoCodec::Copy) else { continue };
                let i = VideoCodec::ALL.iter().position(|x| x == c).unwrap_or(0);
                let vo = &mut o.video_options[i];
                match field {
                    "quality" => {
                        let (lo, hi) = c.quality_range();
                        if let Some(q) = v.parse().ok().filter(|q| (lo..=hi).contains(q)) {
                            vo.quality = q;
                        }
                    }
                    "preset" => {
                        if let Some(p) = c.presets().iter().position(|p| *p == v) {
                            vo.preset = p;
                        }
                    }
                    "ten_bit" => match v {
                        "1" => vo.ten_bit = c.ten_bit_ok(),
                        "0" => vo.ten_bit = false,
                        _ => {}
                    },
                    "extra" => vo.extra = v.to_string(),
                    _ => {}
                }
            }
        }
    }
    // only now: the strength may come before its method
    if placebo {
        o.filters.deband_strength = from_placebo(o.filters.deband_strength);
    }
    check_strengths(&mut o.filters);
    if o.filters.model.is_none() {
        o.filters.model = o.filters.model2.take();
    }
    o
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_encoder_slot_survives_a_round_trip() {
        let mut o = Options::default();
        for (i, c) in VideoCodec::ALL.into_iter().enumerate().filter(|(_, c)| *c != VideoCodec::Copy) {
            let v = &mut o.video_options[i];
            v.quality = c.quality_range().0 + i as i32;
            v.preset = c.presets().len() - 1;
            v.ten_bit = !v.ten_bit && c.ten_bit_ok();
            v.extra = format!("--slot {i}");
        }
        assert_eq!(parse(&render(&o)), o);
    }

    #[test]
    fn a_change_reaches_the_others_field_by_field() {
        let before = Options { video: VideoCodec::X264, ..Options::default() };
        let mut after = before.clone();
        after.filters.sharpen = true;
        let mut other = Options { video: VideoCodec::X265, ..Options::default() };
        other.filters.height = 720;
        other.vo_mut().quality = 30;
        let got = apply_changes(&before, &after, &other);
        let mut expected = other.clone();
        expected.filters.sharpen = true;
        assert_eq!(got, expected);
        // no change, nothing lost
        other.filters.script_text = Some(b"clip".to_vec().into());
        assert_eq!(apply_changes(&before, &before, &other), other);
    }

    #[test]
    fn linked_lines_and_crop_sides_go_as_they_should() {
        // every name in the table is a line there is
        let text = render(&Options::default());
        for (lead, follows) in LINKED {
            let has = |k: &str| text.lines().any(|l| l.starts_with(k));
            assert!(has(&lead[..=lead.find('=').unwrap()]), "{lead}");
            assert!(follows.iter().all(|f| has(&format!("{f}="))), "{lead}");
        }
        // the method brings its strength, the same as before or not
        let base = Options::default();
        let mut after = base.clone();
        after.filters.sharpen = true;
        let mut other = base.clone();
        other.filters.sharpen_strength = if base.filters.sharpen_strength == 1 { 2 } else { 1 };
        assert_ne!(other.filters.sharpen_strength, base.filters.sharpen_strength);
        assert_eq!(apply_changes(&base, &after, &other).filters.sharpen_strength, after.filters.sharpen_strength);
        // one side of a crop leaves the other sides alone
        let mut base = Options::default();
        base.filters.crop = Crop::Custom;
        let mut after = base.clone();
        after.filters.crop_px[0] = 8;
        let mut other = base.clone();
        other.filters.crop_px = [2, 4, 6, 10];
        assert_eq!(apply_changes(&base, &after, &other).filters.crop_px, [8, 4, 6, 10]);
    }

    #[test]
    fn what_changes_no_file_is_the_same_result() {
        let a = Options { video: VideoCodec::X264, ..Options::default() };
        let mut b = a.clone();
        b.auto_update = !a.auto_update;
        b.video_options[VideoCodec::ALL.iter().position(|c| *c == VideoCodec::X265).unwrap()].quality = 40;
        b.filters.sharpen_strength = 3;
        assert!(same_result(&a, &b));
        b.vo_mut().quality = 40;
        assert!(!same_result(&a, &b));
        let b = Options { out_dir: "out".into(), ..a.clone() };
        assert!(!same_result(&a, &b));
    }

    #[test]
    fn the_options_survive_a_round_trip() {
        let mut o = Options { mode: Mode::Extract, video: VideoCodec::X265, audio: AudioCodec::Opus, ..Options::default() };
        o.bitrate = 256;
        o.opus_rate = RateMode::Cbr;
        o.aac_rate = RateMode::Abr;
        o.aac_level = 118;
        (o.flac_level, o.flac_bits) = (10, 24);
        o.stereo = true;
        o.volume = Volume::Gain(-3);
        o.opus_extra = "--framesize 40".into();
        o.qaac_extra = "--tvbr=91".into();
        o.container = Container::Mp4;
        (o.rate, o.rate_to, o.rate_pitch) = (Rate::Speed, (25, 1), true);
        o.out_dir = "D:\\Out dir".into();
        o.content = Content::Grain;
        o.auto_quality = true;
        o.auto_update = false;
        o.vo_mut().quality = 17;
        o.vo_mut().preset = 8;
        o.vo_mut().ten_bit = false;
        o.vo_mut().extra = "--aq-mode 3 --x=y".into();
        o.filters = Filters {
            crop: Crop::Custom,
            crop_px: [2, 140, 0, 2000],
            rotate: Rotate::Half,
            deint: Deint::Ivtc,
            field: Field::Bottom,
            deblock: true,
            deblock_strength: 58,
            denoise: Denoise::Bm3d,
            denoise_strength: 200,
            dehalo: true,
            dehalo_strength: 1,
            aa: Aa::Eedi3,
            aa_strength: 100,
            height: 576,
            kernel: Kernel::Sharp,
            sharpen: true,
            sharpen_strength: 20,
            grade: Grade { on: true, values: [-100, 100, 1, -1, 25, -25, 50, -50, 7] },
            deband: Deband::F3k,
            deband_strength: 400,
            grain: true,
            grain_strength: 7,
            model: Some(std::env::temp_dir().join("my model.onnx")),
            model2: Some(std::env::temp_dir().join("my second model.onnx")),
            script: Some(std::env::temp_dir().join("my script.vpy")),
            script_text: None,
            sdr: true,
            order: [Row::Sharpen, Row::Resize, Row::Model2, Row::Model, Row::Aa, Row::Dehalo, Row::Denoise],
        };
        assert_eq!(parse(&render(&o)), o);
        for (rotate, _) in ROTATES {
            o.filters.rotate = rotate;
            assert_eq!(parse(&render(&o)), o);
        }
        for (audio, rate, volume) in [(AudioCodec::Aac, RateMode::Vbr, Volume::Normalize), (AudioCodec::Flac, RateMode::Cvbr, Volume::Gain(12))] {
            (o.audio, o.opus_rate, o.aac_rate, o.volume) = (audio, rate, rate, volume);
            assert_eq!(parse(&render(&o)), o);
        }
        // opusenc has no ABR
        assert_eq!(parse("opus.rate=abr\naac.rate=x\naac_level=110\nflac_level=12\nflac_bits=20\nflac_16=x\nvolume=+4\naudio_stereo=yes"), Options::default());
        assert_eq!((parse("flac_16=1").flac_bits, parse("flac_16=0").flac_bits), (16, 0));
    }

    #[test]
    fn unknown_frame_rate_values_are_refused() {
        for text in ["rate=double", "rate_to=12/1", "rate_to=25", "rate_to=25/1/1", "rate_to=a/b", "rate_to="] {
            assert_eq!(parse(text), Options::default(), "{text}");
        }
    }

    #[test]
    fn filter_values_out_of_range_fall_back_to_the_defaults() {
        let text = "crop=half\ncrop_px=2,3,4,6\ndeint=yadif\nfield=both\ndenoise=nlmeans\ndenoise_strength=101\ndehalo=yes\n\
                    dehalo_strength=0\naa_strength=101\nheight=700\nkernel=x\ndeband_strength=513\ngrain_strength=-1\ndeblock_strength=59\nsharpen_strength=21\n\
                    color=yes\ncolor_tint=101\ncolor_gamma=-101\ncolor_blacks=x\ncolor_hue=1\n";
        let expected = Filters { denoise: Denoise::Nlmeans, denoise_strength: 20, ..Filters::default() };
        assert_eq!(parse(text).filters, expected);
        assert_eq!(parse("crop_px=2,4,6").filters, Filters::default());
        // the automatic choice of older versions
        assert_eq!(parse("deint=auto").filters, Filters::default());
        assert_eq!(parse("crop_px=2,4,6,2002").filters, Filters::default());
        // the method may come after its strength
        assert_eq!(parse("denoise_strength=150\ndenoise=dfttest").filters.denoise_strength, 150);
    }

    #[test]
    fn an_order_that_is_not_the_six_rows_is_the_default() {
        for text in [
            "order=sharpen,resize,model,aa,dehalo",
            "order=sharpen,resize,model,aa,dehalo,dehalo",
            "order=sharpen,resize,model,aa,dehalo,denoise,denoise",
            "order=sharpen,resize,model,aa,dehalo,grain",
            "order=sharpen,resize,model2,aa,dehalo,denoise",
            "order=sharpen,resize,model,aa,dehalo,denoise,denoise,model2",
            "order=",
            "height=720",
        ] {
            assert_eq!(parse(text).filters.order, Row::ALL, "{text}");
        }
        assert_eq!(parse("order=resize,denoise,dehalo,aa,model,sharpen\r").filters.order[..2], [Row::Resize, Row::Denoise]);
        // from before the second model: it is right after the first
        assert_eq!(parse("order=model,sharpen,resize,denoise,dehalo,aa").filters.order, [Row::Model, Row::Model2, Row::Sharpen, Row::Resize, Row::Denoise, Row::Dehalo, Row::Aa]);
        assert_eq!(parse("order=model2,denoise,dehalo,aa,model,resize,sharpen").filters.order[0], Row::Model2);
    }

    #[test]
    fn a_second_model_alone_is_the_first() {
        let path = std::env::temp_dir().join("b.onnx");
        let o = parse(&format!("model2={}", path.display()));
        assert_eq!((o.filters.model, o.filters.model2), (Some(path), None));
    }

    #[test]
    fn a_profile_minds_the_order_of_the_rows_in_use_only() {
        let mut o = Options { video: VideoCodec::X264, ..Options::default() };
        (o.filters.height, o.filters.sharpen) = (720, true);
        let text = render_profile(&o);
        o.filters.move_row(Row::Denoise, Row::Sharpen);
        assert!(matches_profile(&text, &o));
        o.filters.move_row(Row::Sharpen, Row::Resize);
        assert!(!matches_profile(&text, &o));
    }

    #[test]
    fn an_old_placebo_choice_loads_as_f3kdb() {
        for (old, new) in [(10, 96), (20, 160), (25, 195), (40, 300), (55, 350), (100, 512)] {
            for text in [format!("deband=placebo\ndeband_strength={old}"), format!("deband_strength={old}\ndeband=placebo")] {
                let f = parse(&text).filters;
                assert_eq!((f.deband, f.deband_strength), (Deband::F3k, new), "{text}");
                assert_eq!(apply_profile(&text, &Options::default()).filters, f, "{text}");
            }
        }
        for text in ["deband=placebo\ndeband_strength=101", "deband=placebo\ndeband_strength=x", "deband=placebo"] {
            assert_eq!(parse(text).filters.deband_strength, 255, "{text}");
        }
        assert_eq!(parse("deband=f3k\ndeband_strength=96").filters.deband_strength, 96);
        let saved = render(&parse("deband=placebo\ndeband_strength=40"));
        assert!(saved.contains("deband=f3k\ndeband_strength=300\n") && !saved.contains("deband=placebo"), "{saved}");
    }

    #[test]
    fn presets_are_saved_by_name() {
        let mut o = Options { video: VideoCodec::X265, ..Options::default() };
        o.vo_mut().preset = 7;
        assert!(render(&o).contains("x265.preset=slower\n"));
        let p = parse("x265.preset=veryslow\nsvtav1.preset=9\nnvencav1.preset=P1");
        assert_eq!(p.video_options[2].preset, 8);
        assert_eq!(p.video_options[3].preset, 9);
        assert_eq!(p.video_options[6].preset, 0);
    }

    #[test]
    fn the_hardware_encoders_keep_their_choices() {
        let mut o = Options::default();
        for c in VideoCodec::ALL.into_iter().filter(|c| c.hardware()) {
            o.video = c;
            o.vo_mut().quality = 33;
            o.vo_mut().preset = 1;
            o.vo_mut().ten_bit = false;
            o.vo_mut().extra = "-g 48".into();
            assert_eq!(parse(&render(&o)), o, "{c:?}");
        }
        for (c, key) in [(VideoCodec::NvencH264, "nvench264"), (VideoCodec::AmfH264, "amfh264"), (VideoCodec::QsvH264, "qsvh264"), (VideoCodec::VtH264, "vth264")] {
            let p = parse(&format!("video={key}\n{key}.ten_bit=1\n{key}.quality=52"));
            assert_eq!((p.video, p.vo().ten_bit, p.vo().quality), (c, false, c.defaults().quality));
        }
        assert!(parse("video=qsvhevc\nqsvhevc.ten_bit=1").vo().ten_bit);
        assert!(parse("video=vthevc\nvthevc.ten_bit=1").vo().ten_bit);
    }

    #[test]
    fn unknown_or_invalid_values_fall_back_to_the_defaults() {
        let text = "mode=sideways\nvideo=vp9\nbitrate=161\ncontainer=avi\ncontent=cartoon\nauto_quality=maybe\nauto_update=maybe\nx264.quality=99\nx264.preset=nope\nx264.ten_bit=maybe\n\
                    bogus=1\nno equals sign\nx265.nothing=3\ncopy.quality=3\n";
        assert_eq!(parse(text), Options::default());
        assert_eq!(parse(""), Options::default());
    }

    #[test]
    fn old_files_keep_their_values_and_get_the_new_defaults() {
        let p = parse("video=x264\nx264.quality=18\nx264.preset=slow\n");
        assert_eq!((p.vo().quality, p.vo().preset), (18, 6));
        assert_eq!((p.content, p.auto_quality), (Content::Anime, false));
        assert_eq!(parse("content=film\nauto_quality=0").content, Content::Film);
        assert!(p.auto_update);
        assert!(!parse("auto_update=0").auto_update);
    }

    #[test]
    fn a_valid_value_next_to_invalid_ones_is_kept() {
        let p = parse("video=svtav1\nbitrate=x\nsvtav1.quality=33\r\n");
        assert_eq!(p.video, VideoCodec::SvtAv1);
        assert_eq!(p.bitrate, Options::default().bitrate);
        assert_eq!(p.vo().quality, 33);
    }

    #[test]
    fn a_profile_brings_back_its_options_for_every_encoder() {
        for c in VideoCodec::ALL {
            let mut o = Options { video: c, audio: AudioCodec::Opus, content: Content::Film, ..Options::default() };
            o.bitrate = 256;
            o.opus_rate = RateMode::Cbr;
            o.aac_rate = RateMode::Abr;
            o.aac_level = 118;
            (o.flac_level, o.flac_bits) = (5, 16);
            o.stereo = true;
            o.volume = Volume::Gain(-3);
            o.opus_extra = "--framesize 40".into();
            o.qaac_extra = "--tvbr=91".into();
            o.container = Container::Mp4;
            o.auto_quality = true;
            o.filters = Filters {
                crop: Crop::Custom,
                crop_px: [2, 140, 0, 2000],
                rotate: Rotate::Left,
                deint: Deint::Ivtc,
                field: Field::Bottom,
                deblock: true,
                deblock_strength: 58,
                denoise: Denoise::Bm3d,
                denoise_strength: 200,
                dehalo: true,
                dehalo_strength: 1,
                aa: Aa::Eedi3,
                aa_strength: 100,
                height: 576,
                kernel: Kernel::Sharp,
                sharpen: true,
                sharpen_strength: 20,
                grade: Grade { on: true, values: [-100, 100, 1, -1, 25, -25, 50, -50, 7] },
                deband: Deband::F3k,
                deband_strength: 400,
                grain: true,
                grain_strength: 7,
                model: Some(std::env::temp_dir().join("my model.onnx")),
                model2: Some(std::env::temp_dir().join("my second model.onnx")),
                script: Some(std::env::temp_dir().join("my script.vpy")),
                script_text: None,
                sdr: true,
                order: [Row::Resize, Row::Denoise, Row::Dehalo, Row::Aa, Row::Model, Row::Model2, Row::Sharpen],
            };
            if c != VideoCodec::Copy {
                o.vo_mut().quality = c.quality_range().0;
                o.vo_mut().preset = 1;
                o.vo_mut().ten_bit = false;
                o.vo_mut().extra = "-x 1".into();
            }
            let mut current = Options { mode: Mode::Extract, out_dir: "D:\\Out".into(), auto_update: false, ..Options::default() };
            current.video_options.iter_mut().for_each(|v| v.extra = "mine".into());
            let mut expected = o.clone();
            (expected.mode, expected.out_dir, expected.auto_update) = (Mode::Extract, "D:\\Out".into(), false);
            expected.video_options = current.video_options.clone();
            *expected.vo_mut() = o.vo().clone();
            let text = render_profile(&o);
            assert_eq!(apply_profile(&text, &current), expected, "{c:?}");
            assert!(!text.lines().any(|l| ["mode=", "out_dir=", "auto_update="].iter().any(|k| l.starts_with(k))));
            let encoders = CODECS.iter().filter(|(v, k)| *v != c && text.lines().any(|l| l.starts_with(&format!("{k}."))));
            assert_eq!(encoders.count(), 0, "{c:?}");
        }
    }

    #[test]
    fn a_profile_takes_the_slot_of_its_own_encoder_and_the_defaults_for_what_it_lacks() {
        let mut current = Options { video: VideoCodec::X265, audio: AudioCodec::Aac, bitrate: 256, stereo: true, ..Options::default() };
        current.vo_mut().quality = 20;
        current.filters.grain = true;
        let o = apply_profile("video=x264\nx264.quality=18\n", &current);
        assert_eq!((o.video, o.vo().quality), (VideoCodec::X264, 18));
        assert_eq!(o.video_options[2], current.video_options[2]);
        assert_eq!((o.audio, o.bitrate, o.stereo, o.filters), (AudioCodec::Copy, 160, false, Filters::default()));
    }

    #[test]
    fn what_a_filter_that_is_off_leaves_behind_still_matches() {
        let mut o = Options { video: VideoCodec::X264, ..Options::default() };
        let text = render_profile(&o);
        let f = &mut o.filters;
        (f.denoise_strength, f.dehalo_strength, f.aa_strength, f.deband_strength, f.grain_strength) = (55, 55, 55, 55, 55);
        f.deblock_strength = 55;
        f.sharpen_strength = 15;
        f.grade.values = [5; 9];
        (f.crop_px, f.kernel, f.field) = ([2; 4], Kernel::Sharp, Field::Top);
        f.script_text = Some(b"x".to_vec().into());
        assert!(matches_profile(&text, &o));
        o.filters.denoise = Denoise::Dfttest;
        assert!(!matches_profile(&text, &o));
        let text = render_profile(&o);
        assert!(matches_profile(&text, &o));
        o.filters.denoise_strength = 56;
        assert!(!matches_profile(&text, &o));
        // each of the others: turned on, then a value it uses changed
        let cases: [(fn(&mut Filters), fn(&mut Filters)); 10] = [
            (|f| f.sharpen = true, |f| f.sharpen_strength = 16),
            (|f| f.deblock = true, |f| f.deblock_strength = 56),
            (|f| f.dehalo = true, |f| f.dehalo_strength = 56),
            (|f| f.aa = Aa::Nnedi3, |f| f.aa_strength = 56),
            (|f| f.deband = Deband::F3k, |f| f.deband_strength = 56),
            (|f| f.grade.on = true, |f| f.grade.values[Grade::SATURATION] = 10),
            (|f| f.grain = true, |f| f.grain_strength = 56),
            (|f| f.crop = Crop::Custom, |f| f.crop_px = [4; 4]),
            (|f| f.height = 720, |f| f.kernel = Kernel::Soft),
            (|f| f.deint = Deint::Qtgmc, |f| f.field = Field::Bottom),
        ];
        for (on, change) in cases {
            let mut o = o.clone();
            on(&mut o.filters);
            let text = render_profile(&o);
            assert!(matches_profile(&text, &o));
            change(&mut o.filters);
            assert!(!matches_profile(&text, &o));
        }
    }

    #[test]
    fn the_profiles_are_beside_the_settings() {
        let dir = std::env::temp_dir();
        assert_eq!(beside(&dir.join("settings.txt")), Some(dir.join("profiles.txt")));
        assert_eq!(beside(&dir.join("profiles.txt")), None);
    }

    /// Empty folders of one test: the exe's, the old place's and one that stands for the temp folder.
    struct Places {
        root: PathBuf,
        exe: PathBuf,
        old: PathBuf,
        temp: PathBuf,
    }

    impl Places {
        fn new(test: &str) -> Places {
            let root = std::env::temp_dir().join(format!("synmux-settings-{}-{test}", std::process::id()));
            let p = Places { exe: root.join("app"), old: root.join("old"), temp: root.join("temp"), root };
            for d in [&p.exe, &p.old, &p.temp] {
                std::fs::create_dir_all(d).unwrap();
            }
            p
        }

        fn usual(&self) -> PathBuf {
            self.old.join("settings.txt")
        }

        fn choose(&self) -> PathBuf {
            choose(&self.exe, &self.temp, Some(self.usual()), Some(&self.root), move_noreplace).unwrap()
        }

        fn write_old(&self) {
            std::fs::write(self.usual(), OLD).unwrap();
            std::fs::write(self.old.join("profiles.txt"), OLD_PROFILES).unwrap();
        }

        fn assert_old_unchanged(&self) {
            assert_eq!(std::fs::read(self.usual()).unwrap(), OLD);
            assert_eq!(std::fs::read(self.old.join("profiles.txt")).unwrap(), OLD_PROFILES);
        }
    }

    impl Drop for Places {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.root);
        }
    }

    const OLD: &[u8] = b"\xef\xbb\xbfvideo=x265\r\nunknown=kept\r\n";
    const OLD_PROFILES: &[u8] = b"[Mine]\r\nvideo=x264\r\n";
    const BOTH: [&str; 2] = ["profiles.txt", "settings.txt"];

    /// The names in a folder, sorted.
    fn files(dir: &Path) -> Vec<String> {
        let mut names: Vec<String> =
            std::fs::read_dir(dir).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
        names.sort();
        names
    }

    fn set_readonly(path: &Path, on: bool) {
        let mut perm = std::fs::metadata(path).unwrap().permissions();
        perm.set_readonly(on);
        std::fs::set_permissions(path, perm).unwrap();
    }

    #[test]
    fn with_nothing_old_an_empty_settings_file_is_made_beside_the_exe() {
        let p = Places::new("nothing");
        assert_eq!(p.choose(), p.exe.join("settings.txt"));
        assert_eq!(files(&p.exe), ["settings.txt"]);
        assert_eq!(std::fs::read(p.exe.join("settings.txt")).unwrap(), b"");
        assert!(files(&p.old).is_empty());
    }

    #[test]
    fn the_old_files_are_copied_as_they_are() {
        let p = Places::new("copied");
        p.write_old();
        assert_eq!(p.choose(), p.exe.join("settings.txt"));
        assert_eq!(files(&p.exe), BOTH);
        assert_eq!(std::fs::read(p.exe.join("settings.txt")).unwrap(), OLD);
        assert_eq!(std::fs::read(p.exe.join("profiles.txt")).unwrap(), OLD_PROFILES);
        p.assert_old_unchanged();
    }

    #[test]
    fn old_profiles_are_copied_without_old_settings() {
        let p = Places::new("profiles");
        std::fs::write(p.old.join("profiles.txt"), OLD_PROFILES).unwrap();
        assert_eq!(p.choose(), p.exe.join("settings.txt"));
        assert_eq!(files(&p.exe), BOTH);
        assert_eq!(std::fs::read(p.exe.join("profiles.txt")).unwrap(), OLD_PROFILES);
    }

    #[test]
    fn settings_beside_the_exe_win_and_nothing_is_written() {
        let p = Places::new("wins");
        p.write_old();
        let here = p.exe.join("settings.txt");
        std::fs::write(&here, "video=copy\n").unwrap();
        set_readonly(&here, true);
        // no rename is tried, so a folder that cannot be written makes no difference
        let got = choose(&p.exe, &p.temp, Some(p.usual()), Some(&p.root), |_, _| panic!("nothing is moved"));
        assert_eq!(got, Some(here.clone()));
        assert_eq!(files(&p.exe), ["settings.txt"]);
        // a save that fails leaves it, and no temporary file
        #[cfg(windows)]
        assert!(save(&here, &Options::default()).is_err());
        assert_eq!(std::fs::read(&here).unwrap(), b"video=copy\n");
        assert_eq!(files(&p.exe), ["settings.txt"]);
        set_readonly(&here, false);
    }

    #[test]
    fn a_folder_that_takes_no_files_leaves_the_old_place() {
        let p = Places::new("nowhere");
        p.write_old();
        assert_eq!(choose(&p.exe.join("missing"), &p.temp, Some(p.usual()), Some(&p.root), move_noreplace), Some(p.usual()));
        p.assert_old_unchanged();
    }

    #[test]
    fn profiles_beside_the_exe_are_kept() {
        let p = Places::new("kept");
        p.write_old();
        std::fs::write(p.exe.join("profiles.txt"), "[Here]\n").unwrap();
        assert_eq!(p.choose(), p.exe.join("settings.txt"));
        assert_eq!(files(&p.exe), BOTH);
        assert_eq!(std::fs::read(p.exe.join("profiles.txt")).unwrap(), b"[Here]\n");
    }

    #[test]
    fn an_interrupted_move_is_finished() {
        let p = Places::new("resume");
        p.write_old();
        std::fs::write(p.exe.join("profiles.txt"), OLD_PROFILES).unwrap();
        assert_eq!(p.choose(), p.exe.join("settings.txt"));
        assert_eq!(files(&p.exe), BOTH);
        assert_eq!(std::fs::read(p.exe.join("settings.txt")).unwrap(), OLD);
    }

    #[test]
    fn a_file_that_turns_up_before_its_rename_wins() {
        for first in BOTH {
            let p = Places::new(&format!("turns-up-{first}"));
            p.write_old();
            let got = choose(&p.exe, &p.temp, Some(p.usual()), Some(&p.root), |from, to| {
                if to.file_name().is_some_and(|n| n == first) {
                    std::fs::write(to, "theirs").unwrap();
                }
                move_noreplace(from, to)
            });
            assert_eq!(got, Some(p.exe.join("settings.txt")));
            assert_eq!(files(&p.exe), BOTH);
            assert_eq!(std::fs::read(p.exe.join(first)).unwrap(), b"theirs");
            p.assert_old_unchanged();
        }
    }

    #[test]
    fn a_read_only_old_file_gives_a_copy_that_can_be_saved() {
        let p = Places::new("read-only");
        p.write_old();
        set_readonly(&p.usual(), true);
        let here = p.choose();
        assert_eq!(here, p.exe.join("settings.txt"));
        save(&here, &Options::default()).unwrap();
        assert_eq!(std::fs::read_to_string(&here).unwrap(), render(&Options::default()));
        assert_eq!(files(&p.exe), BOTH);
        p.assert_old_unchanged();
        set_readonly(&p.usual(), false);
    }

    #[test]
    fn a_failed_second_rename_leaves_nothing_behind() {
        let p = Places::new("second");
        p.write_old();
        let got = choose(&p.exe, &p.temp, Some(p.usual()), Some(&p.root), |from, to| {
            if to.ends_with("settings.txt") {
                return Err(io::Error::other("no"));
            }
            move_noreplace(from, to)
        });
        assert_eq!(got, Some(p.usual()));
        assert!(files(&p.exe).is_empty());
        p.assert_old_unchanged();
    }

    #[test]
    fn an_old_place_that_cannot_be_reached_is_not_taken_for_an_empty_one() {
        let p = Places::new("unreachable");
        let away = p.root.join("away");
        let usual = away.join("Synmux").join("settings.txt");
        assert_eq!(choose(&p.exe, &p.temp, Some(usual.clone()), Some(&away), move_noreplace), Some(usual.clone()));
        assert!(files(&p.exe).is_empty());
        // the XDG folders need not be there
        assert_eq!(choose(&p.exe, &p.temp, Some(usual), None, move_noreplace), Some(p.exe.join("settings.txt")));
        assert_eq!(files(&p.exe), ["settings.txt"]);
    }

    #[test]
    fn old_profiles_that_cannot_be_read_keep_the_old_place() {
        let p = Places::new("bad-profiles");
        std::fs::write(p.usual(), OLD).unwrap();
        std::fs::create_dir(p.old.join("profiles.txt")).unwrap();
        assert_eq!(p.choose(), p.usual());
        assert!(files(&p.exe).is_empty());
    }

    #[test]
    fn a_failed_move_keeps_the_profiles_that_were_there() {
        let p = Places::new("there");
        p.write_old();
        std::fs::write(p.exe.join("profiles.txt"), "[Here]\n").unwrap();
        let got = choose(&p.exe, &p.temp, Some(p.usual()), Some(&p.root), |from, to| {
            if to.ends_with("settings.txt") {
                return Err(io::Error::other("no"));
            }
            move_noreplace(from, to)
        });
        assert_eq!(got, Some(p.usual()));
        assert_eq!(files(&p.exe), ["profiles.txt"]);
        assert_eq!(std::fs::read(p.exe.join("profiles.txt")).unwrap(), b"[Here]\n");
    }

    #[test]
    fn the_settings_are_put_last() {
        let p = Places::new("order");
        p.write_old();
        let order = std::cell::RefCell::new(vec![]);
        choose(&p.exe, &p.temp, Some(p.usual()), Some(&p.root), |from, to| {
            order.borrow_mut().push(to.file_name().unwrap().to_string_lossy().into_owned());
            move_noreplace(from, to)
        });
        assert_eq!(order.into_inner(), BOTH);
    }

    #[test]
    fn looking_reads_what_the_window_would_and_makes_nothing() {
        let p = Places::new("look");
        p.write_old();
        let look = || look(&p.exe, &p.temp, Some(p.usual()));
        let (old, here) = (p.old.join("profiles.txt"), p.exe.join("profiles.txt"));
        assert_eq!(look(), (Some(p.usual()), Some(old.clone())));
        assert!(files(&p.exe).is_empty());
        // profiles.txt alone beside the exe wins over the old one
        std::fs::write(&here, "[Here]\n").unwrap();
        assert_eq!(look(), (Some(p.usual()), Some(here.clone())));
        assert_eq!(files(&p.exe), ["profiles.txt"]);
        std::fs::remove_file(&here).unwrap();
        std::fs::write(p.exe.join("settings.txt"), "video=copy\n").unwrap();
        assert_eq!(look(), (Some(p.exe.join("settings.txt")), Some(here)));
        assert_eq!(files(&p.exe), ["settings.txt"]);
        assert_eq!(super::look(&p.exe, &p.root, Some(p.usual())), (Some(p.usual()), Some(old)));
        p.assert_old_unchanged();
    }

    #[test]
    fn a_strict_read_wants_a_file_that_says_what_to_encode_with() {
        let p = Places::new("strict");
        assert_eq!(read_strict(&p.usual()), Err("there is no settings.txt".into()));
        std::fs::write(p.usual(), "\r\n").unwrap();
        assert_eq!(read_strict(&p.usual()), Err("settings.txt is empty".into()));
        assert!(read_strict(&p.old).is_err_and(|e| e.starts_with("cannot read settings.txt: ")));
        assert!(has_video("mode=convert\r\nvideo=copy\r\n"));
        let marked = "\u{feff}mode=extract\nvideo=copy\n";
        assert_eq!(parse(marked).mode, Mode::Extract);
        assert!(has_video(marked) && has_video("\u{feff}video=copy"));
        for text in ["", "video=", "video=x266", "audio=copy"] {
            assert!(!has_video(text), "{text}");
        }
    }

    #[test]
    fn an_exe_under_the_temp_folder_keeps_the_old_place() {
        let p = Places::new("temp");
        p.write_old();
        assert_eq!(choose(&p.exe, &p.root, Some(p.usual()), Some(&p.root), move_noreplace), Some(p.usual()));
        assert!(files(&p.exe).is_empty());
    }

    #[test]
    fn settings_that_cannot_be_read_are_not_saved_over() {
        let p = Places::new("unreadable");
        let bytes = b"video=x265\n\xff\n";
        std::fs::write(p.usual(), bytes).unwrap();
        let loaded = open(Some(p.usual()));
        assert!(loaded.off.is_some_and(|e| e.starts_with("Cannot read settings.txt: ")));
        if let Some(to) = loaded.save_to {
            save(&to, &loaded.options).unwrap();
        }
        assert_eq!(std::fs::read(p.usual()).unwrap(), bytes);
        // a file that is not there yet is saved
        let missing = open(Some(p.exe.join("settings.txt")));
        assert!(missing.off.is_none() && missing.save_to.is_some());
    }
}
