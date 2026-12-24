// Updates of the command-line tools, in each tool's folder: each version is a new folder, used only after its
// sha256 matched (opusenc has none published) and it passed its self-test. The files put in the tools folder by
// hand are never touched.
// Windows only.
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use serde_json::Value;

use crate::convert::encode::{self, Program};
use crate::tools::engine::{
    busy, curl, delete_dir, free_space, hex64, hold, is_id, new_dir, now, real_dir, reparse, save_state, sha256_hex,
    system_dir, tail, value, write_synced, Done, Error, Real, Steps, DAY, FREE_NEEDED, MIN, PASSED,
};
use crate::media::model::{Color, Content, RateMode, VideoCodec};
use crate::media::probe;
use crate::convert::run::{self, Control};
use crate::media::script;
use crate::tools::{self, Tools};

const MARKER: &str = "synmux-tool.txt";
const ORIGINAL: &str = "original";
const AGE: u64 = 3 * DAY;
const LIST_MAX: u64 = 20_000_000;
const MKV_MAX: u64 = 100_000_000;
const ASSET_MAX: u64 = 1_000_000_000;
const MKV_URL: &str = "https://mkvtoolnix.download/windows/releases/";
const OPUS_MAX: u64 = 30_000_000;
const RAREWARES: &str = "https://www.rarewares.org/";
const DOWNLOAD_TIME: Duration = Duration::from_secs(30 * 60);
const UNPACK_TIME: Duration = Duration::from_secs(10 * 60);
const TEST_TIME: Duration = Duration::from_secs(5 * 60);
const FRAMES: usize = 24;
const NO_GPU: &str = "NVEncC cannot be tested without an NVIDIA GPU";
const NO_AMD: &str = "VCEEncC cannot be tested without an AMD graphics card";
const NO_INTEL: &str = "QSVEncC cannot be tested without Intel graphics";
const NOT_AVAILABLE: &str = "Tool updates are not available on this system";
const NO_DEMUXER: &str = "The FFmpeg in use cannot open AviSynth scripts: update it first";
const NO_AVISYNTH: &str = "AviSynth+ is needed to test BestSource: install it first";
const ACCENTS: &str = "AviSynth scripts need Synmux's tools in a folder without accents";
pub const NO_SVT: &str = "SVT-AV1 needs a processor with AVX2. Choose x265 instead.";

/// What this processor can run: the x265 build to fetch, and whether SVT-AV1 and the filter engine can.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Cpu {
    /// AVX2 with BMI2 and FMA.
    Avx2,
    Avx,
    Any,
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
const FILTERS: &[&str] = &[
    "bwdif", "crop", "scale", "setpts", "scdet", "metadata", "cropdetect", "aresample", "aformat", "select", "zscale",
    "format", "settb", "setparams", "split", "libvmaf", "showinfo", "testsrc2", "anullsrc",
];
const ENCODERS: &[&str] = &[
    "ffv1", "rawvideo", "pcm_f32le", "srt", "mov_text", "h264_amf", "hevc_amf", "av1_amf", "h264_qsv", "hevc_qsv", "av1_qsv",
];
const DECODERS: &[&str] = &["h264", "hevc", "av1", "ffv1"];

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
    Avisynth,
    Bestsource,
}

struct Spec {
    name: &'static str,
    dir: &'static str,
    /// on GitHub; "" for MKVToolNix and opusenc, which have their own sites
    repo: &'static str,
    per_page: u32,
    /// what tar takes out of the archive
    tar: &'static [&'static str],
    /// the arguments that print the version, and what comes before it
    probe: &'static str,
    prefix: &'static str,
    /// days between an install and the next automatic one
    gap: u64,
}

