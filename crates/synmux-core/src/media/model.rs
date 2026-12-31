// What the window and the pipeline share: the files, their tracks, the options and a job's state.
// No GUI code and no process code in here.
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Instant;

use crate::tools::updates::Cpu;
use crate::tools::{wine_ready, Tools};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Video,
    Audio,
    Subtitle,
}

/// Colour as CICP code points (what every encoder understands); None: untagged.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Color {
    pub primaries: Option<u8>,
    pub transfer: Option<u8>,
    pub matrix: Option<u8>,
    pub full_range: bool,
    pub rgb: bool,
    pub mastering: Option<Mastering>,
    pub cll: Option<(u32, u32)>, // MaxCLL, MaxFALL
}

/// Mastering display: chromaticities (x, y) and luminance in cd/m2.
#[derive(Clone, Debug, PartialEq)]
pub struct Mastering {
    pub r: (f64, f64),
    pub g: (f64, f64),
    pub b: (f64, f64),
    pub white: (f64, f64),
    pub min: f64,
    pub max: f64,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct VideoInfo {
    pub width: u32,
    pub height: u32,
    pub fps: Option<(u32, u32)>, // exact, 24000/1001 for 23.98
    pub dar: Option<(u32, u32)>, // only when the pixels are not square
    pub interlaced: bool,
    /// ffmpeg's names, "" when it says none.
    pub pix_fmt: String,
    pub profile: String,
    /// The angle the container turns the pictures by, in degrees.
    pub angle: i32,
    /// ffmpeg's bwdif is still to run.
    pub bwdif: bool,
    /// The engine is to deinterlace them with all of their colour lines: it gets 4:2:2, not 4:2:0.
    pub tall: bool,
    /// The pictures' interlaced mark is to be taken off: it would be wrong, or x264 would refuse the height.
    pub unmark: bool,
    pub color: Color,
    pub dovi_profile: Option<u8>,
    /// Dolby Vision's base layer compatibility id.
    pub dovi_compat: Option<u8>,
    /// The Dolby Vision record has a base layer and RPU data.
    pub dovi_usable: bool,
    /// The first pictures carry HDR10+; only sources are asked.
    pub hdr10plus: bool,
    /// The container turns the pictures.
    pub rotated: bool,
    /// The turn ffmpeg is still to give the pictures; `width`, `height` and `dar` already describe them turned.
    pub turn: Rotate,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Track {
    pub kind: Kind,
    /// ffmpeg's stream index in `file`.
    pub index: u32,
    /// mkvmerge's track id in `file`; None: mkvmerge cannot read this track (it goes through ffmpeg first).
    pub mkv_id: Option<u32>,
    /// None: a track of the job's source; Some: an external file's only track used.
    pub file: Option<PathBuf>,
    pub codec: String, // ffmpeg's short name: hevc, h264, av1, aac, subrip, hdmv_pgs_subtitle ...
    pub lang: String,  // ISO 639-2 or BCP 47, "und" when unknown
    pub title: String,
    pub channels: u32, // audio only, else 0
    /// An audio track's sample rate, 0 when unknown.
    pub hz: u32,
    /// An audio track whose samples have 16 bits or fewer.
    pub bits16: bool,
    pub default: bool,
    pub forced: bool,
    pub video: Option<VideoInfo>,
    /// The track's own length in seconds, 0 when unknown.
    pub duration: f64,
    /// Goes to the output.
    pub keep: bool,
    /// An audio track's own format; None: as the options say.
    pub audio: Option<AudioPick>,
    /// A subtitle track drawn onto the encoded picture instead of copied.
    pub burn: bool,
}

/// What an audio track becomes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AudioPick {
    pub codec: AudioCodec,
    pub rate: Option<RateMode>, // None for Copy and FLAC
    pub number: u32,            // stereo kb/s, qaac's -V level for AAC in VBR, or FLAC's level
    pub bits: u32,              // one of FLAC_BITS, 0 for the others
}

/// A source as probed.
#[derive(Clone, Debug, PartialEq)]
pub struct Media {
    pub path: PathBuf,
    pub matroska: bool,
    pub duration: f64, // seconds, 0 when unknown
    pub start: f64,    // the container's start time in seconds
    pub tracks: Vec<Track>,
    pub attachments: usize,
    pub chapters: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    /// Encodes and muxes; with both codecs on Copy it only muxes.
    Convert,
    /// Writes each kept track to its own file.
    Extract,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VideoCodec {
    Copy,
    X264,
    X265,
    SvtAv1,
    NvencH264,
    NvencHevc,
    NvencAv1,
    AmfH264,
    AmfHevc,
    AmfAv1,
    QsvH264,
    QsvHevc,
    QsvAv1,
    VtH264,
    VtHevc,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AudioCodec {
    Copy,
    Opus,
    Aac,
    Flac,
}

/// How the encoder spends the bits.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RateMode {
    Vbr,
    Cvbr,
    Abr,
    Cbr,
}

impl RateMode {
    pub fn label(self) -> &'static str {
        match self {
            RateMode::Vbr => "VBR",
            RateMode::Cvbr => "Constrained VBR",
            RateMode::Abr => "ABR",
            RateMode::Cbr => "CBR",
        }
    }
}

/// What is done to a re-encoded track's loudness.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Volume {
    Original,
    Normalize,
    /// dB
    Gain(i32),
}

impl Volume {
    pub const ALL: [Volume; 8] =
        [Volume::Original, Volume::Normalize, Volume::Gain(-6), Volume::Gain(-3), Volume::Gain(3), Volume::Gain(6), Volume::Gain(9), Volume::Gain(12)];

    pub fn label(self) -> String {
        match self {
            Volume::Original => "Original".into(),
            Volume::Normalize => "Normalize".into(),
            Volume::Gain(db) => format!("{db:+} dB"),
        }
    }
}

/// The frame rates that can be asked for, as exact fractions.
pub const FRAME_RATES: [(u32, u32); 8] =
    [(24000, 1001), (24, 1), (25, 1), (30000, 1001), (30, 1), (50, 1), (60000, 1001), (60, 1)];

/// What happens to the frame rate (Convert mode only).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Rate {
    Keep,
    /// The same length, with pictures repeated or dropped.
    Convert,
    /// The same pictures with new times.
    Speed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Container {
    Mkv,
    Mp4,
}

const X26X_PRESETS: &[&str] =
    &["ultrafast", "superfast", "veryfast", "faster", "fast", "medium", "slow", "slower", "veryslow", "placebo"];
const SVT_PRESETS: &[&str] = &["0", "1", "2", "3", "4", "5", "6", "7", "8", "9", "10", "11", "12", "13"];
const NVENC_PRESETS: &[&str] = &["P1", "P2", "P3", "P4", "P5", "P6", "P7"];
const AMF_PRESETS: &[&str] = &["speed", "balanced", "quality"];
const AMF_AV1_PRESETS: &[&str] = &["speed", "balanced", "quality", "high_quality"];
const QSV_PRESETS: &[&str] = &["veryfast", "faster", "fast", "medium", "slow", "slower", "veryslow"];
const VT_PRESETS: &[&str] = &["speed", "quality"];

