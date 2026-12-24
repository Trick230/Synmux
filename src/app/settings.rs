// The options as a `key=value` text file: %APPDATA%\Synmux\settings.txt, else
// $XDG_CONFIG_HOME/synmux or ~/.config/synmux; $SYNMUX_SETTINGS names the file itself.
// Unknown keys and invalid values fall back to the defaults; presets are saved by name.
use std::path::{Path, PathBuf};

use synmux::media::model::{
    Aa, AudioCodec, Container, Content, Crop, Deband, Deint, Denoise, Field, Filters, Kernel, Mode, Options, RateMode, Rotate, Strength, VideoCodec, Volume,
    AAC_LEVELS, BITRATES, CROP_MAX, FLAC_BITS, FLAC_LEVELS, HEIGHTS,
};

const CODECS: [(VideoCodec, &str); 13] = [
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

fn path() -> Option<PathBuf> {
    let var = |k: &str| std::env::var_os(k).filter(|v| !v.is_empty()).map(PathBuf::from);
    if let Some(p) = var("SYNMUX_SETTINGS") {
        return Some(p);
    }
    if let Some(d) = var("APPDATA") {
        return Some(d.join("Synmux").join("settings.txt"));
    }
    let dir = var("XDG_CONFIG_HOME").or_else(|| var("HOME").or_else(|| var("USERPROFILE")).map(|h| h.join(".config")))?;
    Some(dir.join("synmux").join("settings.txt"))
}

/// profiles.txt beside the settings; none when there is no place for it, or when the settings
/// file itself has that name.
pub fn profiles_path() -> Option<PathBuf> {
    path().and_then(|p| beside(&p))
}

fn beside(settings: &Path) -> Option<PathBuf> {
    let taken = settings.file_name().is_some_and(|n| n.eq_ignore_ascii_case("profiles.txt"));
    (!taken).then(|| settings.with_file_name("profiles.txt"))
}

pub fn load() -> Options {
    path().and_then(|p| std::fs::read_to_string(p).ok()).map(|t| parse(&t)).unwrap_or_default()
}

pub fn save(o: &Options) {
    let Some(p) = path() else { return };
    if let Some(dir) = p.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    if let Err(e) = std::fs::write(&p, render(o)) {
        eprintln!("cannot save the settings: {e}");
    }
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
    put("deband", name(&DEBANDS, f.deband));
    put("deband_strength", &f.deband_strength.to_string());
    put("grain", if f.grain { "1" } else { "0" });
    put("grain_strength", &f.grain_strength.to_string());
    put("model", &f.model.as_ref().map_or_else(String::new, |p| p.to_string_lossy().into_owned()));
    put("script", &f.script.as_ref().map_or_else(String::new, |p| p.to_string_lossy().into_owned()));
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
    let d = Filters::default();
    let f = &mut o.filters;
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

pub fn parse(text: &str) -> Options {
    let mut o = Options::default();
    let mut placebo = false;
    for line in text.lines() {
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
            "deband" => {
                placebo = v == "placebo";
                set(&DEBANDS, if placebo { "f3k" } else { v }, &mut o.filters.deband);
            }
            "deband_strength" => number(v, &mut o.filters.deband_strength),
            "grain" => flag(v, &mut o.filters.grain),
            "grain_strength" => number(v, &mut o.filters.grain_strength),
            "model" => o.filters.model = Some(PathBuf::from(v)).filter(|p| p.is_absolute()),
            "script" => o.filters.script = Some(PathBuf::from(v)).filter(|p| p.is_absolute()),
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
    o
}

#[cfg(test)]
mod tests {
    use super::*;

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
            deband: Deband::F3k,
            deband_strength: 400,
            grain: true,
            grain_strength: 7,
            model: Some(std::env::temp_dir().join("my model.onnx")),
            script: Some(std::env::temp_dir().join("my script.vpy")),
            script_text: None,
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
    fn filter_values_out_of_range_fall_back_to_the_defaults() {
        let text = "crop=half\ncrop_px=2,3,4,6\ndeint=yadif\nfield=both\ndenoise=nlmeans\ndenoise_strength=101\ndehalo=yes\n\
                    dehalo_strength=0\naa_strength=101\nheight=700\nkernel=x\ndeband_strength=513\ngrain_strength=-1\ndeblock_strength=59\nsharpen_strength=21\n";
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
        for (c, key) in [(VideoCodec::NvencH264, "nvench264"), (VideoCodec::AmfH264, "amfh264"), (VideoCodec::QsvH264, "qsvh264")] {
            let p = parse(&format!("video={key}\n{key}.ten_bit=1\n{key}.quality=52"));
            assert_eq!((p.video, p.vo().ten_bit, p.vo().quality), (c, false, c.defaults().quality));
        }
        assert!(parse("video=qsvhevc\nqsvhevc.ten_bit=1").vo().ten_bit);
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
                deband: Deband::F3k,
                deband_strength: 400,
                grain: true,
                grain_strength: 7,
                model: Some(std::env::temp_dir().join("my model.onnx")),
                script: Some(std::env::temp_dir().join("my script.vpy")),
                script_text: None,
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
        let cases: [(fn(&mut Filters), fn(&mut Filters)); 9] = [
            (|f| f.sharpen = true, |f| f.sharpen_strength = 16),
            (|f| f.deblock = true, |f| f.deblock_strength = 56),
            (|f| f.dehalo = true, |f| f.dehalo_strength = 56),
            (|f| f.aa = Aa::Nnedi3, |f| f.aa_strength = 56),
            (|f| f.deband = Deband::F3k, |f| f.deband_strength = 56),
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
}