const SPECS: [Spec; 12] = [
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
        per_page: 60,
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
        probe: "--check",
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
    pub const ALL: [Tool; 12] = [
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
        Tool::Avisynth,
        Tool::Bestsource,
    ];

    /// A library for script sources: no program to start, no version to read from it, no file of the user's own.
    fn is_dll(self) -> bool {
        matches!(self, Tool::Avisynth | Tool::Bestsource)
    }

    /// VCEEncC and QSVEncC: of use with one brand of graphics only.
    fn is_rigaya(self) -> bool {
        matches!(self, Tool::Vceencc | Tool::Qsvencc)
    }

    pub fn name(self) -> &'static str {
        self.spec().name
    }

    fn spec(self) -> &'static Spec {
        &SPECS[self as usize]
    }

    /// A version as it is shown.
    fn label(self, version: &str) -> String {
        match self {
            Tool::Ffmpeg if !version.is_empty() => format!("N-{version}"),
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
            Tool::Avisynth => vec![&mut tools.avisynth],
            Tool::Bestsource => vec![&mut tools.bestsource],
        }
    }

    fn files(self, tools: &Tools) -> Vec<PathBuf> {
        self.exes(&mut tools.clone()).into_iter().map(|p| p.clone()).collect()
    }

    fn exe(self, tools: &Tools) -> PathBuf {
        self.files(tools).remove(0)
    }

    /// Points `tools` at this tool's programs in `bin`.
    fn set(self, tools: &mut Tools, bin: &Path) {
        for p in self.exes(tools) {
            *p = bin.join(p.file_name().unwrap_or_default());
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// The daily check: only what is installed and due.
    Check,
    /// A click: everything, except what failed its self-test.
    All,
    /// A click on one tool: that one even so.
    One(Tool),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Outcome {
    UpToDate,
    Updated { version: String },
    /// The newest version is one that failed its self-test.
    Skipped,
    NotInstalled,
    /// The user's own build, whose version cannot be read: only a click replaces it.
    Own,
    Failed(String),
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Report {
    /// Another window is updating the tools: nothing was done.
    pub busy: bool,
    pub tools: Vec<(Tool, Outcome)>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Item {
    pub tool: Tool,
    pub name: &'static str,
    pub present: bool,
    /// "" when it cannot be read.
    pub version: String,
    pub status: Status,
    /// When the source last answered; 0: never.
    pub asked: u64,
}

/// Whether the version in use is the newest, as far as the last check knows.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Status {
    Unknown,
    Current,
    Newer(String),
    /// The newest version is one that failed its self-test.
    Skipped(String),
}

// ---------- what is installed ----------

fn updates_root(tools: &Tools) -> PathBuf {
    let d = tools.dir();
    std::path::absolute(&d).unwrap_or(d)
}

/// The folder of a tool's updates in `root`: <root>/<tool>, or an older install's <root>/updates/<tool> as long as
/// the first holds none.
fn tool_dir(root: &Path, tool: Tool) -> PathBuf {
    let name = tool.spec().dir;
    let (new, old) = (root.join(name), root.join("updates").join(name));
    let install = |e: std::fs::DirEntry| e.file_name().to_str().is_some_and(is_id) && e.path().join(MARKER).is_file();
    let used = || new.join("state.txt").is_file() || std::fs::read_dir(&new).into_iter().flatten().flatten().any(install);
    if old.is_dir() && !used() { old } else { new }
}

/// The tools the user put there.
fn originals(tools: &Tools) -> Tools {
    Tools::at(&tools.dir()).absolute()
}

/// Size and time of the user's own file; "" when a program of the tool is not there.
fn stamp(tool: Tool, originals: &Tools) -> String {
    let files = tool.files(originals);
    if tool.is_dll() || !files.iter().all(|p| p.is_file()) {
        return String::new();
    }
    let Ok(m) = std::fs::metadata(&files[0]) else { return String::new() };
    let time = m.modified().ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map_or(0, |d| d.as_nanos());
    format!("{}:{time}", m.len())
}

#[derive(Clone, Debug, Default, PartialEq)]
struct State {
    /// an id, "original" or ""
    current: String,
    checked: u64,
    retry_after: u64,
    skip: String,
    current_sha256: String,
    original_stamp: String,
    original_version: String,
    /// The last check the source answered, the newest usable version it found and that one's `Candidate::sha256`.
    asked: u64,
    latest: String,
    latest_sha256: String,
    /// When `latest_sha256` last changed.
    seen: u64,
}

impl State {
    fn parse(text: &str) -> State {
        let s = |k| value(text, k).unwrap_or_default().to_string();
        let id = |k| Some(s(k)).filter(|v| is_id(v) || v == ORIGINAL).unwrap_or_default();
        let n = |k| s(k).parse().unwrap_or(0);
        State {
            current: id("current"),
            checked: n("checked"),
            retry_after: n("retry_after"),
            skip: s("skip"),
            current_sha256: s("current_sha256"),
            original_stamp: s("original_stamp"),
            original_version: s("original_version"),
            asked: n("asked"),
            latest: s("latest"),
            latest_sha256: s("latest_sha256"),
            seen: n("seen"),
        }
    }

    fn text(&self) -> String {
        format!(
            "current={}\nchecked={}\nretry_after={}\nskip={}\ncurrent_sha256={}\noriginal_stamp={}\noriginal_version={}\nasked={}\nlatest={}\nlatest_sha256={}\nseen={}\n",
            self.current,
            self.checked,
            self.retry_after,
            self.skip,
            self.current_sha256,
            self.original_stamp,
            self.original_version,
            self.asked,
            self.latest,
            self.latest_sha256,
            self.seen
        )
    }
}

fn read_state(dir: &Path) -> std::io::Result<State> {
    match std::fs::read(dir.join("state.txt")) {
        Ok(b) => Ok(State::parse(&String::from_utf8_lossy(&b))),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(State::default()),
        Err(e) => Err(e),
    }
}

/// Whether `id` is a whole install of the tool.
fn has(dir: &Path, tool: Tool, id: &str) -> bool {
    let folder = dir.join(id);
    let mut tools = Tools::at(dir);
    tool.set(&mut tools, &folder.join("bin"));
    is_id(id)
        && real_dir(&folder)
        && folder.join(MARKER).is_file()
        && folder.join(PASSED).is_file()
        && real_dir(&folder.join("bin"))
        && tool.files(&tools).iter().all(|p| p.is_file())
}

fn passed(dir: &Path, id: &str, key: &str) -> String {
    let text = std::fs::read_to_string(dir.join(id).join(PASSED)).unwrap_or_default();
    value(&text, key).unwrap_or_default().to_string()
}

#[derive(Clone, Debug, PartialEq)]
enum Use {
    Update(String),
    Original,
    Nothing,
}

/// What is used: the current update, unless the user's own file changed since it was last looked at; else that
/// file; else the newest update there is.
fn choose(dir: &Path, tool: Tool, s: &State, stamp: &str) -> Use {
    if has(dir, tool, &s.current) && (stamp.is_empty() || stamp == s.original_stamp) {
        return Use::Update(s.current.clone());
    }
    if !stamp.is_empty() {
        return Use::Original;
    }
    let newest = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| e.file_name().into_string().ok())
        .filter(|n| has(dir, tool, n))
        .max();
    newest.map_or(Use::Nothing, Use::Update)
}

fn due(s: &State, tool: Tool, used: &Use, now: u64) -> bool {
    let installed = match used {
        Use::Update(id) => from_id(id),
        _ => None,
    };
    // a time further ahead than any gap is from a clock that was wrong
    let ahead = now + 31 * DAY;
    *used != Use::Nothing
        && now.abs_diff(s.checked) > DAY
        && (now >= s.retry_after || s.retry_after > ahead)
        && installed.is_none_or(|t| now >= t + tool.spec().gap * DAY || t > ahead)
}

/// Points each tool at its current update and keeps that folder from being removed.
#[doc(hidden)]
pub fn overlay(mut tools: Tools) -> Tools {
    if !cfg!(windows) {
        return tools;
    }
    let root = updates_root(&tools);
    let own = originals(&tools);
    for tool in Tool::ALL {
        let dir = tool_dir(&root, tool);
        let stamp = stamp(tool, &own);
        // a second look: an update may have replaced the state and removed the folder in between
        for _ in 0..2 {
            let Use::Update(id) = choose(&dir, tool, &read_state(&dir).unwrap_or_default(), &stamp) else { break };
            if let Ok(marker) = hold(&dir.join(&id).join(MARKER)) {
                tool.set(&mut tools, &dir.join(&id).join("bin"));
                tools.held.push(Arc::new(marker));
                break;
            }
        }
    }
    tools
}

/// Whether the daily check has something to do.
pub fn check_due(tools: &Tools) -> bool {
    if !cfg!(windows) {
        return false;
    }
    let root = updates_root(tools);
    let own = originals(tools);
    Tool::ALL.into_iter().any(|tool| {
        let dir = tool_dir(&root, tool);
        read_state(&dir).is_ok_and(|s| due(&s, tool, &choose(&dir, tool, &s, &stamp(tool, &own)), now()))
    })
}

fn status(tool: Tool, s: &State, used: &Use, version: &str) -> (Status, u64) {
    if *used == Use::Nothing {
        return (Status::Unknown, 0);
    }
    if s.asked > 0 {
        let status = match (number(version), number(&s.latest)) {
            _ if s.latest.is_empty() => Status::Current,
            (used, latest) if used.is_none() || latest > used => {
                if !s.skip.is_empty() && s.latest_sha256 == s.skip {
                    Status::Skipped(tool.label(&s.latest))
                } else {
                    Status::Newer(tool.label(&s.latest))
                }
            }
            _ => Status::Current,
        };
        return (status, s.asked);
    }
    // a state from an older Synmux: the update it installed was the newest then
    match used {
        Use::Update(id) if *id == s.current && s.skip.is_empty() => {
            from_id(id).map_or((Status::Unknown, 0), |t| (Status::Current, t))
        }
        _ => (Status::Unknown, 0),
    }
}

// ---------- versions and dates ----------

fn number(version: &str) -> Option<Vec<u64>> {
    version.split(['.', '+']).map(|p| p.parse().ok()).collect()
}

/// The version that follows `prefix` somewhere in `text`.
fn version_in(text: &str, prefix: &str) -> Option<String> {
    text.match_indices(prefix).find_map(|(i, _)| {
        let rest = &text[i + prefix.len()..];
        let end = rest.find(|c: char| !(c.is_ascii_digit() || c == '.' || c == '+')).unwrap_or(rest.len());
        let v = rest[..end].trim_end_matches(['.', '+']);
        v.starts_with(|c: char| c.is_ascii_digit()).then(|| v.to_string())
    })
}

/// Unix time of a UTC date (Howard Hinnant's algorithm).
fn unix(y: u64, m: u64, d: u64, h: u64, min: u64, s: u64) -> Option<u64> {
    if !(1970..=9999).contains(&y) || !(1..=12).contains(&m) || !(1..=31).contains(&d) || h > 23 || min > 59 || s > 60 {
        return None;
    }
    let y = y - u64::from(m <= 2);
    let yoe = y % 400;
    let doy = (153 * ((m + 9) % 12) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    Some((y / 400 * 146_097 + doe - 719_468) * DAY + h * 3600 + min * 60 + s)
}

/// "2026-11-22T16:03:45Z"
fn date(s: &str) -> Option<u64> {
    let n = |a: usize, b: usize| s.get(a..b)?.parse::<u64>().ok();
    unix(n(0, 4)?, n(5, 7)?, n(8, 10)?, n(11, 13)?, n(14, 16)?, n(17, 19)?)
}

/// The time of an install, from its id.
fn from_id(id: &str) -> Option<u64> {
    let n = |a: usize, b: usize| id.get(a..b)?.parse::<u64>().ok();
    unix(n(0, 4)?, n(4, 6)?, n(6, 8)?, n(9, 11)?, n(11, 13)?, n(13, 15)?)
}

fn old_enough(time: Option<u64>, now: u64) -> bool {
    time.is_some_and(|t| t + AGE <= now)
}

// ---------- what the sites say ----------

#[derive(Debug)]
struct Candidate {
    version: String,
    number: Vec<u64>,
    /// The archive's published hash. opusenc has none: "unverified <URL> <date>", which only tells one download from
    /// another and is never compared with the file.
    sha256: String,
    url: String,
    max: u64,
}

/// A tag or a file name that can go into a URL and be compared.
fn plain(s: &str) -> bool {
    !s.is_empty() && !s.contains("..") && s.chars().all(|c| c.is_ascii_alphanumeric() || "._+-".contains(c))
}

fn digits(s: &str) -> bool {
    !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit())
}

/// The version part of an asset's name, if it is the one wanted; "" where the tag tells the version.
fn asset(tool: Tool, cpu: Cpu, name: &str) -> Option<&str> {
    let between = |start: &str, end: &str| name.strip_prefix(start)?.strip_suffix(end);
    let dotted = |v: &&str| number(v).is_some();
    match tool {
        Tool::Ffmpeg => {
            let (n, hash) = between("ffmpeg-N-", "-win64-gpl.zip")?.split_once("-g")?;
            (digits(n) && !hash.is_empty() && hash.bytes().all(|b| b.is_ascii_hexdigit())).then_some(n)
        }
        Tool::X264 => between("x264-", ".7z").filter(|m| m.contains("-x64-clang")).map(|_| ""),
        Tool::X265 => {
            let build = match cpu {
                Cpu::Avx2 => "-x64-avx2-clang",
                Cpu::Avx => "-x64-avx-clang",
                Cpu::Any => "-x64-x86-64-gcc",
            };
            between("x265-", ".7z").filter(|m| m.contains(build)).map(|_| "")
        }
        Tool::SvtAv1 => [
            "Windows_x86-64_x86-64-v3.tar.xz",
            "Windows_x86-64_x86-64-v3+znver2.tar.xz",
            "Windows_x86-64_ffms2_x86-64-v3.tar.xz",
            "Windows_x86-64_ffms2_x86-64-v3+znver2.tar.xz",
        ]
        .contains(&name)
        .then_some(""),
        Tool::Nvencc => between("NVEncC_", "_x64.7z").filter(dotted).map(|_| ""),
        Tool::Vceencc => between("VCEEncC_", "_x64.7z").filter(dotted).map(|_| ""),
        Tool::Qsvencc => between("QSVEncC_", "_x64.7z").filter(dotted).map(|_| ""),
        Tool::Qaac => between("qaac_", ".zip").filter(dotted).map(|_| ""),
        Tool::Avisynth => {
            let (v, day) = between("AviSynthPlus_", "-filesonly.7z")?.split_once('_')?;
            (number(v).is_some() && digits(day)).then_some(v)
        }
        Tool::Bestsource => between("BestSource-R", "-win64-msvc.zip").filter(|v| digits(v)),
        Tool::Mkvtoolnix | Tool::Opus => None,
    }
}

/// The greatest version among a repository's releases that can be used.
fn github(tool: Tool, cpu: Cpu, json: &str, now: u64) -> Result<Option<Candidate>, String> {
    let v: Value = serde_json::from_str(json).map_err(|e| format!("Unexpected answer from GitHub: {e}"))?;
    let list = v.as_array().ok_or("Unexpected answer from GitHub")?;
    let repo = tool.spec().repo;
    let old = |v: &Value| old_enough(v.as_str().and_then(date), now);
    let release = |r: &Value| {
        if r["draft"].as_bool() != Some(false) || r["prerelease"].as_bool() != Some(false) || !old(&r["published_at"]) {
            return None;
        }
        let tag = r["tag_name"].as_str().filter(|t| plain(t))?;
        let wanted = r["assets"].as_array()?.iter().filter_map(|a| {
            let name = a["name"].as_str()?;
            Some((a, name, asset(tool, cpu, name)?))
        });
        let mut wanted: Vec<_> = wanted.collect();
        // a build without ffms2 is preferred to one with it
        let ffms2 = |name: &str| name.contains("_ffms2_");
        if wanted.iter().any(|w| !ffms2(w.1)) {
            wanted.retain(|w| !ffms2(w.1));
        }
        let [(a, name, in_name)] = wanted[..] else { return None };
        if !plain(name) || !old(&a["updated_at"]) {
            return None;
        }
        let version = if in_name.is_empty() { tag.strip_prefix('v').unwrap_or(tag) } else { in_name };
        let sha = a["digest"].as_str()?.strip_prefix("sha256:").filter(|s| hex64(s))?;
        let url = a["browser_download_url"].as_str()?;
        let want = format!("https://github.com/{repo}/releases/download/{tag}/{name}");
        let max = a["size"].as_u64().filter(|n| (1..=ASSET_MAX).contains(n))?;
        (url.replace("%2B", "+") == want).then_some(())?;
        Some(Candidate {
            number: number(version)?,
            version: version.to_string(),
            sha256: sha.to_ascii_lowercase(),
            url: url.to_string(),
            max,
        })
    };
    // the names may have changed: that must show
    let named = |a: &Value| a["name"].as_str().is_some_and(|n| asset(tool, cpu, n).is_some());
    if !list.iter().any(|r| r["assets"].as_array().is_some_and(|a| a.iter().any(named))) {
        return Err("No usable release found on GitHub".into());
    }
    Ok(list.iter().filter_map(release).max_by(|a, b| a.number.cmp(&b.number)))
}

/// The versions MKVToolNix's listing has folders for, the greatest first.
fn mkv_versions(html: &str) -> Vec<(Vec<u64>, String)> {
    let mut out: Vec<(Vec<u64>, String)> = html
        .split("href=\"./")
        .skip(1)
        .filter_map(|rest| {
            let v = rest.split('"').next()?.strip_suffix('/')?;
            let ok = v.chars().all(|c| c.is_ascii_digit() || c == '.');
            Some((number(v).filter(|_| ok)?, v.to_string()))
        })
        .collect();
    out.sort_by(|a, b| b.0.cmp(&a.0));
    out.dedup();
    out
}

/// The date a folder's listing gives for `file`.
fn mkv_date(html: &str, file: &str) -> Option<u64> {
    let row = html.split_once(&format!("href=\"./{file}\""))?.1;
    let row = row.split("<tr").next()?;
    date(row.split_once("datetime=\"")?.1)
}

fn mkv_sha(sums: &str, file: &str) -> Option<String> {
    sums.lines().find_map(|l| {
        let mut w = l.split_whitespace();
        let (sha, name) = (w.next()?, w.next()?);
        (name.trim_start_matches('*') == file && hex64(sha)).then(|| sha.to_ascii_lowercase())
    })
}

/// The version of the libopus an opus-tools names: "1.6.1-11-g788cc89" -> "1.6.1+11".
fn libopus(name: &str) -> Option<String> {
    let mut parts = name.split('-');
    let mut release: Vec<&str> = parts.next()?.split('.').collect();
    if release.len() == 2 {
        release.push("0");
    }
    let hash = |g: &str| g.strip_prefix('g').is_some_and(|h| !h.is_empty() && h.bytes().all(|b| b.is_ascii_hexdigit()));
    let commits = match (parts.next(), parts.next(), parts.next()) {
        (None, ..) => "0",
        (Some(n), Some(g), None) if digits(n) && hash(g) => n,
        _ => return None,
    };
    (release.len() == 3 && release.iter().all(|p| digits(p))).then(|| format!("{}+{commits}", release.join(".")))
}

/// The x64 zips of RareWares' page; of those old enough, the one with the greatest libopus.
fn rarewares(html: &str, now: u64) -> Result<Option<Candidate>, String> {
    let none = || "No usable release found on rarewares.org".to_string();
    let files = format!("{RAREWARES}files/opus/");
    let mut found = Vec::new();
    for item in html.split("<div class=\"item\">").skip(1) {
        for href in item.split("href=\"").skip(1).filter_map(|r| Some(r.split_once('"')?.0)) {
            let name = href.strip_prefix(&files).and_then(|n| n.strip_prefix("opus-tools-")?.strip_suffix(")-x64.zip"));
            let Some((tools, lib)) = name.and_then(|n| n.split_once("(using libopus ")) else { continue };
            if !plain(tools) || !plain(lib) {
                continue;
            }
            let day = item.split_once("<span class=\"itemDate\">").and_then(|(_, r)| Some(r.split_once("</span>")?.0));
            let day = day.filter(|d| d.len() == 10).ok_or_else(none)?;
            // the page gives no time: counted from the end of that day
            let published = date(&format!("{day}T00:00:00Z")).ok_or_else(none)? + DAY;
            let version = libopus(lib).ok_or_else(none)?;
            let url = format!("{files}opus-tools-{tools}(using%20libopus%20{lib})-x64.zip");
            let sha256 = format!("unverified {url} {day}");
            let number = number(&version).ok_or_else(none)?;
            found.push((published, Candidate { version, number, sha256, url, max: OPUS_MAX }));
        }
    }
    if found.is_empty() {
        return Err(none());
    }
    let old = found.into_iter().filter(|(published, _)| old_enough(Some(*published), now));
    Ok(old.map(|(_, c)| c).max_by(|a, b| a.number.cmp(&b.number)))
}

// ---------- running ----------

/// Why an install did not happen.
enum Why {
    Cancelled,
    /// the version's fault: not tried again by itself
    Bad(String),
    /// the PC's
    Pc(String),
}

impl From<Error> for Why {
    fn from(e: Error) -> Why {
        match e {
            Error::Cancelled => Why::Cancelled,
            Error::Failed(m) => Why::Pc(m),
        }
    }
}

fn timed_out(e: &str) -> bool {
    e.contains(" took longer than ")
}

fn cannot(what: &str, e: std::io::Error) -> Error {
    Error::Failed(format!("Cannot {what}: {e}"))
}

/// No links or junctions anywhere below `dir`.
pub(crate) fn no_links(dir: &Path) -> bool {
    let Ok(entries) = std::fs::read_dir(dir) else { return false };
    entries.into_iter().all(|e| {
        let Ok(path) = e.map(|e| e.path()) else { return false };
        std::fs::symlink_metadata(&path)
            .is_ok_and(|m| !m.file_type().is_symlink() && !reparse(&m) && (!m.is_dir() || no_links(&path)))
    })
}

fn leftovers(dir: &Path, tool: Tool, s: &State) {
    let Ok(entries) = std::fs::read_dir(dir) else { return };
    let mut old: Vec<PathBuf> = entries
        .flatten()
        .filter_map(|e| {
            let name = e.file_name().into_string().ok()?;
            let path = e.path();
            if !real_dir(&path) {
                return None;
            }
            if let Some(id) = name.strip_suffix(".del") {
                return is_id(id).then_some(path);
            }
            // with the user's own file in use, the whole updates stay: they are used again without it
            let kept = name == s.current || (s.current == ORIGINAL && has(dir, tool, &name));
            (is_id(&name) && path.join(MARKER).is_file() && !kept).then_some(path)
        })
        .collect();
    // old .del folders first: they would block the rename
    old.sort_by_key(|p| p.extension().is_none_or(|e| e != "del"));
    for p in old {
        delete_dir(&p);
    }
}

struct Op<'a> {
    steps: &'a dyn Steps,
    ctl: &'a Control,
    /// the tools folder
    root: PathBuf,
    originals: Tools,
}

impl Op<'_> {
    fn check_cancel(&self) -> Result<(), Error> {
        if self.ctl.cancelled() {
            return Err(Error::Cancelled);
        }
        Ok(())
    }

    fn prepare(mut cmd: Command, work: &Path) -> Command {
        cmd.current_dir(work).env("TEMP", work).env("TMP", work);
        cmd
    }

    fn run(&self, cmd: Command, work: &Path, name: &str, timeout: Duration) -> Result<Done, Error> {
        self.steps.run(Self::prepare(cmd, work), name, timeout, self.ctl)
    }

    fn ok(&self, cmd: Command, work: &Path, name: &str, timeout: Duration) -> Result<Done, Error> {
        let done = self.run(cmd, work, name, timeout)?;
        if done.code != Some(0) {
            // mkvtoolnix writes its errors to stdout
            let out = if done.stderr.trim().is_empty() { &done.stdout } else { &done.stderr };
            return Err(Error::Failed(format!("{name} failed: {}", tail(out))));
        }
        Ok(done)
    }

    /// A folder for temporary files, inside the tools folder.
    fn tmp(&self) -> Result<PathBuf, Error> {
        let tmp = self.root.join("tmp");
        std::fs::create_dir_all(&tmp).map_err(|e| cannot("create a temporary folder", e))?;
        Ok(tmp)
    }

    /// The version `exe` prints.
    fn probe(&self, tool: Tool, exe: &Path) -> Result<Option<String>, Error> {
        let mut c = tools::command(exe);
        c.arg(tool.spec().probe);
        match self.run(c, &self.tmp()?, tool.name(), MIN) {
            Ok(d) => {
                let text = format!("{}\n{}", d.stdout, d.stderr);
                Ok(match tool {
                    Tool::Opus => text.split_once("(using libopus ").and_then(|(_, r)| libopus(r.split_once(')')?.0)),
                    _ => version_in(&text, tool.spec().prefix),
                })
            }
            Err(Error::Cancelled) => Err(Error::Cancelled),
            Err(_) => Ok(None),
        }
    }

    fn has_avisynth_demuxer(&self, ffmpeg: &Path) -> Result<bool, Error> {
        let mut c = tools::command(ffmpeg);
        c.args(["-hide_banner", "-h", "demuxer=avisynth"]);
        // its exit code is 0 either way
        Ok(self.ok(c, &self.tmp()?, "ffmpeg", MIN)?.stdout.starts_with("Demuxer "))
    }

    fn fetch(&self, url: &str, work: &Path, to: &Path, max: u64, timeout: Duration) -> Result<(), Error> {
        let mut c = curl(work, to, timeout);
        c.args(["--globoff", "--max-filesize", &max.to_string()]);
        // opusenc has no hash: nothing but that host is accepted
        if url.starts_with(RAREWARES) {
            c.args(["--max-redirs", "0"]);
        }
        c.arg(url);
        self.ok(c, work, "Download", timeout).map(drop).map_err(|e| e.download(url))
    }

    fn read(&self, url: &str) -> Result<String, Error> {
        let tmp = self.tmp()?;
        let to = tmp.join("listing");
        self.fetch(url, &tmp, &to, LIST_MAX, MIN)?;
        let text = std::fs::read(&to).map_err(|e| cannot("read the answer", e));
        let _ = std::fs::remove_file(&to);
        Ok(String::from_utf8_lossy(&text?).into_owned())
    }

    fn latest(&self, tool: Tool) -> Result<Option<Candidate>, Error> {
        let spec = tool.spec();
        if tool == Tool::Opus {
            return Ok(rarewares(&self.read(&format!("{RAREWARES}opus.php"))?, now())?);
        }
        if tool != Tool::Mkvtoolnix {
            let url = format!("https://api.github.com/repos/{}/releases?per_page={}", spec.repo, spec.per_page);
            return Ok(github(tool, self.steps.cpu(), &self.read(&url)?, now())?);
        }
        let versions = mkv_versions(&self.read(MKV_URL)?);
        if versions.is_empty() {
            return Err(Error::Failed("No usable release found on mkvtoolnix.download".into()));
        }
        for (number, version) in versions.into_iter().take(3) {
            let folder = format!("{MKV_URL}{version}/");
            let file = format!("mkvtoolnix-64-bit-{version}.7z");
            if !old_enough(mkv_date(&self.read(&folder)?, &file), now()) {
                continue;
            }
            let sha256 = mkv_sha(&self.read(&format!("{folder}sha256sums.txt"))?, &file)
                .ok_or_else(|| Error::Failed(format!("MKVToolNix lists no sha256 for {file}")))?;
            return Ok(Some(Candidate { url: format!("{folder}{file}"), version, number, sha256, max: MKV_MAX }));
        }
        Ok(None)
    }

    // ---------- self-tests ----------

    fn ffmpeg(&self, tools: &Tools, work: &Path, args: &[&str]) -> Result<(), Error> {
        let mut c = tools::command(&tools.ffmpeg);
        c.args(["-y", "-hide_banner", "-loglevel", "error", "-nostdin"]).args(args);
        self.ok(c, work, "ffmpeg", TEST_TIME).map(drop)
    }

    /// The synthetic clip: 320x240, 24 pictures.
    fn clip(&self, tools: &Tools, work: &Path, ten_bit: bool, to: &[&str]) -> Result<(), Error> {
        let pix = if ten_bit { "yuv420p10le" } else { "yuv420p" };
        let frames = FRAMES.to_string();
        let mut a = vec!["-f", "lavfi", "-i", "testsrc2=size=320x240:rate=24", "-frames:v", &frames, "-pix_fmt", pix];
        a.extend(to);
        self.ffmpeg(tools, work, &a)
    }

    /// A hash per picture (or packet of sound) of `file`, as ffmpeg decodes it; the pictures must be 320x240.
    fn hashes(&self, tools: &Tools, work: &Path, file: &str, video: bool) -> Result<Vec<String>, Error> {
        let mut a = if file.ends_with(".avs") { vec!["-f", "avisynth"] } else { Vec::new() };
        a.extend(["-i", file, "-fps_mode", "passthrough", "-f", "framemd5", "frames.md5"]);
        self.ffmpeg(tools, work, &a)?;
        let path = work.join("frames.md5");
        let text = std::fs::read_to_string(&path).map_err(|e| Error::Failed(format!("{file} does not decode: {e}")))?;
        let _ = std::fs::remove_file(path);
        if video && !text.lines().any(|l| l.starts_with("#dimensions") && l.ends_with("320x240")) {
            return Err(Error::Failed(format!("{file} does not decode to 320x240")));
        }
        let lines = text.lines().filter(|l| !l.starts_with('#'));
        Ok(lines.filter_map(|l| l.rsplit(',').next()).map(|h| h.trim().to_string()).collect())
    }

    fn test(&self, tool: Tool, tools: &Tools, work: &Path) -> Result<(), Error> {
        std::fs::create_dir_all(work).map_err(|e| cannot("create the test folder", e))?;
        match tool {
            Tool::Ffmpeg => self.test_ffmpeg(tools, work),
            Tool::Mkvtoolnix => self.test_mkvtoolnix(tools, work),
            Tool::X264 => self.test_encoder(VideoCodec::X264, true, &tools.x264, tools, work),
            Tool::X265 => self.test_encoder(VideoCodec::X265, true, &tools.x265, tools, work),
            Tool::SvtAv1 => self.test_encoder(VideoCodec::SvtAv1, true, &tools.svtav1, tools, work),
            Tool::Nvencc => self.test_nvencc(tools, work),
            // H.264 only: what a job asks of the others is tried before it
            Tool::Vceencc => self.test_encoder(VideoCodec::AmfH264, false, &tools.vceencc, tools, work),
            Tool::Qsvencc => self.test_encoder(VideoCodec::QsvH264, false, &tools.qsvencc, tools, work),
            Tool::Qaac => self.test_qaac(tools, work),
            Tool::Opus => self.test_opus(tools, work),
            Tool::Avisynth => self.test_avisynth(tools, work),
            Tool::Bestsource => self.test_bestsource(tools, work),
        }
    }

    /// Puts ffmpeg and AviSynth.dll side by side in `work`, which is what opens an .avs; `tools` with that ffmpeg.
    fn beside(&self, tools: &Tools, work: &Path) -> Result<Tools, Error> {
        for (from, name) in [(&tools.ffmpeg, "ffmpeg.exe"), (&tools.avisynth, "AviSynth.dll")] {
            let to = work.join(name);
            std::fs::hard_link(from, &to)
                .or_else(|e| if to.exists() { Err(e) } else { std::fs::copy(from, &to).map(drop) })
                .map_err(|e| cannot("prepare the test", e))?;
        }
        let mut linked = tools.clone();
        linked.ffmpeg = work.join("ffmpeg.exe");
        Ok(linked)
    }

    fn test_avisynth(&self, tools: &Tools, work: &Path) -> Result<(), Error> {
        let tools = self.beside(tools, work)?;
        let script = format!(
            "BlankClip(length={FRAMES}, width=320, height=240, pixel_type=\"YV12\", fps=24, audio_rate=0)\nShowFrameNumber()\n"
        );
        std::fs::write(work.join("test.avs"), script).map_err(|e| cannot("write the script", e))?;
        let h = self.hashes(&tools, work, "test.avs", true)?;
        if h.len() != FRAMES || h.iter().all(|x| *x == h[0]) {
            return Err(Error::Failed("AviSynth+ does not give the pictures of its script".into()));
        }
        Ok(())
    }

    fn test_bestsource(&self, tools: &Tools, work: &Path) -> Result<(), Error> {
        let plugin = script::plain(&tools.bestsource).ok_or_else(|| Error::Failed(ACCENTS.into()))?;
        let tools = self.beside(tools, work)?;
        self.clip(&tools, work, false, &["-c:v", "ffv1", "clip.mkv"])?;
        let text = format!("LoadPlugin(\"{plugin}\")\nBSVideoSource(\"clip.mkv\", cachemode=0)\n");
        std::fs::write(work.join("test.avs"), text).map_err(|e| cannot("write the script", e))?;
        let (from, to) = (self.hashes(&tools, work, "clip.mkv", true)?, self.hashes(&tools, work, "test.avs", true)?);
        if from.len() != FRAMES || from != to {
            return Err(Error::Failed("BestSource does not give the pictures back".into()));
        }
        let index = |e: std::fs::DirEntry| e.file_name().to_string_lossy().ends_with(".bsindex");
        if std::fs::read_dir(work).map_err(|e| cannot("read the test folder", e))?.flatten().any(index) {
            return Err(Error::Failed("BestSource left an index file".into()));
        }
        Ok(())
    }

    fn test_encoder(&self, codec: VideoCodec, ten_bit: bool, exe: &Path, tools: &Tools, work: &Path) -> Result<(), Error> {
        let mut options = codec.defaults();
        options.ten_bit &= ten_bit;
        // the preset at which SVT-AV1 4.3.261225 reports its broken rate control, and still exits 0
        if codec == VideoCodec::SvtAv1 {
            options.preset = codec.presets().iter().position(|p| *p == "6").unwrap_or(options.preset);
        }
        self.clip(tools, work, options.ten_bit, &["-f", "yuv4mpegpipe", "-strict", "-1", "clip.y4m"])?;
        let out = format!("out.{}", encode::video_ext(codec));
        let mut c = tools::command(exe);
        c.args(encode::encoder_args(codec, Program::Rigaya, &options, Content::Film, &Color::default(), (24, 1), &[], &out));
        let c = Self::prepare(c, work);
        // VCEEncC and QSVEncC can hang on an error
        let limit = if matches!(codec, VideoCodec::AmfH264 | VideoCodec::QsvH264) { MIN } else { TEST_TIME };
        let done = self.steps.run_input(c, &work.join("clip.y4m"), "Encoding", limit, self.ctl)?;
        if done.code != Some(0) {
            return Err(Error::Failed(format!("Encoding failed: {}", tail(&done.stderr))));
        }
        if let Some(line) = done.stderr.lines().find(|l| l.contains("Svt[error]")) {
            return Err(Error::Failed(format!("Encoding failed: {line}")));
        }
        let n = self.hashes(tools, work, &out, true)?.len();
        if n != FRAMES {
            return Err(Error::Failed(format!("{n} pictures of {FRAMES}")));
        }
        Ok(())
    }

    /// H.264 on every card; HEVC and AV1, and their 10 bits, only where the card encodes them.
    fn test_nvencc(&self, tools: &Tools, work: &Path) -> Result<(), Error> {
        self.test_encoder(VideoCodec::NvencH264, false, &tools.nvencc, tools, work)?;
        let mut c = tools::command(&tools.nvencc);
        c.arg("--check-features");
        let listed = self.ok(c, work, "NVEncC", MIN)?.stdout;
        // the app's encoder list reads the same lines
        if !listed.lines().any(|l| l.trim() == "Codec: H.264/AVC") {
            return Err(Error::Failed("NVEncC does not list its encoders as expected".into()));
        }
        for (codec, name) in [(VideoCodec::NvencHevc, "Codec: H.265/HEVC"), (VideoCodec::NvencAv1, "Codec: AV1")] {
            let mut section = listed.lines().map(str::trim).skip_while(|l| *l != name);
            if section.next().is_some() {
                let ten_bit = section.take_while(|l| !l.starts_with("Codec:")).any(|l| l.starts_with("10bit depth") && l.ends_with("yes"));
                self.test_encoder(codec, ten_bit, &tools.nvencc, tools, work)?;
            }
        }
        Ok(())
    }

    fn test_ffmpeg(&self, tools: &Tools, work: &Path) -> Result<(), Error> {
        for (kind, heading, names) in [("filter", "Filter ", FILTERS), ("encoder", "Encoder ", ENCODERS), ("decoder", "Decoder ", DECODERS)] {
            for name in names {
                let mut c = tools::command(&tools.ffmpeg);
                c.args(["-hide_banner", "-h"]).arg(format!("{kind}={name}"));
                // its exit code is 0 either way
                if !self.ok(c, work, "ffmpeg", MIN)?.stdout.starts_with(heading) {
                    return Err(Error::Failed(format!("ffmpeg has no {kind} {name}")));
                }
            }
        }

        self.clip(tools, work, true, &["-f", "yuv4mpegpipe", "-strict", "-1", "clip.y4m"])?;
        let mut c = tools::command(&tools.ffmpeg);
        c.args(encode::ffv1_args("ffv1.mkv"));
        let c = Self::prepare(c, work);
        let done = self.steps.run_input(c, &work.join("clip.y4m"), "ffmpeg", TEST_TIME, self.ctl)?;
        if done.code != Some(0) {
            return Err(Error::Failed(format!("ffmpeg failed: {}", tail(&done.stderr))));
        }
        let (from, to) = (self.hashes(tools, work, "clip.y4m", true)?, self.hashes(tools, work, "ffv1.mkv", true)?);
        if from.len() != FRAMES || from != to {
            return Err(Error::Failed("ffmpeg: FFV1 does not give the pictures back".into()));
        }

        // what the app reads of a file: -i, and the first picture's side data
        const HDR: &str = "log-level=none:colorprim=bt2020:transfer=smpte2084:colormatrix=bt2020nc:\
            master-display=G(13250,34500)B(7500,3000)R(34000,16000)WP(15635,16450)L(10000000,1):max-cll=1000,400";
        self.clip(tools, work, true, &["-c:v", "libx265", "-preset", "ultrafast", "-x265-params", HDR, "hdr.mkv"])?;
        let mut c = tools::command(&tools.ffmpeg);
        c.args(["-hide_banner", "-i", "hdr.mkv"]);
        // exits with an error: there is no output
        let text = self.run(c, work, "ffmpeg", MIN)?.stderr;
        let info = probe::parse_ffmpeg(&text);
        let read = info.streams.first().is_some_and(|s| {
            s.codec == "hevc"
                && s.video.as_ref().is_some_and(|v| {
                    let c = &v.color;
                    (v.width, v.height, v.fps) == (320, 240, Some((24, 1)))
                        && (c.primaries, c.transfer, c.matrix) == (Some(9), Some(16), Some(9))
                })
        });
        if !read || !text.contains("yuv420p10le") {
            return Err(Error::Failed("ffmpeg -i describes a file in a way that is not understood".into()));
        }
        let mut c = tools::command(&tools.ffmpeg);
        c.args(["-hide_banner", "-nostdin", "-i", "hdr.mkv", "-map", "0:0", "-frames:v", "1", "-vf", "showinfo", "-f", "null", "-"]);
        let mut color = Color::default();
        for line in self.ok(c, work, "ffmpeg", MIN)?.stderr.lines() {
            probe::parse_side_data(line, &mut color);
        }
        if color.mastering.is_none() || color.cll != Some((1000, 400)) {
            return Err(Error::Failed("ffmpeg shows the HDR data in a way that is not understood".into()));
        }
        Ok(())
    }

    fn test_mkvtoolnix(&self, tools: &Tools, work: &Path) -> Result<(), Error> {
        // mkvextract does not know every codec
        self.clip(tools, work, false, &["-c:v", "libx264", "-preset", "ultrafast", "clip.mkv"])?;
        std::fs::write(work.join("chapters.txt"), "CHAPTER01=00:00:00.000\nCHAPTER01NAME=One\n")
            .map_err(|e| cannot("write the chapters", e))?;
        let mut c = tools::command(&tools.mkvmerge);
        c.args(["-o", "out.mkv", "--chapters", "chapters.txt", "clip.mkv"]);
        self.ok(c, work, "mkvmerge", TEST_TIME)?;
        let mut c = tools::command(&tools.mkvmerge);
        c.args(["--ui-language", "en", "-J", "out.mkv"]);
        let info = probe::parse_mkvmerge(&self.ok(c, work, "mkvmerge", MIN)?.stdout)?;
        if !info.supported || info.tracks.len() != 1 || info.chapters != 1 {
            return Err(Error::Failed("mkvmerge -J does not describe the muxed file".into()));
        }
        let mut c = tools::command(&tools.mkvextract);
        c.args(["out.mkv", "tracks", "0:track.bin"]);
        self.ok(c, work, "mkvextract", TEST_TIME)?;
        if !std::fs::metadata(work.join("track.bin")).is_ok_and(|m| m.len() > 0) {
            return Err(Error::Failed("mkvextract wrote no track".into()));
        }
        Ok(())
    }

    fn test_qaac(&self, tools: &Tools, work: &Path) -> Result<(), Error> {
        self.ffmpeg(tools, work, &["-f", "lavfi", "-i", "sine=duration=1", "-c:a", "pcm_f32le", "sound.wav"])?;
        let mut c = tools::command(&tools.qaac);
        c.args(encode::qaac_args(RateMode::Cvbr, 128, "", "out.m4a"));
        let c = Self::prepare(c, work);
        let done = self.steps.run_input(c, &work.join("sound.wav"), "qaac", TEST_TIME, self.ctl)?;
        if done.code != Some(0) {
            return Err(Error::Failed(format!("qaac failed: {}", tail(&done.stderr))));
        }
        if self.hashes(tools, work, "out.m4a", false)?.is_empty() {
            return Err(Error::Failed("qaac wrote no sound".into()));
        }
        Ok(())
    }

    fn test_opus(&self, tools: &Tools, work: &Path) -> Result<(), Error> {
        self.ffmpeg(tools, work, &["-f", "lavfi", "-i", "sine=duration=1", "-c:a", "pcm_f32le", "sound.wav"])?;
        let mut c = tools::command(&tools.opusenc);
        c.args(encode::opus_args(RateMode::Vbr, 128, "", "out.opus"));
        let c = Self::prepare(c, work);
        let done = self.steps.run_input(c, &work.join("sound.wav"), "opusenc", TEST_TIME, self.ctl)?;
        if done.code != Some(0) {
            return Err(Error::Failed(format!("opusenc failed: {}", tail(&done.stderr))));
        }
        if self.hashes(tools, work, "out.opus", false)?.is_empty() {
            return Err(Error::Failed("opusenc wrote no sound".into()));
        }
        Ok(())
    }

    fn has_gpu(&self, exe: &Path) -> Result<(), Error> {
        let mut c = tools::command(exe);
        c.arg("--check-device");
        let done = self.run(c, &self.tmp()?, "NVEncC", MIN)?;
        if done.code != Some(0) || !format!("{}{}", done.stdout, done.stderr).contains("DeviceId") {
            return Err(Error::Failed(NO_GPU.into()));
        }
        Ok(())
    }

    /// Whether `ffmpeg` encodes something with the graphics `tool` is for.
    fn has_card(&self, tool: Tool, ffmpeg: &Path) -> Result<(), Error> {
        let (names, why) = match tool {
            Tool::Vceencc => (["h264_amf", "hevc_amf", "av1_amf"], NO_AMD),
            _ => (["h264_qsv", "hevc_qsv", "av1_qsv"], NO_INTEL),
        };
        if !ffmpeg.is_file() {
            return Err(Error::Failed(format!("ffmpeg not found: it is needed to test {}", tool.name())));
        }
        for name in names {
            if self.run(run::encoder_trial(ffmpeg, name), &self.tmp()?, "ffmpeg", MIN)?.code == Some(0) {
                return Ok(());
            }
        }
        Err(Error::Failed(why.into()))
    }

    // ---------- one tool ----------

    fn save(&self, dir: &Path, s: &State) -> Result<(), Error> {
        std::fs::create_dir_all(dir).and_then(|()| save_state(dir, &s.text())).map_err(|e| cannot("save the tool state", e))
    }

    /// The state, brought up to date with what happened to the files since it was written.
    fn state(&self, tool: Tool, dir: &Path) -> Result<State, Error> {
        let mut s = read_state(dir).map_err(|e| cannot("read the tool state", e))?;
        let before = s.clone();
        // an installed program that vanished (an antivirus): that archive is not fetched again by itself
        if is_id(&s.current) && !has(dir, tool, &s.current) && !s.current_sha256.is_empty() {
            s.skip = std::mem::take(&mut s.current_sha256);
            s.current.clear();
            s.retry_after = now() + tool.spec().gap * DAY;
        }
        let stamp = stamp(tool, &self.originals);
        if stamp != s.original_stamp {
            s.original_version = match stamp.is_empty() {
                true => String::new(),
                false => self.probe(tool, &tool.exe(&self.originals))?.unwrap_or_default(),
            };
            // the user put another file there: it takes over, unless it is older than the update
            if !stamp.is_empty() && has(dir, tool, &s.current) {
                let update = number(&passed(dir, &s.current, "version"));
                if number(&s.original_version).is_none_or(|own| update.is_none_or(|u| own >= u)) {
                    s.current = ORIGINAL.into();
                    s.current_sha256.clear();
                }
            }
            s.original_stamp = stamp;
        }
        if s != before {
            self.save(dir, &s)?;
        }
        Ok(s)
    }

    fn version(&self, tool: Tool, dir: &Path, s: &State, used: &Use) -> Result<String, Error> {
        Ok(match used {
            Use::Update(id) => passed(dir, id, "version"),
            Use::Original if !s.original_version.is_empty() && s.original_stamp == stamp(tool, &self.originals) => {
                s.original_version.clone()
            }
            Use::Original => self.probe(tool, &tool.exe(&self.originals))?.unwrap_or_default(),
            Use::Nothing => String::new(),
        })
    }

    fn update(&self, tool: Tool, kind: Kind, stage: &mut dyn FnMut(&str, f32)) -> Result<Outcome, Error> {
        let dir = tool_dir(&self.root, tool);
        let mut s = self.state(tool, &dir)?;
        let used = choose(&dir, tool, &s, &stamp(tool, &self.originals));
        let check = kind == Kind::Check;
        if real_dir(&dir) && (has(&dir, tool, &s.current) || (s.current == ORIGINAL && !s.original_stamp.is_empty())) {
            leftovers(&dir, tool, &s);
        }
        if check && !due(&s, tool, &used, now()) {
            return Ok(if used == Use::Nothing { Outcome::NotInstalled } else { Outcome::UpToDate });
        }
        // there is no SVT-AV1 build for this processor: nothing is asked or fetched
        if tool == Tool::SvtAv1 && self.steps.cpu() != Cpu::Avx2 {
            if used == Use::Nothing {
                return Ok(Outcome::NotInstalled);
            }
            s.checked = now();
            s.asked = s.checked;
            s.latest.clear();
            s.latest_sha256.clear();
            self.save(&dir, &s)?;
            return Ok(Outcome::UpToDate);
        }
        // useless without Apple's DLLs, which cannot be fetched
        // and the libraries for scripts, VCEEncC and QSVEncC only by their own click
        if used == Use::Nothing && (tool == Tool::Qaac || ((tool.is_dll() || tool.is_rigaya()) && !matches!(kind, Kind::One(_)))) {
            return Ok(Outcome::NotInstalled);
        }
        // nothing is asked of GitHub for a card that is not there
        if used == Use::Nothing && tool.is_rigaya() {
            self.has_card(tool, &overlay(self.originals.clone()).ffmpeg)?;
        }
        stage("Checking", 0.0);
        let installed = number(&self.version(tool, &dir, &s, &used)?);
        let checked = s.checked;
        s.checked = now();
        if check && installed.is_none() {
            self.save(&dir, &s)?;
            return Ok(Outcome::Own);
        }
        let found = match self.latest(tool) {
            Ok(c) => c,
            Err(e) => {
                if e != Error::Cancelled {
                    self.save(&dir, &s)?;
                }
                return Err(e);
            }
        };
        s.asked = now();
        let before = std::mem::take(&mut s.latest_sha256);
        (s.latest, s.latest_sha256) = found.as_ref().map(|c| (c.version.clone(), c.sha256.clone())).unwrap_or_default();
        if s.latest_sha256 != before || s.seen > now() {
            s.seen = now();
        }
        let newer = found.filter(|c| installed.is_none_or(|i| c.number > i));
        let skipped = newer.as_ref().is_some_and(|c| c.sha256 == s.skip && !matches!(kind, Kind::One(_)));
        let Some(c) = newer.filter(|_| !skipped) else {
            self.save(&dir, &s)?;
            return Ok(if skipped { Outcome::Skipped } else { Outcome::UpToDate });
        };
        // opusenc has no published hash: the daily check also waits since it first saw the download
        if check && tool == Tool::Opus && now().abs_diff(s.seen) < AGE {
            self.save(&dir, &s)?;
            return Ok(Outcome::UpToDate);
        }
        // after a cancel: still due, but what was found is known
        let cancelled = State { checked, ..s.clone() };
        match self.install(tool, &dir, &mut s, &used, &c, check, stage) {
            Ok(()) => Ok(Outcome::Updated { version: tool.label(&c.version) }),
            Err(Why::Cancelled) => {
                let _ = self.save(&dir, &cancelled);
                Err(Error::Cancelled)
            }
            Err(Why::Pc(why)) => {
                self.save(&dir, &s)?;
                Err(Error::Failed(why))
            }
            Err(Why::Bad(why)) => {
                s.skip = c.sha256.clone();
                s.retry_after = now() + 7 * DAY;
                self.save(&dir, &s)?;
                Err(Error::Failed(format!("The new {} failed: {why}", tool.name())))
            }
        }
    }

    /// Downloads, unpacks and tests `c` in a new folder, then makes it the current one.
    #[allow(clippy::too_many_arguments)]
    fn install(
        &self,
        tool: Tool,
        dir: &Path,
        s: &mut State,
        used: &Use,
        c: &Candidate,
        check: bool,
        stage: &mut dyn FnMut(&str, f32),
    ) -> Result<(), Why> {
        let in_use = overlay(self.originals.clone());
        if tool != Tool::Ffmpeg && !in_use.ffmpeg.is_file() {
            return Err(Why::Pc(format!("ffmpeg not found: it is needed to test {}", tool.name())));
        }
        let exists = *used != Use::Nothing;
        if tool == Tool::Nvencc && exists {
            self.has_gpu(&in_use.nvencc)?;
        }
        if tool == Tool::Nvencc && !exists && !self.steps.nvenc() {
            return Err(Why::Pc(NO_GPU.into()));
        }
        if tool.is_rigaya() && exists {
            self.has_card(tool, &in_use.ffmpeg)?;
        }
        if tool.is_dll() && !self.has_avisynth_demuxer(&in_use.ffmpeg)? {
            return Err(Why::Pc(NO_DEMUXER.into()));
        }
        if tool.is_dll() && script::shared(&in_use.ffmpeg) {
            return Err(Why::Pc(script::SHARED.into()));
        }
        if tool == Tool::Bestsource && !in_use.avisynth.is_file() {
            return Err(Why::Pc(NO_AVISYNTH.into()));
        }
        if tool == Tool::Bestsource && script::plain(&self.root).is_none() {
            return Err(Why::Pc(ACCENTS.into()));
        }
        if free_space(&self.root).is_some_and(|n| n < FREE_NEEDED) {
            return Err(Why::Pc("Updating the tools needs 3 GB of free disk space".into()));
        }
        std::fs::create_dir_all(dir).map_err(|e| cannot("create the tool folder", e))?;
        if !real_dir(dir) {
            return Err(Why::Pc(format!("{} is a link: {} cannot be installed there", dir.display(), tool.name())));
        }
        let mut new = new_dir(dir, MARKER, "tool")?;
        let (folder, tmp) = (new.0.clone(), new.0.join("tmp"));
        // the automatic check downloads nothing on a PC where the test cannot pass
        if check {
            self.test(tool, &in_use, &tmp.join("current"))?;
        }

        stage("Downloading", 0.1);
        let archive = tmp.join("archive");
        self.fetch(&c.url, &tmp, &archive, c.max, DOWNLOAD_TIME)?;
        let data = std::fs::read(&archive).map_err(|e| {
            // removed or blocked by an antivirus: not downloaded again every day
            s.retry_after = now() + 7 * DAY;
            cannot("read the download", e)
        })?;
        // opusenc has no published hash: only that it is a zip
        if tool == Tool::Opus {
            if !data.starts_with(b"PK\x03\x04") {
                return Err(Why::Pc("opusenc: the download is not a zip file".into()));
            }
        } else if sha256_hex(&data) != c.sha256 {
            return Err(Why::Pc(format!("{}: the download does not match its sha256", tool.name())));
        }
        drop(data);
        // whatever fails from here on, the same download is not repeated every day
        s.retry_after = now() + 7 * DAY;

        stage("Unpacking", 0.6);
        let bin = folder.join("bin");
        std::fs::create_dir(&bin).map_err(|e| cannot("create the tool folder", e))?;
        let mut tar = tools::command(&system_dir().join("tar.exe"));
        tar.args(["-xf", "..\\tmp\\archive"]).args(tool.spec().tar);
        let done = self.run(tar, &bin, "Unpacking", UNPACK_TIME)?;
        if done.code != Some(0) {
            let why = format!("unpacking: {}", tail(&done.stderr));
            // a full disk, or a tar that cannot read xz: the PC's fault
            let mut tar = tools::command(&system_dir().join("tar.exe"));
            tar.arg("--version");
            let pc = free_space(&self.root).is_some_and(|n| n < FREE_NEEDED)
                || !self.run(tar, &bin, "Unpacking", MIN)?.stdout.contains("liblzma");
            return Err(if pc { Why::Pc(why) } else { Why::Bad(why) });
        }
        if tool == Tool::Bestsource {
            // if it is not there, the check below says so
            let _ = std::fs::rename(bin.join(format!("BestSource-R{}-win64-msvc.dll", c.version)), bin.join("BestSource.dll"));
        }
        let mut new_tools = in_use.clone();
        tool.set(&mut new_tools, &bin);
        let regular = |p: &PathBuf| std::fs::symlink_metadata(p).is_ok_and(|m| m.is_file() && !reparse(&m));
        if !no_links(&bin) || !tool.files(&new_tools).iter().all(regular) {
            return Err(Why::Bad("the archive does not hold the programs expected".into()));
        }
        if tool == Tool::Qaac && exists {
            copy_apple_dlls(&in_use.qaac, &bin).map_err(|e| cannot("copy QTfiles64", e))?;
        }

        stage("Testing", 0.75);
        if tool == Tool::Mkvtoolnix && !tool.files(&new_tools).iter().all(|p| self.steps.signed(p)) {
            return Err(Why::Bad("its signature is not valid".into()));
        }
        if tool == Tool::Nvencc && !exists {
            self.has_gpu(&new_tools.nvencc)?;
        }
        if !tool.is_dll() {
            let started = Instant::now();
            let version = self.probe(tool, &tool.exe(&new_tools))?;
            if version.as_deref().and_then(number).as_ref() != Some(&c.number) {
                // nothing read, and nothing from the current one either: the PC's fault
                let pc = version.is_none()
                    && (started.elapsed() >= MIN || (exists && self.probe(tool, &tool.exe(&in_use))?.is_none()));
                let why = format!("its version reads {}, not {}", version.unwrap_or_else(|| "nothing".into()), c.version);
                return Err(if pc { Why::Pc(why) } else { Why::Bad(why) });
            }
        }
        // asked of a new one only: the one in use may be the user's own
        if tool == Tool::Ffmpeg && !self.has_avisynth_demuxer(&new_tools.ffmpeg)? {
            return Err(Why::Bad("it cannot open AviSynth scripts".into()));
        }
        match self.test(tool, &new_tools, &tmp.join("new")) {
            Ok(()) => {}
            Err(Error::Cancelled) => return Err(Why::Cancelled),
            Err(Error::Failed(why)) if timed_out(&why) => return Err(Why::Pc(why)),
            Err(Error::Failed(why)) => {
                if exists {
                    match self.test(tool, &in_use, &tmp.join("again")) {
                        Ok(()) => {}
                        Err(Error::Cancelled) => return Err(Why::Cancelled),
                        Err(_) => {
                            let name = tool.name();
                            return Err(Why::Pc(format!("The test of {name} fails on this PC, with the current one too: {why}")));
                        }
                    }
                }
                return Err(Why::Bad(format!("self-test: {why}")));
            }
        }

        stage("Finishing", 0.95);
        // a scanner may hold a new file for a moment
        let mut tries = 0;
        while let Err(e) = std::fs::remove_dir_all(&tmp) {
            if tries == 20 {
                return Err(cannot("finish the update", e).into());
            }
            tries += 1;
            std::thread::sleep(Duration::from_millis(100));
        }
        write_synced(&folder.join(PASSED), &format!("version={}\nsha256={}\n", c.version, c.sha256))
            .map_err(|e| cannot("finish the update", e))?;
        self.check_cancel()?;
        let mut next = s.clone();
        next.current = folder.file_name().and_then(|n| n.to_str()).unwrap_or_default().to_string();
        next.current_sha256 = c.sha256.clone();
        next.retry_after = 0;
        if next.skip == c.sha256 {
            next.skip.clear();
        }
        self.save(dir, &next)?;
        *s = next;
        new.1 = true;
        Ok(())
    }

    fn item(&self, tool: Tool) -> Item {
        let dir = tool_dir(&self.root, tool);
        let s = read_state(&dir).unwrap_or_default();
        let stamp = stamp(tool, &self.originals);
        let used = choose(&dir, tool, &s, &stamp);
        let in_use = self.version(tool, &dir, &s, &used).unwrap_or_default();
        let (status, asked) = status(tool, &s, &used, &in_use);
        Item {
            tool,
            name: tool.name(),
            present: used != Use::Nothing,
            version: tool.label(&in_use),
            status,
            asked,
        }
    }
}

