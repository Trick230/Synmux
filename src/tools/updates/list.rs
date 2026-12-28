// The tools: names, files, sources and what each processor can run.
use super::*;

/// What this processor can run: the x265 build to fetch, and whether SVT-AV1 can.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Cpu {
    /// AVX2 with BMI2 and FMA.
    Avx2,
    Avx,
    Any,
}

impl Cpu {
    /// Higher runs more.
    pub(super) fn rank(self) -> u8 {
        match self {
            Cpu::Any => 0,
            Cpu::Avx => 1,
            Cpu::Avx2 => 2,
        }
    }

    /// As written in x265's `passed` and state.
    pub(super) fn name(self) -> &'static str {
        match self {
            Cpu::Any => "any",
            Cpu::Avx => "avx",
            Cpu::Avx2 => "avx2",
        }
    }

    pub(super) fn named(name: &str) -> Option<Cpu> {
        [Cpu::Any, Cpu::Avx, Cpu::Avx2].into_iter().find(|c| c.name() == name)
    }
}

pub fn cpu() -> Cpu {
    static CPU: OnceLock<Cpu> = OnceLock::new();
    *CPU.get_or_init(|| {
        // for captures of the window on an older processor
        #[cfg(feature = "drive")]
        match std::env::var("SYNMUX_CPU").as_deref() {
            Ok("any") => return Cpu::Any,
            Ok("avx") => return Cpu::Avx,
            _ => {}
        }
        #[cfg(target_arch = "x86_64")]
        if !(is_x86_feature_detected!("avx2") && is_x86_feature_detected!("bmi2") && is_x86_feature_detected!("fma")) {
            return if is_x86_feature_detected!("avx") { Cpu::Avx } else { Cpu::Any };
        }
        Cpu::Avx2
    })
}

/// What the app asks of an ffmpeg.
pub(super) const FILTERS: &[&str] = &[
    "bwdif", "crop", "scale", "setpts", "scdet", "metadata", "cropdetect", "aresample", "aformat", "select", "zscale",
    "format", "settb", "setparams", "split", "libvmaf", "showinfo", "testsrc2", "anullsrc", "tonemap",
];
#[cfg(not(target_os = "macos"))]
pub(super) const ENCODERS: &[&str] = &[
    "ffv1", "rawvideo", "pcm_f32le", "srt", "mov_text", "h264_amf", "hevc_amf", "av1_amf", "h264_qsv", "hevc_qsv", "av1_qsv",
];
// no card's encoders here: the two programs' are asked for instead
#[cfg(target_os = "macos")]
pub(super) const ENCODERS: &[&str] = &["ffv1", "rawvideo", "pcm_f32le", "srt", "mov_text", "libx264", "libx265"];
pub(super) const DECODERS: &[&str] = &["h264", "hevc", "av1", "ffv1"];

/// In the order they are updated: the others are tested with the ffmpeg then in use.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tool {
    Ffmpeg,
    Mkvtoolnix,
    X264,
    X265,
    SvtAv1,
    Nvencc,
    Vceencc,
    Qsvencc,
    Qaac,
    Opus,
    DoviTool,
    Hdr10plusTool,
    Avisynth,
    Bestsource,
}

pub(super) struct Spec {
    name: &'static str,
    pub(super) dir: &'static str,
    /// on GitHub; "" for MKVToolNix, which has its own site, and opusenc (see `built`)
    pub(super) repo: &'static str,
    pub(super) per_page: u32,
    /// what tar takes out of the archive
    pub(super) tar: &'static [&'static str],
    /// the arguments that print the version, and what comes before it
    pub(super) probe: &'static str,
    pub(super) prefix: &'static str,
    /// days between an install and the next automatic one
    pub(super) gap: u64,
}