impl VideoCodec {
    pub const ALL: [VideoCodec; 15] = [
        VideoCodec::Copy,
        VideoCodec::X264,
        VideoCodec::X265,
        VideoCodec::SvtAv1,
        VideoCodec::NvencH264,
        VideoCodec::NvencHevc,
        VideoCodec::NvencAv1,
        VideoCodec::AmfH264,
        VideoCodec::AmfHevc,
        VideoCodec::AmfAv1,
        VideoCodec::QsvH264,
        VideoCodec::QsvHevc,
        VideoCodec::QsvAv1,
        VideoCodec::VtH264,
        VideoCodec::VtHevc,
    ];

    /// Encoded by NVEncC.
    pub fn nvenc(self) -> bool {
        matches!(self, VideoCodec::NvencAv1 | VideoCodec::NvencHevc | VideoCodec::NvencH264)
    }

    /// Encoded on Apple's chip (VideoToolbox).
    pub fn apple(self) -> bool {
        matches!(self, VideoCodec::VtH264 | VideoCodec::VtHevc)
    }

    /// Encoded by VCEEncC (AMD) or QSVEncC (Intel).
    pub fn amd_or_intel(self) -> bool {
        matches!(
            self,
            VideoCodec::AmfAv1 | VideoCodec::AmfHevc | VideoCodec::AmfH264 | VideoCodec::QsvAv1 | VideoCodec::QsvHevc | VideoCodec::QsvH264
        )
    }

    /// ffmpeg's name for Apple's encoders.
    pub fn ffmpeg_name(self) -> Option<&'static str> {
        Some(match self {
            VideoCodec::VtH264 => "h264_videotoolbox",
            VideoCodec::VtHevc => "hevc_videotoolbox",
            _ => return None,
        })
    }

    /// The software encoders whose program is there; SVT-AV1 has none for a processor without AVX2.
    pub fn software(tools: &Tools, cpu: Cpu) -> Vec<VideoCodec> {
        [(VideoCodec::X264, &tools.x264), (VideoCodec::X265, &tools.x265), (VideoCodec::SvtAv1, &tools.svtav1)]
            .into_iter()
            .filter(|(c, exe)| exe.exists() && (*c != VideoCodec::SvtAv1 || cpu == Cpu::Avx2))
            .map(|(c, _)| c)
            .collect()
    }

    /// The encoders to offer: Copy and those in `found`. The chosen one always stays.
    pub fn offered(found: &[VideoCodec], chosen: VideoCodec) -> Vec<VideoCodec> {
        VideoCodec::ALL.into_iter().filter(|c| *c == VideoCodec::Copy || *c == chosen || found.contains(c)).collect()
    }

    pub fn hardware(self) -> bool {
        self.nvenc() || self.amd_or_intel() || self.apple()
    }

    /// The H.264 hardware encoders take 8 bits only.
    pub fn ten_bit_ok(self) -> bool {
        !matches!(self, VideoCodec::NvencH264 | VideoCodec::AmfH264 | VideoCodec::QsvH264 | VideoCodec::VtH264)
    }

    pub fn label(self) -> &'static str {
        match self {
            VideoCodec::Copy => "Copy",
            VideoCodec::X264 => "H.264 (x264)",
            VideoCodec::X265 => "HEVC (x265)",
            VideoCodec::SvtAv1 => "AV1 (SVT-AV1)",
            VideoCodec::NvencAv1 => "AV1 (NVENC)",
            VideoCodec::NvencHevc => "HEVC (NVENC)",
            VideoCodec::NvencH264 => "H.264 (NVENC)",
            VideoCodec::AmfAv1 => "AV1 (AMD)",
            VideoCodec::AmfHevc => "HEVC (AMD)",
            VideoCodec::AmfH264 => "H.264 (AMD)",
            VideoCodec::QsvAv1 => "AV1 (Intel)",
            VideoCodec::QsvHevc => "HEVC (Intel)",
            VideoCodec::QsvH264 => "H.264 (Intel)",
            VideoCodec::VtH264 => "H.264 (Apple)",
            VideoCodec::VtHevc => "HEVC (Apple)",
        }
    }

    pub fn presets(self) -> &'static [&'static str] {
        match self {
            VideoCodec::Copy => &[],
            VideoCodec::X264 | VideoCodec::X265 => X26X_PRESETS,
            VideoCodec::SvtAv1 => SVT_PRESETS,
            VideoCodec::NvencAv1 | VideoCodec::NvencHevc | VideoCodec::NvencH264 => NVENC_PRESETS,
            VideoCodec::AmfHevc | VideoCodec::AmfH264 => AMF_PRESETS,
            VideoCodec::AmfAv1 => AMF_AV1_PRESETS,
            VideoCodec::QsvAv1 | VideoCodec::QsvHevc | VideoCodec::QsvH264 => QSV_PRESETS,
            VideoCodec::VtH264 | VideoCodec::VtHevc => VT_PRESETS,
        }
    }

    /// What the presets are called on screen; numbers alone say little to most people.
    pub fn preset_labels(self) -> Vec<String> {
        const NVENC_NAMES: &[&str] = &["Performance", "Faster", "Fast", "Medium", "Slow", "Slower", "Quality"];
        const SVT_NAMES: &[&str] = &[
            "Slowest",
            "Extreme Slow",
            "Ultra Slow",
            "Very Slow",
            "Slower",
            "Slow",
            "Medium",
            "Fast",
            "Faster",
            "Very Fast",
            "Mega Fast",
            "Ultra Fast",
            "Extreme Fast",
            "Fastest",
        ];
        let names = match self {
            VideoCodec::SvtAv1 => SVT_NAMES,
            _ if self.nvenc() => NVENC_NAMES,
            _ => return self.presets().iter().map(|p| p.to_string()).collect(),
        };
        self.presets().iter().zip(names).map(|(p, name)| format!("{p} ({name})")).collect()
    }

    /// The choices an encoder starts with.
    pub fn defaults(self) -> VideoOptions {
        let (quality, preset, ten_bit) = match self {
            VideoCodec::Copy => (0, 0, false),
            VideoCodec::X264 => (15, 8, false),
            VideoCodec::X265 => (13, 7, true),
            VideoCodec::SvtAv1 => (18, 2, true),
            VideoCodec::NvencAv1 | VideoCodec::NvencHevc | VideoCodec::NvencH264 => (24, 6, self.ten_bit_ok()),
            // the slowest preset
            VideoCodec::AmfAv1
            | VideoCodec::AmfHevc
            | VideoCodec::AmfH264
            | VideoCodec::QsvAv1
            | VideoCodec::QsvHevc
            | VideoCodec::QsvH264
            | VideoCodec::VtH264
            | VideoCodec::VtHevc => (22, self.presets().len() - 1, self.ten_bit_ok()),
        };
        VideoOptions { quality, preset, ten_bit, extra: String::new() }
    }

    /// The quality scale (lower is better) the encoder takes.
    pub fn quality_range(self) -> (i32, i32) {
        match self {
            VideoCodec::SvtAv1 => (1, 70),
            VideoCodec::NvencAv1 => (1, 63),
            _ => (1, 51),
        }
    }
}