/// Apple's DLLs are not in qaac's archive: the ones beside the qaac in use come along.
fn copy_apple_dlls(qaac: &Path, bin: &Path) -> std::io::Result<()> {
    let from = qaac.with_file_name("QTfiles64");
    if !from.is_dir() {
        return Ok(());
    }
    let to = bin.join("QTfiles64");
    std::fs::create_dir_all(&to)?;
    for e in std::fs::read_dir(from)? {
        let e = e?;
        if e.path().is_file() {
            std::fs::copy(e.path(), to.join(e.file_name()))?;
        }
    }
    Ok(())
}

fn op<'a>(steps: &'a dyn Steps, tools: &Tools, ctl: &'a Control) -> Op<'a> {
    Op { steps, ctl, root: updates_root(tools), originals: originals(tools) }
}

/// What there is of each tool. Runs programs for their versions: not for the UI thread.
pub fn list(tools: &Tools, control: &Control) -> Vec<Item> {
    list_with(&Real, tools, control)
}

#[doc(hidden)]
pub fn list_with(steps: &dyn Steps, tools: &Tools, control: &Control) -> Vec<Item> {
    let op = op(steps, tools, control);
    Tool::ALL.into_iter().map(|t| op.item(t)).collect()
}

/// Updates the tools. `progress` gets the stage and a fraction 0..1. One tool failing does not stop the others.
/// A cancelled `control` stays cancelled: give each call a new one.
pub fn update(tools: &Tools, kind: Kind, control: &Control, progress: &mut dyn FnMut(String, f32)) -> Result<Report, Error> {
    update_with(&Real, tools, kind, control, progress)
}