const SPECS: [Spec; 14] = [
    Spec {
        name: "FFmpeg",
        dir: "ffmpeg",
        repo: "FFmpeg-Builds/FFmpeg-Builds",
        per_page: 10,
        tar: &["--strip-components", "2", "*/bin/ffmpeg.exe"],
        probe: "-version",
        prefix: "ffmpeg version N-",
        gap: 30,
    },
    Spec {
        name: "MKVToolNix",
        dir: "mkvtoolnix",
        repo: "",
        per_page: 0,
        tar: &["--strip-components", "1", "mkvtoolnix/mkvmerge.exe", "mkvtoolnix/mkvextract.exe"],
        probe: "--version",
        prefix: "mkvmerge v",
        gap: 7,
    },
    Spec {
        name: "x264",
        dir: "x264",
        repo: "Patman86/x264-Mod-by-Patman",
        per_page: 20,
        tar: &["x264.exe"],
        probe: "--version",
        prefix: "x264 ",
        gap: 7,
    },
    Spec {
        name: "x265",
        dir: "x265",
        repo: "Patman86/x265-Mod-by-Patman",
        per_page: 20,
        tar: &["x265.exe"],
        probe: "--version",
        prefix: "HEVC encoder version ",
        gap: 7,
    },
    Spec {
        name: "SVT-AV1",
        dir: "svtav1",
        repo: "5fish/SVT-AV1",
        per_page: 100,
        tar: &["SvtAv1EncApp.exe"],
        probe: "--version",
        prefix: "SVT-AV1 [5fish] v",
        gap: 7,
    },
    Spec {
        name: "NVEncC",
        dir: "nvencc",
        repo: "rigaya/NVEnc",
        per_page: 20,
        tar: &["--exclude", "HWEncVppPreview.exe"],
        probe: "--version",
        prefix: "NVEncC (x64) ",
        gap: 7,
    },
    Spec {
        name: "VCEEncC",
        dir: "vceencc",
        repo: "rigaya/VCEEnc",
        per_page: 20,
        tar: &["--exclude", "HWEncVppPreview.exe"],
        probe: "--version",
        // it leaves out the C here
        prefix: "VCEEnc (x64) ",
        gap: 7,
    },
    Spec {
        name: "QSVEncC",
        dir: "qsvencc",
        repo: "rigaya/QSVEnc",
        per_page: 20,
        tar: &["--exclude", "HWEncVppPreview.exe"],
        probe: "--version",
        prefix: "QSVEncC (x64) ",
        gap: 7,
    },
    Spec {
        name: "qaac",
        dir: "qaac",
        repo: "nu774/qaac",
        per_page: 20,
        tar: &["--strip-components", "2", "*/x64/*"],
        // prints the version without Apple's DLLs too; its exit code is 1
        probe: "-h",
        prefix: "qaac ",
        gap: 7,
    },
    Spec {
        name: "opusenc",
        dir: "opus",
        repo: "",
        per_page: 0,
        tar: &["opusenc.exe"],
        probe: "--version",
        // the version is its libopus's
        prefix: "",
        gap: 7,
    },
    Spec {
        name: "dovi_tool",
        dir: "dovi_tool",
        repo: "quietvoid/dovi_tool",
        per_page: 10,
        tar: &["dovi_tool.exe"],
        probe: "--version",
        prefix: "dovi_tool ",
        gap: 7,
    },
    Spec {
        name: "hdr10plus_tool",
        dir: "hdr10plus_tool",
        repo: "quietvoid/hdr10plus_tool",
        per_page: 10,
        tar: &["hdr10plus_tool.exe"],
        probe: "--version",
        prefix: "hdr10plus_tool ",
        gap: 7,
    },
    Spec {
        name: "AviSynth+",
        dir: "avisynth",
        repo: "AviSynth/AviSynthPlus",
        per_page: 20,
        tar: &["--strip-components", "2", "*/x64/AviSynth.dll"],
        probe: "",
        prefix: "",
        gap: 7,
    },
    Spec {
        name: "BestSource",
        dir: "bestsource",
        repo: "vapoursynth/bestsource",
        per_page: 20,
        // named after its version: renamed once unpacked
        tar: &["BestSource-*.dll"],
        probe: "",
        prefix: "",
        gap: 7,
    },
];

impl Tool {
    pub const ALL: [Tool; 14] = [
        Tool::Ffmpeg,
        Tool::Mkvtoolnix,
        Tool::X264,
        Tool::X265,
        Tool::SvtAv1,
        Tool::Nvencc,
        Tool::Vceencc,
        Tool::Qsvencc,
        Tool::Qaac,
        Tool::Opus,
        Tool::DoviTool,
        Tool::Hdr10plusTool,
        Tool::Avisynth,
        Tool::Bestsource,
    ];

    /// Whether Synmux installs and updates it here. On Linux BestSource comes with the filter engine.
    pub fn managed(self) -> bool {
        if cfg!(target_os = "macos") {
            // no use on a Mac; BestSource comes with the filter engine
            return !matches!(self, Tool::Nvencc | Tool::Vceencc | Tool::Qsvencc | Tool::Qaac | Tool::Bestsource);
        }
        cfg!(windows) || self != Tool::Bestsource
    }