impl AudioCodec {
    pub const ALL: [AudioCodec; 4] = [AudioCodec::Copy, AudioCodec::Opus, AudioCodec::Aac, AudioCodec::Flac];

    /// The formats whose encoder is there; qaac needs Wine off Windows. Apple's files are not looked for: only
    /// running qaac tells.
    pub fn installed(tools: &Tools) -> Vec<AudioCodec> {
        [
            (AudioCodec::Opus, tools.opusenc.exists()),
            (AudioCodec::Aac, tools.qaac.exists() && wine_ready(&tools.qaac)),
            (AudioCodec::Flac, tools.ffmpeg.exists()),
        ]
        .into_iter()
        .filter_map(|(c, there)| there.then_some(c))
        .collect()
    }

    /// The formats to offer: Copy and those in `found`. The chosen one always stays.
    pub fn offered(found: &[AudioCodec], chosen: AudioCodec) -> Vec<AudioCodec> {
        AudioCodec::ALL.into_iter().filter(|c| *c == AudioCodec::Copy || *c == chosen || found.contains(c)).collect()
    }

    pub fn label(self) -> &'static str {
        match self {
            AudioCodec::Copy => "Copy",
            AudioCodec::Opus => "Opus",
            AudioCodec::Aac => "AAC (qaac)",
            AudioCodec::Flac => "FLAC",
        }
    }

    /// The rate modes the encoder offers; none for Copy and FLAC.
    pub fn rates(self) -> &'static [RateMode] {
        match self {
            AudioCodec::Opus => &[RateMode::Vbr, RateMode::Cvbr, RateMode::Cbr],
            AudioCodec::Aac => &[RateMode::Vbr, RateMode::Cvbr, RateMode::Abr, RateMode::Cbr],
            AudioCodec::Copy | AudioCodec::Flac => &[],
        }
    }

    /// The numbers that go with the codec in a mode: stereo kb/s, qaac's -V level or FLAC's level; none for Copy.
    pub fn choices(self, rate: Option<RateMode>) -> &'static [u32] {
        match self {
            AudioCodec::Aac if rate == Some(RateMode::Vbr) => &AAC_LEVELS,
            AudioCodec::Opus | AudioCodec::Aac => &BITRATES,
            AudioCodec::Flac => &FLAC_LEVELS,
            AudioCodec::Copy => &[],
        }
    }

    pub fn choice_label(self, rate: Option<RateMode>, n: u32) -> String {
        match (self, rate) {
            // the level itself says little to most people
            (AudioCodec::Aac, Some(RateMode::Vbr)) => {
                let i = AAC_LEVELS.iter().position(|l| *l == n).unwrap_or(0);
                format!("{} kb/s", AAC_LEVEL_RATES[i])
            }
            (AudioCodec::Flac, _) => match n {
                5 => "Fast",
                10 => "Maximum",
                _ => "Normal",
            }
            .to_string(),
            _ => format!("{n} kb/s"),
        }
    }
}

/// What the picture is, for the encoder's fine tuning.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Content {
    Anime,
    Film,
    Grain,
}

impl Content {
    pub const ALL: [Content; 3] = [Content::Anime, Content::Film, Content::Grain];

    pub fn label(self) -> &'static str {
        match self {
            Content::Anime => "Anime",
            Content::Film => "Film",
            Content::Grain => "Grain",
        }
    }
}

/// Stereo bitrates offered, kb/s; other layouts scale from it.
pub const BITRATES: [u32; 6] = [96, 128, 160, 192, 256, 320];
/// qaac's true VBR levels offered.
pub const AAC_LEVELS: [u32; 8] = [63, 73, 82, 91, 100, 109, 118, 127];
/// About what each level gives in stereo, kb/s; the sound decides the real rate.
const AAC_LEVEL_RATES: [u32; AAC_LEVELS.len()] = [128, 144, 160, 192, 224, 256, 288, 320];
/// FFmpeg's FLAC levels offered. Those over 10 are much slower, save about 1% and leave the subset every player reads.
pub const FLAC_LEVELS: [u32; 3] = [5, 8, 10];
/// The bit depths of FLAC; 0 is the source's.
pub const FLAC_BITS: [u32; 3] = [0, 16, 24];

#[derive(Clone, Debug, PartialEq)]
pub struct VideoOptions {
    pub quality: i32,
    pub preset: usize, // index into VideoCodec::presets
    pub ten_bit: bool,
    pub extra: String, // more encoder arguments, split like a shell does (quotes)
}

/// A strength's Light, Medium and Strong values, and its largest one (the smallest is 1).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Strength {
    pub profiles: [u32; 3],
    pub max: u32,
}

impl Strength {
    pub const DFTTEST: Strength = Strength { profiles: [20, 60, 150], max: 500 };
    pub const NLMEANS: Strength = Strength { profiles: [8, 20, 35], max: 100 };
    pub const BM3D: Strength = Strength { profiles: [20, 40, 80], max: 200 };
    pub const DEHALO: Strength = Strength { profiles: [50, 80, 100], max: 100 };
    pub const AA: Strength = Strength { profiles: [35, 65, 100], max: 100 };
    pub const F3K: Strength = Strength { profiles: [160, 255, 400], max: 512 };
    pub const DEGRAIN: Strength = Strength { profiles: [200, 400, 800], max: 1000 };
    pub const DEBLOCK: Strength = Strength { profiles: [24, 32, 42], max: 58 };
    pub const GRAIN: Strength = Strength { profiles: [5, 10, 20], max: 100 };
    pub const SHARPEN: Strength = Strength { profiles: [5, 10, 20], max: 20 };
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Crop {
    #[default]
    Off,
    Auto,
    Custom,
}

impl Crop {
    pub const ALL: [Crop; 3] = [Crop::Off, Crop::Auto, Crop::Custom];