#[doc(hidden)]
pub fn update_with(
    steps: &dyn Steps,
    tools: &Tools,
    kind: Kind,
    control: &Control,
    progress: &mut dyn FnMut(String, f32),
) -> Result<Report, Error> {
    if !cfg!(windows) {
        return Err(Error::Failed(NOT_AVAILABLE.into()));
    }
    let op = op(steps, tools, control);
    let Some(_lock) = busy(&op.root)? else { return Ok(Report { busy: true, tools: Vec::new() }) };
    // an older Synmux, which may be running too, locks only the one in updates
    let older = op.root.join("updates");
    let _older = match older.is_dir() {
        true => match busy(&older)? {
            Some(lock) => Some(lock),
            None => return Ok(Report { busy: true, tools: Vec::new() }),
        },
        false => None,
    };
    let wanted = match kind {
        Kind::One(tool) => vec![tool],
        _ => Tool::ALL.to_vec(),
    };
    let mut report = Report::default();
    for (i, &tool) in wanted.iter().enumerate() {
        op.check_cancel()?;
        let mut stage = |what: &str, f: f32| progress(format!("{what} {}", tool.name()), (i as f32 + f) / wanted.len() as f32);
        let outcome = match op.update(tool, kind, &mut stage) {
            Ok(o) => o,
            Err(Error::Cancelled) => return Err(Error::Cancelled),
            Err(Error::Failed(why)) => Outcome::Failed(why),
        };
        report.tools.push((tool, outcome));
    }
    progress("Done".to_string(), 1.0);
    Ok(report)
}