    /// The name of its builds in synmux-tools: its project has none, or only for the newest systems.
    pub(super) fn built(self) -> Option<&'static str> {
        match self {
            Tool::Opus if cfg!(windows) => Some("winopusenc"),
            _ if cfg!(windows) => None,
            // SVT-AV1's project has a build for it
            _ if cfg!(target_os = "macos") => match self {
                Tool::Ffmpeg => Some("mac-ffmpeg"),
                Tool::X264 => Some("mac-x264"),
                Tool::X265 => Some("mac-x265"),
                Tool::Opus => Some("mac-opusenc"),
                Tool::Avisynth => Some("mac-avisynth"),
                _ => None,
            },
            Tool::X264 => Some("x264"),
            Tool::X265 => Some("x265"),
            Tool::SvtAv1 => Some("svtav1"),
            Tool::Opus => Some("opusenc"),
            Tool::Avisynth => Some("avisynth"),
            _ => None,
        }
    }

    /// Its repository on GitHub, and how many releases to ask for.
    pub(super) fn source(self) -> (&'static str, u32) {
        match self.built() {
            // all the tools share one list
            Some(_) => ("Trick230/synmux-tools", 100),
            None => (self.spec().repo, self.spec().per_page),
        }
    }

    /// The tools listed on this system.
    pub(super) fn here() -> impl Iterator<Item = Tool> {
        Tool::ALL.into_iter().filter(|t| t.managed())
    }

    /// What tar takes out of the archive.
    pub(super) fn tar(self) -> &'static [&'static str] {
        match self {
            _ if cfg!(windows) => self.spec().tar,
            _ if cfg!(target_os = "macos") => match self {
                Tool::Ffmpeg => &["ffmpeg"],
                Tool::X264 => &["x264"],
                Tool::X265 => &["x265"],
                Tool::SvtAv1 => &["SvtAv1EncApp"],
                Tool::Opus => &["opusenc"],
                Tool::Avisynth => &["libavisynth.dylib"],
                Tool::DoviTool => &["dovi_tool"],
                Tool::Hdr10plusTool => &["hdr10plus_tool"],
                // MKVToolNix is a disk image
                _ => &[],
            },
            Tool::Ffmpeg => &["--strip-components", "2", "--wildcards", "*/bin/ffmpeg"],
            Tool::X264 => &["x264"],
            Tool::X265 => &["x265"],
            Tool::SvtAv1 => &["SvtAv1EncApp"],
            Tool::Opus => &["opusenc"],
            Tool::Avisynth => &["libavisynth.so"],
            Tool::Nvencc => &["--strip-components", "3", "./usr/bin/nvencc"],
            Tool::Vceencc => &["--strip-components", "3", "./usr/bin/vceencc"],
            Tool::Qsvencc => &["--strip-components", "3", "./usr/bin/qsvencc"],
            Tool::DoviTool => &["./dovi_tool"],
            Tool::Hdr10plusTool => &["./hdr10plus_tool"],
            _ => &[],
        }
    }

    /// What comes before the version it prints.
    pub(super) fn prefix(self) -> &'static str {
        match self {
            Tool::Vceencc if !cfg!(windows) => "VCEEncC (x64) ",
            // a release, not a build between two
            Tool::Ffmpeg if cfg!(target_os = "macos") => "ffmpeg version n",
            _ => self.spec().prefix,
        }
    }

    /// A library for script sources: no program to start, no version to read from it, no file of the user's own.
    pub(super) fn is_dll(self) -> bool {
        matches!(self, Tool::Avisynth | Tool::Bestsource)
    }

    /// Needs Microsoft's Visual C++ DLLs, which come with it.
    pub(super) fn needs_vcrt(self) -> bool {
        cfg!(windows) && matches!(self, Tool::SvtAv1 | Tool::DoviTool | Tool::Hdr10plusTool | Tool::Avisynth)
    }

    /// VCEEncC and QSVEncC: of use with one brand of graphics only.
    pub(super) fn is_rigaya(self) -> bool {
        matches!(self, Tool::Vceencc | Tool::Qsvencc)
    }

    /// dovi_tool and hdr10plus_tool: of use for HDR10+ and Dolby Vision sources only.
    pub(super) fn is_hdr(self) -> bool {
        matches!(self, Tool::DoviTool | Tool::Hdr10plusTool)
    }

    pub fn name(self) -> &'static str {
        self.spec().name
    }

    pub(super) fn spec(self) -> &'static Spec {
        &SPECS[self as usize]
    }

    /// A version as it is shown.
    pub(super) fn label(self, version: &str) -> String {
        match self {
            Tool::Ffmpeg if !version.is_empty() && !cfg!(target_os = "macos") => format!("N-{version}"),
            _ => version.to_string(),
        }
    }

    /// Its programs in `tools`; the first one tells the version.
    fn exes(self, tools: &mut Tools) -> Vec<&mut PathBuf> {
        match self {
            Tool::Ffmpeg => vec![&mut tools.ffmpeg],
            Tool::Mkvtoolnix => vec![&mut tools.mkvmerge, &mut tools.mkvextract],
            Tool::X264 => vec![&mut tools.x264],
            Tool::X265 => vec![&mut tools.x265],
            Tool::SvtAv1 => vec![&mut tools.svtav1],
            Tool::Nvencc => vec![&mut tools.nvencc],
            Tool::Vceencc => vec![&mut tools.vceencc],
            Tool::Qsvencc => vec![&mut tools.qsvencc],
            Tool::Qaac => vec![&mut tools.qaac],
            Tool::Opus => vec![&mut tools.opusenc],
            Tool::DoviTool => vec![&mut tools.dovi_tool],
            Tool::Hdr10plusTool => vec![&mut tools.hdr10plus_tool],
            Tool::Avisynth => vec![&mut tools.avisynth],
            Tool::Bestsource => vec![&mut tools.bestsource],
        }
    }

    pub(super) fn files(self, tools: &Tools) -> Vec<PathBuf> {
        self.exes(&mut tools.clone()).into_iter().map(|p| p.clone()).collect()
    }

    pub(super) fn exe(self, tools: &Tools) -> PathBuf {
        self.files(tools).remove(0)
    }

    /// Points `tools` at this tool's programs in `bin`.
    pub(super) fn set(self, tools: &mut Tools, bin: &Path) {
        for p in self.exes(tools) {
            *p = bin.join(p.file_name().unwrap_or_default());
        }
    }
}