    pub fn label(self) -> &'static str {
        match self {
            Crop::Off => "Off",
            Crop::Auto => "Automatic",
            Crop::Custom => "Custom",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Deint {
    #[default]
    Off,
    /// ffmpeg's bwdif.
    Bwdif,
    Qtgmc,
    Ivtc,
}

impl Deint {
    pub const ALL: [Deint; 4] = [Deint::Off, Deint::Bwdif, Deint::Qtgmc, Deint::Ivtc];

    pub fn label(self) -> &'static str {
        match self {
            Deint::Off => "Off",
            Deint::Bwdif => "BWDIF",
            Deint::Qtgmc => "QTGMC",
            Deint::Ivtc => "Inverse telecine",
        }
    }

    pub fn needs_engine(self) -> bool {
        matches!(self, Deint::Qtgmc | Deint::Ivtc)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Field {
    #[default]
    Auto,
    Top,
    Bottom,
}

impl Field {
    pub const ALL: [Field; 3] = [Field::Auto, Field::Top, Field::Bottom];

    pub fn label(self) -> &'static str {
        match self {
            Field::Auto => "Auto field order",
            Field::Top => "Top field first",
            Field::Bottom => "Bottom field first",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Denoise {
    #[default]
    Off,
    Dfttest,
    Nlmeans,
    Bm3d,
    Degrain,
}

impl Denoise {
    pub const ALL: [Denoise; 5] = [Denoise::Off, Denoise::Dfttest, Denoise::Nlmeans, Denoise::Bm3d, Denoise::Degrain];

    pub fn label(self) -> &'static str {
        match self {
            Denoise::Off => "Off",
            Denoise::Dfttest => "DFTTest",
            Denoise::Nlmeans => "NLMeans",
            Denoise::Bm3d => "BM3D",
            Denoise::Degrain => "SMDegrain",
        }
    }

    pub fn strength(self) -> Strength {
        match self {
            Denoise::Off | Denoise::Dfttest => Strength::DFTTEST,
            Denoise::Nlmeans => Strength::NLMEANS,
            Denoise::Bm3d => Strength::BM3D,
            Denoise::Degrain => Strength::DEGRAIN,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Aa {
    #[default]
    Off,
    Nnedi3,
    Eedi3,
}

impl Aa {
    pub const ALL: [Aa; 3] = [Aa::Off, Aa::Nnedi3, Aa::Eedi3];

    pub fn label(self) -> &'static str {
        match self {
            Aa::Off => "Off",
            Aa::Nnedi3 => "NNEDI3",
            Aa::Eedi3 => "EEDI3",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Kernel {
    #[default]
    Neutral,
    Soft,
    Sharp,
}

impl Kernel {
    pub const ALL: [Kernel; 3] = [Kernel::Neutral, Kernel::Soft, Kernel::Sharp];

    pub fn label(self) -> &'static str {
        match self {
            Kernel::Neutral => "Neutral",
            Kernel::Soft => "Soft",
            Kernel::Sharp => "Sharp",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Deband {
    #[default]
    Off,
    F3k,
}

impl Deband {
    pub fn strength(self) -> Strength {
        Strength::F3K
    }
}

/// The colour adjustment: each value -100..=100, 0 is unchanged.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Grade {
    pub on: bool,
    pub values: [i32; 9],
}

impl Grade {
    pub const TEMPERATURE: usize = 0;
    pub const TINT: usize = 1;
    pub const SHADOW_TEMPERATURE: usize = 2;
    pub const SHADOW_TINT: usize = 3;
    pub const BLACKS: usize = 4;
    pub const WHITES: usize = 5;
    pub const GAMMA: usize = 6;
    pub const CONTRAST: usize = 7;
    pub const SATURATION: usize = 8;

    /// Settings key and label of each value.
    pub const NAMES: [(&'static str, &'static str); 9] = [
        ("temperature", "Temperature"),
        ("tint", "Tint"),
        ("shadow_temperature", "Shadow temperature"),
        ("shadow_tint", "Shadow tint"),
        ("blacks", "Blacks"),
        ("whites", "Whites"),
        ("gamma", "Gamma"),
        ("contrast", "Contrast"),
        ("saturation", "Saturation"),
    ];
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Rotate {
    #[default]
    Off,
    /// Clockwise, as `Left` is anticlockwise.
    Right,
    Half,
    Left,
    FlipH,
    FlipV,
}

impl Rotate {
    pub const ALL: [Rotate; 6] = [Rotate::Off, Rotate::Right, Rotate::Half, Rotate::Left, Rotate::FlipH, Rotate::FlipV];

    pub fn label(self) -> &'static str {
        match self {
            Rotate::Off => "Off",
            Rotate::Right => "90 right",
            Rotate::Half => "180",
            Rotate::Left => "90 left",
            Rotate::FlipH => "Flip horizontally",
            Rotate::FlipV => "Flip vertically",
        }
    }

    /// Width and height change places.
    pub fn quarter(self) -> bool {
        matches!(self, Rotate::Right | Rotate::Left)
    }
}

/// The heights the picture can be brought down to (0: as it is).
pub const HEIGHTS: [u32; 9] = [0, 2160, 1440, 1080, 900, 720, 576, 540, 480];

/// The largest crop of one side.
pub const CROP_MAX: u32 = 2000;

/// The filters that can change places, declared in the default order.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Row {
    Denoise,
    Dehalo,
    Aa,
    Model,
    Model2,
    Resize,
    Sharpen,
}

impl Row {
    pub const ALL: [Row; 7] = [Row::Denoise, Row::Dehalo, Row::Aa, Row::Model, Row::Model2, Row::Resize, Row::Sharpen];

    /// Its name in the settings and in filter.py's `order`.
    pub fn key(self) -> &'static str {
        match self {
            Row::Denoise => "denoise",
            Row::Dehalo => "dehalo",
            Row::Aa => "aa",
            Row::Model => "model",
            Row::Model2 => "model2",
            Row::Resize => "resize",
            Row::Sharpen => "sharpen",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Row::Denoise => "Denoise",
            Row::Dehalo => "Dehalo",
            Row::Aa => "Anti-aliasing",
            Row::Model => "AI model",
            Row::Model2 => "AI model 2",
            Row::Resize => "Resize",
            Row::Sharpen => "Sharpen",
        }
    }
}

/// Model2 goes right after Model.
pub fn follow_model(order: &mut [Row; 7]) {
    let at = |row| order.iter().position(|r| *r == row).unwrap_or(0);
    let (i, j) = (at(Row::Model2), at(Row::Model));
    if i > j {
        order[j + 1..=i].rotate_right(1);
    } else {
        order[i..=j].rotate_left(1);
    }
}

/// The video filters; the default is all off.
#[derive(Clone, Debug, PartialEq)]
pub struct Filters {
    pub crop: Crop,
    pub crop_px: [u32; 4], // left, top, right, bottom of a custom crop, even
    pub rotate: Rotate,
    pub deint: Deint,
    pub field: Field, // for QTGMC and inverse telecine
    pub deblock: bool,
    pub deblock_strength: u32,
    pub denoise: Denoise,
    pub denoise_strength: u32,
    pub dehalo: bool,
    pub dehalo_strength: u32,
    pub aa: Aa,
    pub aa_strength: u32,
    pub height: u32, // one of HEIGHTS
    pub kernel: Kernel,
    pub sharpen: bool,
    pub sharpen_strength: u32,
    pub grade: Grade,
    pub deband: Deband,
    pub deband_strength: u32,
    pub grain: bool,
    pub grain_strength: u32,
    /// An ONNX model (absolute) that enlarges the picture, run before the resize.
    pub model: Option<PathBuf>,
    /// A second one; it never counts without `model`.
    pub model2: Option<PathBuf>,
    /// The user's own script (absolute), in place of the rows from denoise on.
    pub script: Option<PathBuf>,
    /// Its text as read at Start or for the preview; not saved.
    pub script_text: Option<Arc<[u8]>>,
    /// HDR is made SDR, after all the others.
    pub sdr: bool,
    /// Every movable row, in use or not, in the order they run.
    pub order: [Row; 7],
}

impl Default for Filters {
    fn default() -> Self {
        Filters {
            crop: Crop::Off,
            crop_px: [0; 4],
            rotate: Rotate::Off,
            deint: Deint::Off,
            field: Field::Auto,
            deblock: false,
            deblock_strength: Strength::DEBLOCK.profiles[1],
            denoise: Denoise::Off,
            denoise_strength: Strength::DFTTEST.profiles[1],
            dehalo: false,
            dehalo_strength: Strength::DEHALO.profiles[1],
            aa: Aa::Off,
            aa_strength: Strength::AA.profiles[1],
            height: 0,
            kernel: Kernel::Neutral,
            sharpen: false,
            sharpen_strength: Strength::SHARPEN.profiles[1],
            grade: Grade::default(),
            deband: Deband::Off,
            deband_strength: Strength::F3K.profiles[1],
            grain: false,
            grain_strength: Strength::GRAIN.profiles[1],
            model: None,
            model2: None,
            script: None,
            script_text: None,
            sdr: false,
            order: Row::ALL,
        }
    }
}

impl Filters {
    /// Whether VapourSynth is needed; the other choices only change ffmpeg's own filter.
    pub fn needs_engine(&self) -> bool {
        self.script.is_some()
            || self.crop != Crop::Off
            || self.deint.needs_engine()
            || self.deblock
            || self.denoise != Denoise::Off
            || self.dehalo
            || self.aa != Aa::Off
            || self.model.is_some()
            || self.height > 0
            || self.sharpen
            || self.grade.on
            || self.deband != Deband::Off
            || self.grain
    }

    /// The movable rows in use, in their order; none with a script.
    pub fn rows(&self) -> Vec<Row> {
        let used = |row: &Row| match row {
            Row::Denoise => self.denoise != Denoise::Off,
            Row::Dehalo => self.dehalo,
            Row::Aa => self.aa != Aa::Off,
            Row::Model => self.model.is_some(),
            Row::Model2 => self.model.is_some() && self.model2.is_some(),
            Row::Resize => self.height > 0,
            Row::Sharpen => self.sharpen,
        };
        self.order.into_iter().filter(|row| self.script.is_none() && used(row)).collect()
    }

    /// The models in the order they run; none with a script.
    pub fn models(&self) -> Vec<(Row, &Path)> {
        let of = |row| match row {
            Row::Model => self.model.as_deref().map(|p| (row, p)),
            Row::Model2 => self.model2.as_deref().map(|p| (row, p)),
            _ => None,
        };
        self.rows().into_iter().filter_map(of).collect()
    }

    /// Puts a model in `row`'s place. A second one that is added runs right after the first.
    pub fn set_model(&mut self, row: Row, path: PathBuf) {
        if row != Row::Model2 || self.model.is_none() {
            self.model = Some(path);
            return;
        }
        if self.model2.is_none() {
            follow_model(&mut self.order);
        }
        self.model2 = Some(path);
    }

    /// Without the first model the second takes its field, and keeps its own place in the order.
    pub fn remove_model(&mut self, row: Row) {
        if row == Row::Model2 {
            self.model2 = None;
            return;
        }
        self.model = self.model2.take();
        if self.model.is_some() {
            let at = |row| self.order.iter().position(|r| *r == row).unwrap_or(0);
            let (i, j) = (at(Row::Model), at(Row::Model2));
            self.order.swap(i, j);
        }
    }

    /// The rows in use are not in the default order.
    pub fn reordered(&self) -> bool {
        !self.rows().is_sorted()
    }

    /// Takes `from` to the place `to` had: after it when it goes down, before it when it goes up.
    /// Rows in use that end up in the default order put all back, so one added later goes to its own place.
    pub fn move_row(&mut self, from: Row, to: Row) {
        let at = |row| self.order.iter().position(|r| *r == row).unwrap_or(0);
        let (i, j) = (at(from), at(to));
        if i < j {
            self.order[i..=j].rotate_left(1);
        } else {
            self.order[j..=i].rotate_right(1);
        }
        if !self.reordered() {
            self.order = Row::ALL;
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Options {
    pub mode: Mode,
    pub video: VideoCodec,
    /// One set per encoder, in VideoCodec::ALL order, so switching encoders keeps each one's choices.
    pub video_options: [VideoOptions; 15],
    pub content: Content,
    pub filters: Filters,
    /// The quality is found by measuring samples; the encoder's own number is used when that is not possible.
    pub auto_quality: bool,
    /// The filter engine is checked for updates on its own.
    pub auto_update: bool,
    pub audio: AudioCodec,
    pub bitrate: u32, // stereo, kb/s
    pub opus_rate: RateMode,
    pub aac_rate: RateMode,
    pub aac_level: u32, // qaac's -V, for AAC in VBR
    pub flac_level: u32,
    pub flac_bits: u32,
    /// More than two channels are mixed down to stereo.
    pub stereo: bool,
    pub volume: Volume,
    pub opus_extra: String,
    pub qaac_extra: String,
    pub container: Container,
    pub rate: Rate,
    pub rate_to: (u32, u32), // one of FRAME_RATES
    /// Change speed: the sound keeps its pitch instead of following the speed.
    pub rate_pitch: bool,
    pub out_dir: String, // empty: next to each source
}

impl Default for Options {
    fn default() -> Self {
        Options {
            mode: Mode::Convert,
            video: VideoCodec::Copy,
            video_options: VideoCodec::ALL.map(VideoCodec::defaults),
            content: Content::Anime,
            filters: Filters::default(),
            auto_quality: false,
            auto_update: true,
            audio: AudioCodec::Copy,
            bitrate: 160,
            opus_rate: RateMode::Vbr,
            aac_rate: RateMode::Vbr,
            aac_level: 91,
            flac_level: 8,
            flac_bits: 0,
            stereo: false,
            volume: Volume::Original,
            opus_extra: String::new(),
            qaac_extra: String::new(),
            container: Container::Mkv,
            rate: Rate::Keep,
            rate_to: FRAME_RATES[0],
            rate_pitch: false,
            out_dir: String::new(),
        }
    }
}

impl Options {
    fn slot(&self) -> usize {
        VideoCodec::ALL.iter().position(|c| *c == self.video).unwrap_or(0)
    }

    pub fn vo(&self) -> &VideoOptions {
        &self.video_options[self.slot()]
    }

    /// The Output tab's rate mode for a codec; None for Copy and FLAC.
    pub fn rate(&self, codec: AudioCodec) -> Option<RateMode> {
        match codec {
            AudioCodec::Opus => Some(self.opus_rate),
            AudioCodec::Aac => Some(self.aac_rate),
            AudioCodec::Copy | AudioCodec::Flac => None,
        }
    }

    /// The number the Output tab has for a codec in a mode.
    pub fn number(&self, codec: AudioCodec, rate: Option<RateMode>) -> u32 {
        match codec {
            AudioCodec::Aac if rate == Some(RateMode::Vbr) => self.aac_level,
            AudioCodec::Flac => self.flac_level,
            _ => self.bitrate,
        }
    }

    /// A codec in a mode, at the same shown kb/s as `number` when the mode offers it, else at the Output tab's.
    pub fn pick(&self, codec: AudioCodec, rate: Option<RateMode>, number: Option<u32>) -> AudioPick {
        // levels and bitrates share no value
        let kbps = |n: u32| AAC_LEVELS.iter().position(|l| *l == n).map_or(n, |i| AAC_LEVEL_RATES[i]);
        let same = number.and_then(|n| codec.choices(rate).iter().copied().find(|c| kbps(*c) == kbps(n)));
        let number = same.unwrap_or(self.number(codec, rate));
        AudioPick { codec, rate, number, bits: if codec == AudioCodec::Flac { self.flac_bits } else { 0 } }
    }

    /// What an audio track becomes: its own choice, else the Output tab's.
    pub fn audio_for(&self, t: &Track) -> AudioPick {
        t.audio.unwrap_or_else(|| self.pick(self.audio, self.rate(self.audio), None))
    }

    pub fn vo_mut(&mut self) -> &mut VideoOptions {
        let i = self.slot();
        &mut self.video_options[i]
    }
}

/// One source in the list: what it has and what is kept of it.
#[derive(Clone, Debug, PartialEq)]
pub struct Job {
    pub media: Media, // external tracks are appended to media.tracks, with `file` set
    pub keep_chapters: bool,
    pub keep_attachments: bool,
    /// Seconds from the source's start between which it is kept; None: all of it.
    pub trim: Option<(f64, f64)>,
    pub edits: Edits,
}

/// What the user changed beyond the tracks' own choices. The default changes nothing.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Edits {
    /// Indexes into media.tracks in the output's order; empty: as they are.
    pub order: Vec<usize>,
    /// Files to attach.
    pub attach: Vec<PathBuf>,
    /// Chapters in place of the source's.
    pub chapters: Option<PathBuf>,
    /// The name, default and forced a changed track's file says, by index into media.tracks.
    pub was: BTreeMap<usize, (String, bool, bool)>,
}

impl Job {
    /// Every index of media.tracks in the output's order. `edits.order` counts when it is a permutation of the
    /// first tracks; those added since follow. Anything else is as if empty.
    pub fn track_order(&self) -> Vec<usize> {
        let (order, n) = (&self.edits.order, self.media.tracks.len());
        let mut seen = vec![false; order.len()];
        let valid = order.len() <= n && order.iter().all(|&i| i < seen.len() && !std::mem::replace(&mut seen[i], true));
        let mut all = if valid { order.clone() } else { Vec::new() };
        all.extend(all.len()..n);
        all
    }

    fn set_order(&mut self, order: Vec<usize>) {
        let natural = order.iter().enumerate().all(|(k, &i)| k == i);
        self.edits.order = if natural { Vec::new() } else { order };
    }

    /// Track `i` as it can go to another job.
    pub fn taken(&self, i: usize) -> Option<Taken> {
        Some(Taken { track: self.media.tracks.get(i)?.clone(), was: self.edits.was.get(&i).cloned() })
    }

    pub fn add_track(&mut self, added: impl Into<Taken>) {
        let mut order = self.track_order();
        order.push(order.len());
        self.media.tracks.push(added.into().into_at(&mut self.edits.was, self.media.tracks.len()));
        self.set_order(order);
    }

    /// Puts a track in the place of track `i`.
    pub fn put_track(&mut self, i: usize, put: Taken) {
        if i < self.media.tracks.len() {
            self.edits.was.remove(&i);
            self.media.tracks[i] = put.into_at(&mut self.edits.was, i);
        }
    }

    pub fn remove_track(&mut self, i: usize) -> Option<Taken> {
        let taken = self.taken(i)?;
        let mut order = self.track_order();
        order.retain(|&x| x != i);
        let after = |x: usize| x - usize::from(x > i);
        order.iter_mut().for_each(|x| *x = after(*x));
        self.media.tracks.remove(i);
        self.set_order(order);
        self.edits.was = std::mem::take(&mut self.edits.was).into_iter().filter(|x| x.0 != i).map(|(x, w)| (after(x), w)).collect();
        Some(taken)
    }

    /// Puts track `i` at place `to` of the output's order.
    pub fn move_track(&mut self, i: usize, to: usize) {
        let mut order = self.track_order();
        let Some(at) = order.iter().position(|&x| x == i) else { return };
        order.remove(at);
        order.insert(to.min(order.len()), i);
        self.set_order(order);
    }

    pub fn set_title(&mut self, i: usize, title: &str) {
        self.change(i, |t| t.title = title.to_string());
    }

    /// On: off for the other tracks of its kind.
    pub fn set_default(&mut self, i: usize, on: bool) {
        let Some(kind) = self.media.tracks.get(i).map(|t| t.kind) else { return };
        if on {
            for k in 0..self.media.tracks.len() {
                if k != i && self.media.tracks[k].kind == kind {
                    self.change(k, |t| t.default = false);
                }
            }
        }
        self.change(i, |t| t.default = on);
    }

    pub fn set_forced(&mut self, i: usize, on: bool) {
        self.change(i, |t| t.forced = on);
    }

    /// Changes a track's name or flags, on it alone, remembering what its file says.
    pub fn change(&mut self, i: usize, f: impl FnOnce(&mut Track)) {
        let Some(t) = self.media.tracks.get_mut(i) else { return };
        let was = self.edits.was.remove(&i).unwrap_or_else(|| (t.title.clone(), t.default, t.forced));
        f(t);
        if (&t.title, t.default, t.forced) != (&was.0, was.1, was.2) {
            self.edits.was.insert(i, was);
        }
    }
}

/// A track with what its file said of its name and flags, where they were changed.
#[derive(Clone, Debug)]
pub struct Taken {
    pub track: Track,
    was: Option<(String, bool, bool)>,
}

impl Taken {
    fn into_at(self, was: &mut BTreeMap<usize, (String, bool, bool)>, i: usize) -> Track {
        if let Some(w) = self.was {
            was.insert(i, w);
        }
        self.track
    }
}

impl From<Track> for Taken {
    fn from(track: Track) -> Taken {
        Taken { track, was: None }
    }
}

/// Where a job is. The pipeline writes it, the window reads it.
#[derive(Clone, Debug)]
pub enum State {
    Waiting,
    /// `left`: seconds until the job ends, None: not known yet.
    Running { stage: String, progress: f32, fps: f32, left: Option<f32>, started: Instant },
    /// `note`: what could not be kept (empty: nothing to say).
    Done { output: PathBuf, seconds: u32, note: String },
    Failed { error: String },
    Cancelled,
}

pub fn stem(p: &Path) -> String {
    p.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn track_order_and_edits_follow_added_and_removed_tracks() {
        let track = |kind, title: &str| Track {
            kind,
            index: 0,
            mkv_id: None,
            file: None,
            codec: String::new(),
            lang: "und".into(),
            title: title.into(),
            channels: 0,
            hz: 0,
            bits16: false,
            default: true,
            forced: false,
            video: None,
            duration: 0.0,
            keep: true,
            audio: None,
            burn: false,
        };
        let tracks = vec![track(Kind::Video, "v"), track(Kind::Audio, "a"), track(Kind::Audio, "b")];
        let media = Media { path: "a.mkv".into(), matroska: true, duration: 1.0, start: 0.0, tracks, attachments: 0, chapters: 0 };
        let mut j = Job { media, keep_chapters: true, keep_attachments: true, trim: None, edits: Edits::default() };
        for bad in [vec![0, 0], vec![3, 0, 1], vec![0, 1, 2, 3], vec![2, 0]] {
            j.edits.order = bad.clone();
            assert_eq!(j.track_order(), [0, 1, 2], "{bad:?}");
        }
        j.edits.order = vec![1, 0];
        assert_eq!(j.track_order(), [1, 0, 2]);
        j.edits.order = Vec::new();
        j.move_track(2, 0);
        assert_eq!(j.edits.order, [2, 0, 1]);
        j.add_track(track(Kind::Subtitle, "s"));
        assert_eq!(j.edits.order, [2, 0, 1, 3]);
        j.set_default(2, true);
        assert_eq!((j.media.tracks[1].default, j.media.tracks[2].default, j.media.tracks[0].default), (false, true, true));
        j.set_title(3, "Signs");
        assert_eq!(j.edits.was.keys().copied().collect::<Vec<_>>(), [1, 3]);
        j.remove_track(0);
        assert_eq!((j.track_order(), j.edits.was.keys().copied().collect::<Vec<_>>()), (vec![1, 0, 2], vec![0, 2]));
        // back to what the file says: no edit is left
        j.set_title(2, "s");
        j.set_forced(0, true);
        j.set_forced(0, false);
        j.set_default(0, false);
        j.set_default(1, false);
        j.move_track(1, 1);
        j.set_default(1, true);
        assert_eq!(j.edits.order, Vec::<usize>::new());
        // the default went back on one track and off the other
        assert_eq!(j.edits.was.keys().copied().collect::<Vec<_>>(), [0]);
    }

    #[test]
    fn the_hardware_encoders_ranges_presets_and_depths() {
        let known = |c: &VideoCodec| !c.hardware();
        assert!(VideoCodec::offered(&[], VideoCodec::Copy).iter().all(known));
        assert_eq!(VideoCodec::offered(&[], VideoCodec::Copy), [VideoCodec::Copy]);
        assert_eq!(VideoCodec::offered(&[VideoCodec::X265], VideoCodec::SvtAv1), [VideoCodec::Copy, VideoCodec::X265, VideoCodec::SvtAv1]);
        assert_eq!(AudioCodec::offered(&[], AudioCodec::Copy), [AudioCodec::Copy]);
        assert_eq!(AudioCodec::offered(&[AudioCodec::Flac], AudioCodec::Aac), [AudioCodec::Copy, AudioCodec::Aac, AudioCodec::Flac]);
        let software = [VideoCodec::X264, VideoCodec::X265, VideoCodec::SvtAv1];
        assert!(VideoCodec::offered(&[], VideoCodec::NvencAv1).contains(&VideoCodec::NvencAv1));
        let nvidia = VideoCodec::offered(&[&software[..], &[VideoCodec::NvencH264, VideoCodec::NvencHevc]].concat(), VideoCodec::Copy);
        assert!(nvidia.len() == 6 && !nvidia.contains(&VideoCodec::NvencAv1));
        assert_eq!(VideoCodec::offered(&[], VideoCodec::QsvHevc).last(), Some(&VideoCodec::QsvHevc));
        let two = VideoCodec::offered(&[&software[..], &[VideoCodec::AmfHevc, VideoCodec::AmfH264]].concat(), VideoCodec::X264);
        assert_eq!(two[4..], [VideoCodec::AmfH264, VideoCodec::AmfHevc]);
        for c in VideoCodec::ALL {
            assert_eq!(c.ffmpeg_name().is_some(), c.apple());
            let d = c.defaults();
            assert_eq!(c.hardware(), c.nvenc() || c.amd_or_intel() || c.apple());
            assert!(c.ten_bit_ok() || !d.ten_bit, "{c:?}");
            if c.hardware() {
                assert_eq!(c.quality_range(), (1, if c == VideoCodec::NvencAv1 { 63 } else { 51 }), "{c:?}");
                assert_eq!((d.preset, d.ten_bit), (c.presets().len() - 1, c.ten_bit_ok()), "{c:?}");
                assert_eq!(d.quality, if c.nvenc() { 24 } else { 22 }, "{c:?}");
            }
        }
        assert_eq!(VideoCodec::ALL.iter().filter(|c| !c.ten_bit_ok()).count(), 4);
        assert_eq!(VideoCodec::VtHevc.presets(), ["speed", "quality"]);
        assert_eq!(VideoCodec::AmfAv1.presets().last(), Some(&"high_quality"));
        assert_eq!(VideoCodec::AmfHevc.presets().last(), Some(&"quality"));
    }

    #[test]
    fn an_audio_track_follows_the_options_unless_it_has_its_own_format() {
        let mut o = Options { audio: AudioCodec::Aac, aac_rate: RateMode::Cvbr, bitrate: 192, ..Options::default() };
        let mut t = Track {
            kind: Kind::Audio,
            index: 1,
            mkv_id: Some(1),
            file: None,
            codec: "ac3".into(),
            lang: "jpn".into(),
            title: String::new(),
            channels: 2,
            hz: 48000,
            bits16: false,
            default: false,
            forced: false,
            video: None,
            duration: 0.0,
            audio: None,
            keep: true,
            burn: false,
        };
        let aac = |rate, number| AudioPick { codec: AudioCodec::Aac, rate: Some(rate), number, bits: 0 };
        assert_eq!(o.audio_for(&t), aac(RateMode::Cvbr, 192));
        // its own mode, whatever the Output tab's is
        t.audio = Some(aac(RateMode::Cbr, 96));
        assert_eq!(o.audio_for(&t), aac(RateMode::Cbr, 96));
        // the shown bitrate is kept where the mode offers it
        assert_eq!(o.pick(AudioCodec::Aac, Some(RateMode::Abr), Some(96)), aac(RateMode::Abr, 96));
        assert_eq!(o.pick(AudioCodec::Aac, Some(RateMode::Vbr), Some(96)), aac(RateMode::Vbr, 91));
        assert_eq!(o.pick(AudioCodec::Aac, Some(RateMode::Cbr), Some(127)), aac(RateMode::Cbr, 320));
        assert_eq!(o.pick(AudioCodec::Aac, Some(RateMode::Vbr), Some(320)), aac(RateMode::Vbr, 127));
        assert_eq!(o.pick(AudioCodec::Aac, Some(RateMode::Cbr), Some(118)), aac(RateMode::Cbr, 192));
        // FLAC has a level and a depth instead, and gives neither to another format
        (o.flac_level, o.flac_bits) = (10, 16);
        assert_eq!(o.pick(AudioCodec::Flac, None, Some(96)), AudioPick { codec: AudioCodec::Flac, rate: None, number: 10, bits: 16 });
        assert_eq!(o.pick(AudioCodec::Aac, Some(RateMode::Cbr), Some(5)), aac(RateMode::Cbr, 192));
    }

    #[test]
    fn rows_move_past_each_other_and_past_those_off() {
        use Row::*;
        let mut f = Filters { denoise: super::Denoise::Dfttest, height: 720, sharpen: true, ..Filters::default() };
        assert_eq!((f.rows(), f.reordered()), (vec![Denoise, Resize, Sharpen], false));
        // down lands after the target, across the rows off
        f.move_row(Denoise, Resize);
        assert_eq!(f.order, [Dehalo, Aa, Model, Model2, Resize, Denoise, Sharpen]);
        assert_eq!((f.rows(), f.reordered()), (vec![Resize, Denoise, Sharpen], true));
        // up lands before it
        f.move_row(Denoise, Resize);
        // the rows in use are in the default order again: so are the rows off
        assert_eq!(f.order, Row::ALL);
        f.dehalo = true;
        assert_eq!(f.rows(), [Denoise, Dehalo, Resize, Sharpen]);
        f.dehalo = false;
        // to the ends
        f.move_row(Sharpen, Denoise);
        assert_eq!(f.order, [Sharpen, Denoise, Dehalo, Aa, Model, Model2, Resize]);
        f.move_row(Sharpen, Resize);
        assert_eq!(f.order, Row::ALL);
        let before = f.order;
        f.move_row(Model, Model);
        assert_eq!(f.order, before);
        f.script = Some("a.vpy".into());
        assert!(f.rows().is_empty() && !f.reordered());
    }

    #[test]
    fn a_second_model_runs_after_the_first_and_takes_its_field_when_it_goes() {
        use Row::*;
        let of = |f: &Filters| f.models().into_iter().map(|(row, path)| (row, path.to_string_lossy().into_owned())).collect::<Vec<_>>();
        let said = |list: &[(Row, &str)]| list.iter().map(|(row, path)| (*row, path.to_string())).collect::<Vec<_>>();
        // alone it does not count
        let mut f = Filters { model2: Some("b".into()), ..Filters::default() };
        assert!(f.models().is_empty() && f.rows().is_empty() && !f.needs_engine());
        // the first one was moved after the resize: the second follows it
        (f.model2, f.model, f.height) = (None, Some("a".into()), 720);
        f.move_row(Resize, Model);
        f.move_row(Model, Sharpen);
        f.set_model(Model2, "b".into());
        assert_eq!(f.rows(), [Resize, Model, Model2]);
        assert_eq!(of(&f), said(&[(Model, "a"), (Model2, "b")]));
        // the two change places, then one is picked again in its place
        f.move_row(Model2, Model);
        f.move_row(Resize, Model2);
        f.set_model(Model2, "c".into());
        assert_eq!(of(&f), said(&[(Model2, "c"), (Model, "a")]));
        assert_eq!(f.rows(), [Model2, Resize, Model]);
        // the one left keeps its place
        let mut first = f.clone();
        first.remove_model(Model);
        assert_eq!((first.rows(), of(&first)), (vec![Model, Resize], said(&[(Model, "c")])));
        f.remove_model(Model2);
        assert_eq!((f.rows(), of(&f)), (vec![Resize, Model], said(&[(Model, "a")])));
        f.remove_model(Model);
        assert!(f.model.is_none() && f.model2.is_none());
        f.set_model(Model2, "d".into());
        assert_eq!((f.model.as_deref(), f.model2), (Some(Path::new("d")), None));
        f.model2 = Some("e".into());
        f.script = Some("s.vpy".into());
        assert!(f.models().is_empty());
    }

    #[test]
    fn every_preset_has_a_label() {
        for c in VideoCodec::ALL {
            assert_eq!(c.preset_labels().len(), c.presets().len(), "{c:?}");
        }
        let nvenc = VideoCodec::NvencAv1.preset_labels();
        assert_eq!((nvenc[0].as_str(), nvenc[6].as_str()), ("P1 (Performance)", "P7 (Quality)"));
        let svt = VideoCodec::SvtAv1.preset_labels();
        assert_eq!((svt[0].as_str(), svt[4].as_str(), svt[13].as_str()), ("0 (Slowest)", "4 (Slower)", "13 (Fastest)"));
        assert_eq!(VideoCodec::X265.preset_labels(), VideoCodec::X265.presets());
    }

    #[test]
    fn audio_choices_and_their_labels() {
        assert_eq!(AudioCodec::Opus.choices(Some(RateMode::Vbr)), BITRATES);
        assert_eq!(AudioCodec::Aac.choices(Some(RateMode::Cvbr)), BITRATES);
        assert_eq!(AudioCodec::Aac.choices(Some(RateMode::Vbr)), AAC_LEVELS);
        assert!(AudioCodec::Copy.choices(None).is_empty());
        assert_eq!(AudioCodec::Flac.choices(None).iter().map(|n| AudioCodec::Flac.choice_label(None, *n)).collect::<Vec<_>>(), ["Fast", "Normal", "Maximum"]);
        assert_eq!(AudioCodec::Aac.choice_label(Some(RateMode::Abr), 160), "160 kb/s");
        assert_eq!(AudioCodec::Aac.choice_label(Some(RateMode::Vbr), 127), "320 kb/s");
        assert_eq!(AudioCodec::Aac.choice_label(Some(RateMode::Vbr), 109), "256 kb/s");
        assert_eq!((Volume::Gain(3).label(), Volume::Gain(-6).label()), ("+3 dB".to_string(), "-6 dB".to_string()));
    }
}