/// Whether the file carries a valid Authenticode signature; revocation is not looked up.
#[cfg(windows)]
pub(crate) fn signed(exe: &Path) -> bool {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Security::WinTrust::{
        WinVerifyTrust, WINTRUST_ACTION_GENERIC_VERIFY_V2, WINTRUST_DATA, WINTRUST_FILE_INFO, WTD_CACHE_ONLY_URL_RETRIEVAL,
        WTD_CHOICE_FILE, WTD_REVOKE_NONE, WTD_STATEACTION_CLOSE, WTD_STATEACTION_VERIFY, WTD_UI_NONE,
    };
    let path: Vec<u16> = exe.as_os_str().encode_wide().chain(Some(0)).collect();
    // SAFETY: zeroed structures are valid; they and the path outlive both calls, the second frees the state.
    unsafe {
        let mut file: WINTRUST_FILE_INFO = std::mem::zeroed();
        file.cbStruct = size_of::<WINTRUST_FILE_INFO>() as u32;
        file.pcwszFilePath = path.as_ptr();
        let mut data: WINTRUST_DATA = std::mem::zeroed();
        data.cbStruct = size_of::<WINTRUST_DATA>() as u32;
        data.dwUIChoice = WTD_UI_NONE;
        data.fdwRevocationChecks = WTD_REVOKE_NONE;
        data.dwUnionChoice = WTD_CHOICE_FILE;
        data.Anonymous.pFile = &mut file;
        data.dwStateAction = WTD_STATEACTION_VERIFY;
        data.dwProvFlags = WTD_CACHE_ONLY_URL_RETRIEVAL;
        let mut action = WINTRUST_ACTION_GENERIC_VERIFY_V2;
        let ok = WinVerifyTrust(std::ptr::null_mut(), &mut action, (&mut data as *mut WINTRUST_DATA).cast()) == 0;
        data.dwStateAction = WTD_STATEACTION_CLOSE;
        WinVerifyTrust(std::ptr::null_mut(), &mut action, (&mut data as *mut WINTRUST_DATA).cast());
        ok
    }
}

#[cfg(not(windows))]
pub(crate) fn signed(_: &Path) -> bool {
    false
}

#[cfg(all(test, windows))]
mod tests {
    use super::{libopus, number, rarewares, unix, DAY};

    #[test]
    fn an_unsigned_file_is_not_signed() {
        assert!(!super::signed(&std::env::current_exe().unwrap()));
    }

    const X64: &str = "https://www.rarewares.org/files/opus/opus-tools-0.2-52-g5f894e9(using libopus 1.6.1-11-g788cc89)-x64.zip";

    fn item(date: &str, links: &[&str]) -> String {
        let links: String = links.iter().map(|l| format!("<li><a href=\"{l}\">Download</a></li>\n")).collect();
        format!(
            "<div class=\"item\">\n   <a name=\"opus-tools\"></a><h3><a href=\"#opus-tools\">opus-tools-0.2-52-g5f894e9</a></h3>\n   \
             <span class=\"itemDate\">{date}</span>\n{links}</div>\n"
        )
    }

    #[test]
    fn rarewares_page_gives_the_x64_zip() {
        let now = unix(2026, 12, 23, 0, 0, 0).unwrap();
        let page = item("2026-03-30", &[&X64.replace("-x64", "-win32"), X64]);
        let c = rarewares(&page, now).unwrap().unwrap();
        let url = X64.replace(' ', "%20");
        assert_eq!((c.version.as_str(), &c.number), ("1.6.1+11", &vec![1, 6, 1, 11]));
        assert_eq!((c.sha256, c.url), (format!("unverified {url} 2026-03-30"), url));
        // the greatest that is old enough, whatever the order
        let other = |lib: &str| X64.replace("1.6.1-11-g788cc89", lib);
        let two = item("2026-03-30", &[X64]) + &item("2026-04-30", &[&other("1.7")]);
        assert_eq!(rarewares(&two, now).unwrap().unwrap().version, "1.7.0+0");
        let two = item("2026-12-20", &[&other("1.7")]) + &item("2026-03-30", &[X64]);
        assert_eq!(rarewares(&two, now).unwrap().unwrap().version, "1.6.1+11");
        // three days from the end of its day
        let page = item("2026-03-30", &[X64]);
        let end = unix(2026, 3, 31, 0, 0, 0).unwrap();
        assert!(rarewares(&page, end + 3 * DAY - 1).unwrap().is_none());
        assert!(rarewares(&page, end + 3 * DAY).unwrap().is_some());
    }

    #[test]
    fn a_changed_rarewares_page_is_an_error() {
        let now = unix(2026, 12, 23, 0, 0, 0).unwrap();
        let bad = [
            String::new(),
            item("2026-03-30", &[]),
            item("2026-03-30", &[&X64.replace("-x64", "-win32")]),
            item("", &[X64]),
            item("30-03-2026", &[X64]),
            item("2026-03-30", &[&X64.replace("www.rarewares.org", "example.com")]),
            item("2026-03-30", &[&X64.replace("https:", "http:")]),
            item("2026-03-30", &[&X64.replace("g5f894e9", "g5f894e9;x")]),
            item("2026-03-30", &[&X64.replace("g5f894e9", "../x")]),
            item("2026-03-30", &[&X64.replace("1.6.1-11-g788cc89", "1.6.1-rc1")]),
            // the date of another item is not this one's
            item("2026-03-30", &[]) + &format!("<div class=\"item\"><a href=\"{X64}\">x</a></div>"),
        ];
        for page in bad {
            assert!(rarewares(&page, now).is_err(), "{page}");
        }
    }

    #[test]
    fn libopus_versions() {
        for (name, version) in [("1.6.1-11-g788cc89", "1.6.1+11"), ("1.6.1", "1.6.1+0"), ("1.7", "1.7.0+0")] {
            assert_eq!(libopus(name).as_deref(), Some(version));
        }
        for name in ["", "1", "1.6.1.2", "1.6-rc", "1.6.1-11", "1.6.1-11-788cc89", "1.6.1-x-g788cc89", "1.6.1-11-g788cc89-dirty"] {
            assert_eq!(libopus(name), None, "{name}");
        }
        let n = |name: &str| number(&libopus(name).unwrap()).unwrap();
        assert!(n("1.6.1") < n("1.6.1-2-gab") && n("1.6.1-2-gab") < n("1.6.1-11-gab") && n("1.6.1-11-gab") < n("1.7"));
    }
}
