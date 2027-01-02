// Running a job: the children (all in one Windows Job Object), the pipes between them, progress, the checks
// that a result is complete, and the final non-overwriting move. No GUI code in here.
use std::collections::VecDeque;
use std::ffi::OsString;
use std::io::{BufReader, BufWriter, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use crate::convert::chunk;
use crate::convert::encode::{self, EncodedVideo, MuxInput, MuxTrack, Source};
use crate::tools::engine::{self, Engine};
use crate::filters::filter;
use crate::media::model::{AudioCodec, AudioPick, Color, Container, Content, Crop, Deint, Filters, Job, Kind, Media, Mode, Options, Rate, RateMode, Rotate, State, Track, VideoCodec, VideoInfo, VideoOptions, Volume};
use crate::filters::preview::{Before, Picture, Request, Shown};
use crate::media::probe::{self, MkAttachment};
use crate::convert::quality;
use crate::convert::scenes;
use crate::convert::trim;
use crate::media::script::{self, Host};
use crate::tools::{self, Tools};
use crate::tools::updates::{self, NO_SVT};

mod burn;
mod cards;
mod cut;
mod dynamic;
mod edits;
mod files;
mod join;
mod kept;
mod left;
mod parts;
mod prepared;
mod preview;
mod process;
mod pth;
mod search;
mod tone;

pub(crate) use dynamic::{count_rpus, count_scenes};
pub use cards::{encoder_works, hardware_encoders, nvenc_encoders};
pub use files::{make_ready, model_stamp, move_noreplace, place, read_script, NotReady, MARKER};
pub use pth::pytorch_ready;
use pth::{converted as torch, models_dir};
use files::{check_model, forget_fitted, make_tmp, mark_tmp, remove_tmp, script_gone, signalled, source_short, LINUX, NO_ROOM, OWN_SCRIPT, PROBE_LIMIT, SCRIPT, SOURCE_AI};
use process::{capture_within, lock, make_pipe, reader, run_task, run_task_limited, run_task_with, signal, Flavor, Proc, Prog, BAD_CPU, NO_AMF, NO_APPLE, NO_QSV, R, UPDATE_CPU};
#[cfg(windows)]
use process::winjob;
pub use join::join;
pub use kept::Kept;
#[doc(hidden)]
pub use prepared::forget_refused;
pub use preview::{preview, reference};
#[cfg(not(windows))]
pub use process::on_end_signals;
pub use process::{Control, Temp};
pub(crate) use process::{capture_scoped, Fail};
use cards::rigaya_exe;
use parts::Parts;
use prepared::Prepared;
use search::{converted, DAMAGED, WHOLE};
use tone::Tone;

/// Why a job (and a Start) with filters cannot run without the engine.
pub const NO_ENGINE: &str = "The filters need VapourSynth: install it in Settings";
/// Why an AI model cannot run: the engine was installed without its plugin.
pub const NO_ORT: &str = "Update the filter engine in Settings";

/// Has ffmpeg list the pictures as its decoder gives them, not the packets.
const DECODED: [&str; 6] = ["-c", "rawvideo", "-fps_mode", "passthrough", "-enc_time_base", "demux"];
const TOO_BIG: &str = "The enlarged picture is too big for this encoder. Choose a smaller Resize after the AI model or another encoder.";
const DOVI_5: &str = "Dolby Vision profile 5 cannot be re-encoded without wrong colours";
const FPS_ASSUMED: &str = "Frame rate unknown, 25 fps assumed";

/// The rate an encoded video track is converted to; None: it keeps its own.
fn new_rate(o: &Options, v: &VideoInfo) -> Option<(u32, u32)> {
    let ivtc = o.filters.deint == Deint::Ivtc && v.fps.is_some_and(filter::telecined);
    let asked = o.rate == Rate::Convert && o.video != VideoCodec::Copy && !ivtc;
    (asked && v.fps.is_none_or(|f| other_rate(f, o.rate_to))).then_some(o.rate_to)
}

fn other_rate(a: (u32, u32), b: (u32, u32)) -> bool {
    a.0 as u64 * b.1 as u64 != b.0 as u64 * a.1 as u64
}

/// Writes the rows as a script of the user's own to `path`, which is replaced.
pub fn write_script(tools: &Tools, filters: &Filters, path: &Path) -> Result<(), String> {
    let tools = tools.absolute();
    let tmp = make_tmp(&std::env::temp_dir()).map_err(|e| format!("Cannot make a temporary folder: {e}"))?;
    let res = (|| {
        let engine = Engine::find(&tools).ok_or_else(|| Fail::msg(NO_ENGINE))?;
        std::fs::write(tmp.join(SCRIPT), filter::FILTER_PY).map_err(|e| Fail::msg(format!("Cannot write the filter script: {e}")))?;
        let filters = torch(&tools, &engine, &Control::new(), filters, &mut |_| {})?;
        let mut models = Vec::new();
        for (_, path) in filters.models() {
            models.push(check_model(&engine, &tmp, &Control::new(), path, &models_dir(&tools))?);
        }
        let mut cmd = engine::engine_command(&engine.dir, &engine.python);
        cmd.arg(tmp.join(SCRIPT)).args(filter::row_args(&filters, &models)).arg(format!("write={}", a(path).display()));
        match run_task(&Control::new(), cmd, &tmp.join("answer.txt"), PROBE_LIMIT)? {
            (Some(0), ..) => Ok(()),
            (code, _, said) => Err(Fail::Msg(said.unwrap_or_else(|| format!("Filters: exit code {}", code.unwrap_or(-1))))),
        }
    })();
    remove_tmp(&tmp);
    res.map_err(|e| match e {
        Fail::Cancelled => "Cancelled".into(),
        Fail::Msg(m) | Fail::Memory(m) => m,
    })
}

struct Script<'a> {
    engine: &'a Engine,
    args: Vec<String>,
    /// The source's frame rate and the filtered one.
    rates: ((u32, u32), (u32, u32)),
    /// The source picture filter.py is told the input starts at (`start=`).
    start: u64,
}

/// What filter.py is given: `args` and the engine's faster ways; on the processor, nothing that names the card.
fn final_args(e: &Engine, args: &[String], processor: bool) -> Vec<String> {
    args.iter().cloned().chain(e.faster_args()).filter(|a| !processor || !(a == "gpu=1" || a.starts_with("vulkan="))).collect()
}

/// Whether filter.py uses a graphics card with these arguments; `script_text`: the user's script, which does the filtering.
fn on_card(args: &[String], script_text: Option<&[u8]>) -> bool {
    let of = |key: &str| args.iter().find_map(|a| a.strip_prefix(key)?.strip_prefix('='));
    let named = |key: &str, way: &str| of(key).is_some_and(|v| v.split(',').any(|w| w == way));
    let (gpu, vulkan) = (of("gpu") == Some("1"), of("vulkan").is_some());
    let qtgmc = of("deint") == Some("qtgmc") && named("vulkan", "qtgmc"); // before the script too
    if let Some(text) = script_text {
        let word = |w: &[u8]| w == b"gpu" || w == b"vulkan";
        // comment lines do not count: a written script's header names both
        let code = text.split(|c| *c == b'\n').filter(|l| !l.trim_ascii_start().starts_with(b"#"));
        return qtgmc || (gpu || vulkan) && code.flat_map(|l| l.split(|c| !(c.is_ascii_alphanumeric() || *c == b'_'))).any(word);
    }
    // as chain() in filter.py picks them; the other rows stay on the processor
    let denoise = match of("denoise") {
        Some("dfttest") => gpu && !named("cpu", "dfttest"),
        Some("nlmeans" | "degrain") => gpu,
        Some("bm3d") => gpu || named("vulkan", "bm3d"),
        _ => false,
    };
    let aa = match of("aa") {
        Some("eedi3") => gpu,
        Some("nnedi3") => gpu || named("vulkan", "nnedi3"),
        _ => false,
    };
    qtgmc || denoise || aa
}

/// Linux: why source.py stopped, when the script's own AI model is why (`ai`: it names a plugin).
pub(crate) fn script_short(ai: bool, code: Option<i32>, signal: Option<i32>, last: impl FnOnce() -> String) -> Option<String> {
    LINUX.then(|| source_short(code, signal, ai, last)).flatten()
}

/// The words of AI in guard.py.
const AI_WORDS: [&str; 8] = ["ort", "onnx", "mlrt", "ncnn", "vsscale", "vsmlrt", "DPIR", "ArtCNN"];

/// Whether filter.py runs an AI model with these arguments; `script_text`: the user's script, which may load one itself.
pub(crate) fn has_model(args: &[String], script_text: Option<&[u8]>) -> bool {
    // and ai_model(), which guards in enlarge()
    let loads = |text: &[u8]| text.split(|c| !(c.is_ascii_alphanumeric() || *c == b'_')).any(|w| w == b"ai_model" || AI_WORDS.iter().any(|a| a.as_bytes() == w));
    args.iter().any(|a| a.starts_with("model=") || a.starts_with("model2=")) || script_text.is_some_and(loads)
}

/// Whether `args` run an AI model on the processor in Windows.
pub(crate) fn processor_run(args: &[String]) -> bool {
    let run = |a: &String| a.starts_with("model_run=") || a.starts_with("model2_run=");
    args.iter().any(|a| run(a) && (a.ends_with(":ov") || a.ends_with(":cpu")))
}

/// Whether a failed run gives up TensorRT: not when a row that can leave the card says it failed.
fn drops_trt(trt: bool, to_processor: bool, why: &str) -> bool {
    trt && !(to_processor && ["Filters: denoise: ", "Filters: anti-aliasing: "].iter().any(|row| why.starts_with(row)))
}

/// Whether an encode given HDR data is tried once more without: the encoder may be what refused it.
fn refused_data<T>(res: &R<T>, data: &[String], draw_failed: bool) -> bool {
    matches!(res, Err(Fail::Msg(_))) && !data.is_empty() && !draw_failed
}

// ---------- stages and progress ----------

struct Stages {
    weights: Vec<f32>,
    total: f32,
    idx: isize,
    name: String,
    last: f32,
    /// A side step (a remux): shown, but it moves no progress.
    hold: bool,
    /// The current stage's speed.
    est: left::Left,
}

impl Stages {
    fn new(weights: Vec<f32>) -> Stages {
        let total = weights.iter().sum::<f32>().max(0.001);
        Stages { weights, total, idx: -1, name: String::new(), last: 0.0, hold: false, est: Default::default() }
    }

    fn left(&mut self, now: Instant, frac: f32, duration: f64) -> Option<f32> {
        let stage = left::Stage { weights: &self.weights, idx: self.idx.max(0) as usize, video: self.name == "Video", hold: self.hold, duration };
        self.est.left(now, frac.clamp(0.0, 1.0), &stage)
    }

    fn overall(&mut self, frac: f32) -> f32 {
        let i = self.idx.max(0) as usize;
        let before: f32 = self.weights.iter().take(i).sum();
        let w = self.weights.get(i).copied().unwrap_or(0.0);
        let frac = if self.hold { 0.0 } else { frac };
        let v = ((before + w * frac.clamp(0.0, 1.0)) / self.total).clamp(0.0, 0.995);
        self.last = self.last.max(v);
        self.last
    }

    /// The stage starts over: the bar goes back to where it began.
    fn restart(&mut self) {
        self.last = self.weights.iter().take(self.idx.max(0) as usize).sum::<f32>() / self.total;
        self.est = Default::default();
    }
}

/// How fast a job goes.
#[derive(Clone, Copy, Debug)]
pub struct Speed {
    pub fps: f32,
    /// Seconds until the whole job ends; None: not known yet.
    pub left: Option<f32>,
}

pub struct Outcome {
    output: PathBuf,
    note: String,
}

struct Group {
    path: PathBuf,
    primary: bool,
    /// A Matroska file: its timestamps keep the container's start, which the encoded tracks do not have.
    matroska: bool,
    start: f64,
    chapters: bool,
    /// (index in media.tracks, mkvmerge track id)
    tids: Vec<(usize, u32)>,
    attachments: Vec<MkAttachment>,
}

struct Runner<'a> {
    tools: Tools,
    job: &'a Job,
    /// The source the user chose, which names the result; `retimed` gives `job` another.
    chosen: &'a Path,
    o: &'a Options,
    ctl: &'a Control,
    report: &'a mut dyn FnMut(String, f32, Speed),
    tmp: PathBuf,
    notes: Vec<String>,
    stages: Stages,
    /// The part of the current stage that a tool's own progress covers.
    span: (f32, f32),
    /// The source is a script: what reads it.
    host: Option<Host>,
    /// The last video encode, for the track's tags.
    seen: Seen,
    /// The current video track's AI models that TensorRT runs; DirectML runs the others.
    trt: Vec<Prepared>,
    /// The filters failed on the graphics card: the rest of the job filters on the processor.
    processor: bool,
    /// The kept part of a trimmed job.
    range: Option<trim::Range>,
    /// The pictures of an encode whose progress has no usable time; 0: none.
    pictures: u64,
    /// The track being made had its tagged length discarded: ending early says nothing.
    unsure: bool,
    /// (index, gap, held) at the start, for each video track whose pictures did not decide it.
    holds: Vec<(u32, f64, f64)>,
    /// The key picture a trimmed copy of the video starts at; None: its start is not cut.
    key: Option<trim::Packet>,
    /// The subtitles drawn on the current video track.
    burn: Option<encode::Burn>,
    /// The current video track is made SDR.
    tone: Option<Tone>,
    /// Whether the graphics card can do that, once tried.
    card: Option<bool>,
    /// (track, when each of its pictures is shown) for the copies `timed_h264` gave their times.
    shown: Vec<(usize, Vec<f64>)>,
    /// Seconds the video starts before the container says it does; see `find_early`.
    early: f64,
    /// Seconds the times of other files (tracks, chapters) are behind the output's, trimmed or not; less than 0 when they are ahead.
    outside: f64,
}

#[derive(Default)]
struct Seen {
    /// The encoder's arguments, one list per piece.
    args: Vec<Vec<OsString>>,
    /// SVT-AV1's line about its compiler.
    build: String,
}

fn valid_langs(tools: &Tools) -> &'static Option<std::collections::HashSet<String>> {
    static L: OnceLock<Option<std::collections::HashSet<String>>> = OnceLock::new();
    L.get_or_init(|| load_langs(tools))
}

/// mkvmerge's own list of language codes (ISO 639-3, -2 and -1).
fn load_langs(tools: &Tools) -> Option<std::collections::HashSet<String>> {
    let c = probe::capture(&tools.mkvmerge, &["--list-languages".as_ref()]).ok()?;
    let mut set = std::collections::HashSet::new();
    for l in c.stdout.lines().skip(2) {
        for f in l.split('|').skip(1) {
            let f = f.trim();
            if !f.is_empty() {
                set.insert(f.to_string());
            }
        }
    }
    (set.len() > 100).then_some(set)
}

fn a(p: &Path) -> PathBuf {
    std::path::absolute(p).unwrap_or_else(|_| p.to_path_buf())
}

fn os(s: &str) -> OsString {
    OsString::from(s)
}

impl<'a> Runner<'a> {
    /// The seconds the job makes; 0 when unknown.
    fn duration(&self) -> f64 {
        self.range.map_or(self.job.media.duration, |r| r.length())
    }

    /// The range as this video track is read for it. Matroska seeks by its first video track's key pictures,
    /// so any other is decoded whole.
    fn range_of(&self, t: &Track) -> Option<trim::Range> {
        let media = &self.job.media;
        let first = media.tracks.iter().find(|x| x.kind == Kind::Video && x.file.is_none());
        let other = media.matroska && self.host.is_none() && first.is_some_and(|x| x.index != t.index);
        let (mut r, own) = (self.range?, self.holds.iter().find(|h| h.0 == t.index));
        (r.gap, r.held) = own.map_or((r.gap, r.held), |h| (h.1, h.2));
        Some(trim::Range { seeks: r.seeks && !other, ..r })
    }

    /// Whether ffmpeg says `line` only because it sought into the middle of an open GOP.
    fn seek_noise(&self, line: &str) -> bool {
        self.range.is_some_and(|r| r.seeks) && line.contains("mmco: unref short failure")
    }

    /// A track's tagged length as a trimmed job may trust it; 0: unknown. In a Matroska file that starts late the
    /// tag may be a length or an end time.
    fn tagged(&self, t: &Track) -> f64 {
        let media = &self.job.media;
        if media.matroska && t.file.is_none() && media.start > 0.1 { 0.0 } else { t.duration }
    }

    /// The seconds of a track that are used; 0 when unknown.
    fn length_of(&self, t: &Track) -> f64 {
        match self.range {
            Some(r) => r.expected(self.tagged(t)),
            None if t.duration > 0.0 => t.duration,
            None => self.job.media.duration,
        }
    }

    /// Where the trimmed job starts and ends. `video`: the track whose pictures or key pictures decide it.
    fn find_range(&mut self, asked: (f64, f64), video: Option<&Track>, engine: Option<&Engine>, ten_bit: bool) -> R<trim::Range> {
        let media = &self.job.media;
        let (start, end, to_end) = trim::check(asked, media.duration).map_err(Fail::msg)?;
        let mut r = trim::Range { start, end, to_end, gap: f64::INFINITY, held: 0.0, first: 0, origin: media.start, seeks: true };
        if self.host.is_none() {
            self.begin_hold("Analysing");
            let path = a(&self.job.media.path);
            let said = probe::capture(&self.tools.ffmpeg, &["-hide_banner".as_ref(), "-i".as_ref(), path.as_os_str()]).map_err(Fail::msg)?;
            r.seeks = trim::seeks_exactly(&said.stderr);
        }
        let Some(t) = video else { return Ok(r) };
        if self.o.video == VideoCodec::Copy {
            return self.key_range(r, t, start);
        }
        let v = t.video.clone().unwrap_or_default();
        let fps = v.fps.unwrap_or((25, 1));
        let script = self.o.filters.script.is_some() && engine.is_some();
        // IVTC and a user's script keep their groups of pictures
        let mut group = if self.o.filters.deint == Deint::Ivtc && v.fps.is_some_and(filter::telecined) { 5 } else { 1 };
        // a converted track's pictures are counted at the new rate
        let new = new_rate(self.o, &v).filter(|_| script);
        let counted = new.unwrap_or(fps);
        if let Some(e) = engine.filter(|_| script) {
            let notes = self.notes.len();
            let mut filters = self.o.filters.clone();
            if new.is_some() && filters.deint == Deint::Ivtc {
                filters.deint = Deint::Off;
            }
            let to = self.plan(e, &v, counted, &filters, None, ten_bit, None)?.fps;
            self.notes.truncate(notes);
            group = filter::reduced(to.0 as u64 * counted.1 as u64, to.1 as u64 * counted.0 as u64).1 as u64;
        }
        let rate = fps.0 as f64 / fps.1 as f64;
        let each = counted.0 as f64 / counted.1 as f64;
        let src = self.track_src(t);
        if self.host.is_some() {
            // a script's pictures are evenly spaced from 0
            let n = trim::number(start, counted, group);
            (r.first, r.start, r.gap) = (n, n as f64 / each, 1.0 / rate);
            return Ok(r);
        }
        (r.start, r.gap, r.held) = self.picture_at(&src, t.index, start, fps)?;
        if group > 1 || script {
            // numbered from the container's start, as in an untrimmed job
            r.first = trim::number(r.start, counted, group);
            if group > 1 {
                (r.start, r.gap, r.held) = self.picture_at(&src, t.index, r.first as f64 / each, fps)?;
            }
        }
        if r.end - r.start <= 1.0 / rate {
            return Err(Fail::msg("Trim: keep at least 1 second"));
        }
        Ok(r)
    }

    /// Whether a track whose DURATION tag is not past `start` really ends before it: the tag may be only its length.
    fn ends_before(&mut self, t: &Track, start: f64) -> R<bool> {
        let external = t.file.is_some();
        if external && t.duration > 0.0 {
            return Ok(true);
        }
        // an external file is listed whole (its seek may only guess), and its times are its own
        // untimed pictures count by their decoding time: H.264 in AVI has no other
        let packets = self.listed(&self.track_src(t), t.index, (start > 0.0 && !external).then_some(start), &[], None)?;
        let shift = if external { self.job.media.start + self.outside } else { 0.0 };
        Ok(!packets.iter().any(|p| !p.discard && p.time + shift >= start - 0.001))
    }

    /// Where a range asked to start at `asked` starts, as `trim::place` gives it.
    fn picture_at(&mut self, src: &Path, index: u32, asked: f64, fps: (u32, u32)) -> R<(f64, f64, f64)> {
        let to = format!("{:.6}", self.job.media.start + asked + 60.0);
        let mut packets = Vec::new();
        for back in [10.0, 40.0, 160.0, f64::INFINITY] {
            let from = (asked - back > 0.0).then_some(asked - back);
            packets = self.packet_times(src, index, from, &["-to", &to])?;
            if from.is_none() || trim::reaches(&packets, asked) {
                // the next picture may be more than a minute on
                if !packets.iter().any(|p| p.0 > asked) {
                    packets = self.packet_times(src, index, from, &[])?;
                }
                break;
            }
        }
        // H.264 in a WMV has no times of its own: the decoder's, which the encode goes by
        if packets.is_empty() {
            let limit: Vec<&str> = DECODED.iter().copied().chain(["-to", &to]).collect();
            packets = self.packet_times(src, index, (asked > 10.0).then_some(asked - 10.0), &limit)?;
        }
        if packets.is_empty() {
            return Err(Fail::msg("Trim: the pictures' times cannot be read"));
        }
        trim::place(&packets, asked, fps).ok_or_else(|| Fail::msg("Trim: the start is past the video's last picture"))
    }

    /// The times, from the container's start, of the track's packets from `from` on.
    fn packet_times(&mut self, src: &Path, index: u32, from: Option<f64>, limit: &[&str]) -> R<Vec<(f64, bool)>> {
        // no time, or a picture that is not shown
        Ok(self.listed(src, index, from, limit, None)?.into_iter().filter(|p| !p.discard && !p.untimed).map(|p| (p.time, p.key)).collect())
    }

    /// What an encode of the track has to add to its times: for another file, how late that starts, which ffmpeg takes
    /// off; for the source's own, untrimmed, see `trim::discontinuous`.
    fn delay_of(&mut self, t: &Track) -> R<f64> {
        if let Some(file) = &t.file {
            let said = probe::capture(&self.tools.ffmpeg, &["-hide_banner".as_ref(), "-i".as_ref(), file.as_ref()]).map_err(Fail::msg)?;
            // with a trim `early` is 0: the range has it
            return Ok(self.early + trim::late_start(&said.stderr));
        }
        if self.range.is_some() || self.host.is_some() || self.job.media.matroska {
            return Ok(0.0);
        }
        if self.early > 0.0 {
            return Ok(self.early);
        }
        let src = self.track_src(t);
        let said = probe::capture(&self.tools.ffmpeg, &["-hide_banner".as_ref(), "-i".as_ref(), src.as_os_str()]).map_err(Fail::msg)?;
        if !trim::discontinuous(&said.stderr) {
            return Ok(0.0);
        }
        // ffmpeg's zero is the first packet's time, even where a reordered picture is before it
        let first = self.packet_times(&src, t.index, None, &["-frames", "16"])?.first().map_or(0.0, |p| p.0);
        Ok(if first > 0.001 { first } else { 0.0 })
    }

    /// ffmpeg takes the start of a WMV from the packets that say when they are shown. With B pictures H.264 has
    /// none and MPEG-4 lacks some: what they have before the sound would be lost.
    fn find_early(&mut self) -> R<()> {
        let media = &self.job.media;
        if self.range.is_some() || self.host.is_some() || media.matroska || media.start <= 0.001 {
            return Ok(());
        }
        let Some(t) = media.tracks.iter().find(|t| t.keep && t.kind == Kind::Video && t.file.is_none() && matches!(t.codec.as_str(), "h264" | "mpeg4")) else { return Ok(()) };
        let src = self.track_src(t);
        if self.listed(&src, t.index, None, &["-frames", "1"], None)?.first().is_some_and(|p| p.untimed && p.time < -0.001) {
            self.early = self.first_shown(&src, t.index)?.map_or(0.0, |at| (-at).max(0.0));
            self.outside = self.early;
        }
        Ok(())
    }

    /// When the first picture the decoder gives is shown.
    fn first_shown(&mut self, src: &Path, index: u32) -> R<Option<f64>> {
        let one: Vec<&str> = DECODED.iter().copied().chain(["-frames", "1"]).collect();
        Ok(self.listed(src, index, None, &one, None)?.first().filter(|p| !p.untimed).map(|p| p.time))
    }

    fn begin_hold(&mut self, name: &str) {
        self.stages.hold = true;
        self.stages.name = name.to_string();
        let v = self.stages.overall(0.0);
        (self.report)(name.to_string(), v, Speed { fps: 0.0, left: None });
    }

    fn begin(&mut self, name: &str) {
        self.stages.hold = false;
        self.stages.idx += 1;
        self.stages.name = name.to_string();
        self.stages.est = Default::default();
        let v = self.stages.overall(0.0);
        let left = self.stages.left(self.ctl.now(), 0.0, self.duration());
        (self.report)(name.to_string(), v, Speed { fps: 0.0, left });
    }

    fn tick(&mut self, frac: f32, fps: f32) {
        let frac = self.span.0 + self.span.1 * frac.clamp(0.0, 1.0);
        let v = self.stages.overall(frac);
        let left = self.stages.left(self.ctl.now(), frac, self.duration());
        (self.report)(self.stages.name.clone(), v, Speed { fps, left });
    }

    fn check(&self) -> R<()> {
        self.ctl.wait_unpaused();
        if self.ctl.cancelled() {
            Err(Fail::Cancelled)
        } else {
            Ok(())
        }
    }

    fn start(&self, name: &str, exe: &Path, args: &[OsString], flavor: Flavor, stdin: Stdio, stdout: Option<Stdio>) -> R<Proc> {
        // the one place a script's source is put in place
        let host = self.host.as_ref().filter(|h| exe == self.tools.ffmpeg && h.reads(args));
        let Some(h) = host else {
            let mut cmd = tools::command(exe);
            cmd.args(args).current_dir(&self.tmp);
            return self.launch(name, cmd, flavor, stdin, stdout);
        };
        if let Some((args, feeder)) = h.feed(args) {
            let (r, w) = make_pipe().map_err(|e| Fail::msg(format!("Cannot make a pipe: {e}")))?;
            let mut cmd = tools::command(exe);
            cmd.args(args).current_dir(&self.tmp);
            let mut p = self.launch(name, cmd, flavor, r, stdout)?;
            let mut f = self.launch("Script", feeder, Flavor::Plain, Stdio::null(), Some(w))?;
            f.supervise()?;
            p.feeder = Some(Box::new(f));
            return Ok(p);
        }
        let mut cmd = h.command(args);
        cmd.current_dir(&self.tmp);
        let mut p = self.launch(name, cmd, flavor, stdin, stdout)?;
        p.hosted = h.wrapper().map(Path::to_path_buf);
        p.supervise()?;
        Ok(p)
    }

    fn launch(&self, name: &str, mut cmd: Command, flavor: Flavor, stdin: Stdio, stdout: Option<Stdio>) -> R<Proc> {
        self.check()?;
        cmd.stdin(stdin).stderr(Stdio::piped());
        let piped = stdout.is_none();
        cmd.stdout(stdout.unwrap_or_else(Stdio::piped));
        let offers_update = name == "x265" && updates::offers_update(Path::new(cmd.get_program()), updates::cpu());
        let mut child = self.ctl.spawn(cmd, name)?;
        let began = (self.ctl.now(), self.ctl.lost());
        let tail = Arc::new(Mutex::new(VecDeque::new()));
        let prog = Arc::new(Mutex::new(Prog::default()));
        let mut readers = Vec::new();
        if let Some(e) = child.stderr.take() {
            readers.push(reader(e, flavor, tail.clone(), prog.clone()));
        }
        if piped {
            if let Some(o) = child.stdout.take() {
                readers.push(reader(o, flavor, tail.clone(), prog.clone()));
            }
        }
        Ok(Proc {
            name: name.to_string(),
            flavor,
            child,
            ctl: self.ctl.clone(),
            began,
            tail,
            prog,
            readers,
            status: None,
            hosted: None,
            feeder: None,
            enough: None,
            unwanted: false,
            closing: None,
            offers_update,
            #[cfg(windows)]
            scope: None,
        })
    }

    /// Waits for every process, reporting progress from `procs[main]`; `dur` is the length (s) the
    /// decoder's time is measured against.
    fn wait(&mut self, procs: &mut [&mut Proc], main: usize, dur: f64) -> R<()> {
        self.wait_parts(procs, main, dur, None)
    }

    /// `wait`, with `parts` for the encoder `procs[1]`.
    fn wait_parts(&mut self, procs: &mut [&mut Proc], main: usize, dur: f64, mut parts: Option<&mut Parts>) -> R<()> {
        loop {
            let mut all = true;
            for p in procs.iter_mut() {
                match p.ended() {
                    Ok(e) => all &= e,
                    Err(e) => {
                        p.kill();
                        return Err(e);
                    }
                }
            }
            if let Some(parts) = &mut parts {
                all &= self.turn(parts, procs[1])?;
            }
            let (frac, fps) = {
                let p = &procs[main];
                let g = lock(&p.prog);
                let f = match p.flavor {
                    Flavor::Ffmpeg if self.pictures > 0 => g.frames as f32 / self.pictures as f32,
                    Flavor::Ffmpeg if dur > 0.0 => (g.out_us as f64 / 1e6 / dur) as f32,
                    Flavor::Mkv => g.pct / 100.0,
                    _ => 0.0,
                };
                (f, p.fps(g.fps, g.frames))
            };
            self.tick(frac, fps);
            if all {
                break;
            }
            std::thread::sleep(Duration::from_millis(60));
        }
        for p in procs.iter_mut() {
            p.join();
        }
        self.check()
    }

    /// Linux: why the script that `p` reads stopped, when its own AI model is why.
    fn source_memory(&self, p: &Proc) -> Option<String> {
        let f = p.feeder.as_ref().filter(|f| LINUX && !f.unwanted)?;
        script_short(self.host.as_ref()?.ai(), f.code(), f.status.and_then(signal), || f.last_line())
    }

    /// The failure of a program that did not work.
    fn failed(&self, p: &Proc) -> Fail {
        self.source_memory(p).map_or_else(|| Fail::msg(p.error_line()), Fail::Memory)
    }

    /// Decoder into encoder, through the filter script when there is one, then the drawing step (`draw`). Returns the
    /// decoder's final numbers, with the script's picture count. When the script fails with TensorRT, all is run once more with DirectML;
    /// when it fails on the graphics card, once more on the processor. `part`: the size above which the encoder gives way
    /// to another one, whose output is added.
    fn pipeline(&mut self, dec: (&Path, Vec<OsString>), mid: Option<&Script>, draw: Option<&[OsString]>, enc: (&Path, Vec<OsString>), out: &str, dur: f64, part: Option<u64>, draw_failed: &mut bool) -> R<Prog> {
        let Some(m) = mid else {
            return self.pipeline_once(dec, mid, draw, enc, out, dur, part, &mut false, draw_failed);
        };
        loop {
            let mut script_failed = false;
            *draw_failed = false;
            match self.pipeline_once((dec.0, dec.1.clone()), mid, draw, (enc.0, enc.1.clone()), out, dur, part, &mut script_failed, draw_failed) {
                Err(Fail::Msg(why)) if script_failed => {
                    self.check()?;
                    let to_processor = !self.processor && self.script_on_card(m);
                    if drops_trt(!self.trt.is_empty(), to_processor, &why) {
                        for p in std::mem::take(&mut self.trt) {
                            p.refuse(&why);
                        }
                        self.notes.push(prepared::note(&why));
                    } else if to_processor {
                        self.processor = true;
                    } else {
                        return Err(Fail::Msg(why));
                    }
                    let _ = std::fs::remove_file(self.tmp.join(out));
                    self.stages.restart();
                }
                Ok(p) => {
                    self.note_processor();
                    return Ok(p);
                }
                r => return r,
            }
        }
    }

    fn script_text(&self, m: &Script) -> Option<Vec<u8>> {
        m.args.iter().any(|a| a.starts_with("script=")).then(|| std::fs::read(self.tmp.join(OWN_SCRIPT)).unwrap_or_default())
    }

    fn script_on_card(&self, m: &Script) -> bool {
        let text = self.script_text(m);
        on_card(&final_args(m.engine, &m.args, false), text.as_deref())
    }

    /// After a run of the filters that worked: says once that the processor did it.
    fn note_processor(&mut self) {
        if self.processor && !self.notes.iter().any(|n| n == prepared::CARD_NOTE) {
            self.notes.push(prepared::CARD_NOTE.into());
        }
    }

    /// `script_failed`, `draw_failed`: whether the failure was the script's own, or the drawing step's.
    fn pipeline_once(&mut self, dec: (&Path, Vec<OsString>), mid: Option<&Script>, draw: Option<&[OsString]>, enc: (&Path, Vec<OsString>), out: &str, dur: f64, part: Option<u64>, script_failed: &mut bool, draw_failed: &mut bool) -> R<Prog> {
        let pipe = || make_pipe().map_err(|e| Fail::msg(format!("Cannot make a pipe: {e}")));
        // the first here is the last one dropped, after the programs its thread waits for
        let mut parts = None;
        let (mut r, mut w) = pipe()?;
        // the script's end of the decoder's pipe and its own pipe into the encoder
        let mut ends = None;
        if mid.is_some() {
            let (r2, w2) = pipe()?;
            ends = Some((std::mem::replace(&mut r, r2), w2));
        }
        // the drawing step's end of what makes the pictures and its own pipe into the encoder
        let mut lines = None;
        if let Some(args) = draw {
            let (r3, w3) = pipe()?;
            lines = Some((args, std::mem::replace(&mut r, r3), w3));
        }
        let mut relayed = None;
        if part.is_some() {
            let (from, to) = std::io::pipe().map_err(|e| Fail::msg(format!("Cannot make a pipe: {e}")))?;
            let last = lines.as_mut().map(|l| &mut l.2).or(ends.as_mut().map(|e| &mut e.1));
            *last.unwrap_or(&mut w) = to.into();
            (r, relayed) = (Stdio::piped(), Some(from));
        }
        let mut encp = self.start(&exe_name(enc.0), enc.0, &enc.1, Flavor::Plain, r, None)?;
        if let (Some(limit), Some(from)) = (part, relayed) {
            parts = Some(Parts::new(&self.tmp, enc.0, enc.1, out, self.o.video, limit, from, &mut encp));
        }
        // an early return drops what was started, which kills it
        let mut drawp = match lines {
            Some((args, input, output)) => Some(self.start(self.drawer().0, &self.tools.ffmpeg, args, Flavor::Ffmpeg, input, Some(output))?),
            None => None,
        };
        let mut midp = match (mid, ends) {
            (Some(m), Some((input, output))) => {
                let mut cmd = engine::engine_command(&m.engine.dir, &m.engine.python);
                cmd.arg(self.tmp.join(SCRIPT)).args(final_args(m.engine, &m.args, self.processor));
                for p in &self.trt {
                    p.apply(&mut cmd);
                }
                Some(self.launch("Filters", cmd, Flavor::Ffmpeg, input, Some(output))?)
            }
            _ => None,
        };
        // a kill scope of its own, as a task has: what the script leaves behind ends with this pipeline
        #[cfg(windows)]
        let _scope = match &midp {
            Some(p) => Some(winjob::Job::new().and_then(|j| j.assign(&p.child).map(|()| j)).map_err(|e| Fail::msg(format!("Cannot supervise Filters: {e}")))?),
            None => None,
        };
        let mut decp = match self.start("ffmpeg", dec.0, &dec.1, Flavor::Ffmpeg, Stdio::null(), Some(w)) {
            Ok(p) => p,
            Err(e) => {
                encp.kill();
                return Err(e);
            }
        };
        let mut procs = vec![&mut decp, &mut encp];
        procs.extend(midp.as_mut());
        procs.extend(drawp.as_mut());
        let res = self.wait_parts(&mut procs, 0, dur, parts.as_mut());
        if let Err(e) = res {
            decp.kill();
            encp.kill();
            if let Some(p) = &mut midp {
                p.kill();
            }
            if let Some(p) = &mut drawp {
                p.kill();
            }
            return Err(e);
        }
        // a script source's own model first: what the others say only follows from that
        if let Some(line) = [Some(&decp), drawp.as_ref()].into_iter().flatten().find_map(|p| self.source_memory(p)) {
            return Err(Fail::Memory(line));
        }
        // the script failed or crashed; 1 (the encoder left) and 3 (bad input) are judged after the others
        if let Some(p) = midp.as_ref().filter(|p| prepared::own_failure(p.code())) {
            // too little memory for a model, or a crash with one; a kill of ours never gets here
            let short = !cfg!(target_os = "macos") && p.code() == Some(4);
            let died = p.status.and_then(signal).filter(|_| mid.is_some_and(|m| has_model(&m.args, self.script_text(m).as_deref())));
            if short || died.is_some() {
                let line = died.map_or_else(|| p.last_line(), signalled);
                let at = lock(&p.prog).frames;
                return Err(Fail::Memory(if at > 0 { format!("{line} (at picture {at})") } else { line }));
            }
            *script_failed = true;
            return Err(Fail::msg(match p.code() {
                Some(2) => p.last_line(),
                Some(c) => format!("{}: crashed with exit code {c}", p.name),
                None => format!("{}: stopped", p.name),
            }));
        }
        // the drawing step's own, before the others: they fail when its pipes break
        if let Some(p) = drawp.as_ref().filter(|p| burn::failed_by_itself(p.ok(), &lock(&p.tail))) {
            *draw_failed = true;
            return Err(self.failed(p));
        }
        // filters that ended well before the pictures did only broke its pipe; the encoder may have had no picture then
        if !decp.ok() && midp.as_ref().is_some_and(Proc::ok) && lock(&decp.tail).iter().any(|l| l.contains("Broken pipe")) {
            return Err(Fail::msg("The filters lost pictures: they ended before the video did"));
        }
        // a decoder that never produced a picture is the root cause; the encoder then only lacked input
        let produced = {
            let g = lock(&decp.prog);
            g.frames > 0 || g.out_us > 0
        };
        if !decp.ok() && !produced && encp.no_device().is_none() {
            return Err(Fail::msg(decp.error_line()));
        }
        if !encp.ok() {
            // no picture for the script is none for the encoder, which fails for that
            let empty = midp.as_ref().filter(|p| decp.ok() && p.code() == Some(3));
            return Err(Fail::msg(empty.map_or_else(|| encp.error_line(), |p| p.last_line())));
        }
        // before the two that feed it, which fail when its pipe breaks
        if let Some(p) = drawp.as_ref().filter(|p| !p.ok()) {
            *draw_failed = true;
            return Err(self.failed(p));
        }
        if !decp.ok() {
            return Err(Fail::msg(decp.error_line()));
        }
        if let Some(p) = midp.as_ref().filter(|p| !p.ok()) {
            return Err(Fail::msg(match p.code() {
                Some(3) => p.last_line(),
                _ => format!("{}: stopped before the end (exit code 1)", p.name),
            }));
        }
        self.check_written(out, &encp.name)?;
        self.keep_build(&encp);
        let g = lock(&decp.prog);
        let mut frames = g.frames;
        if let (Some(m), Some(p)) = (mid, &midp) {
            frames = lock(&p.prog).frames;
            let expected = converted(m.start + g.frames, m.rates.0, m.rates.1) - converted(m.start, m.rates.0, m.rates.1);
            if frames != expected {
                return Err(Fail::msg(format!("The filters lost pictures ({frames} of {expected})")));
            }
        }
        if let Some(p) = &drawp {
            let drawn = lock(&p.prog).frames;
            if drawn != frames {
                *draw_failed = true;
                return Err(Fail::msg(format!("The {} step lost pictures ({drawn} of {frames})", self.drawer().1)));
            }
            self.note_fonts(p);
        }
        if let Some(p) = &mut parts {
            self.finish_parts(p, &encp.name, frames)?;
        }
        self.note_damage(&decp, g.out_us, dur);
        Ok(Prog { out_us: g.out_us, fps: g.fps, frames, own_frames: false, dup: g.dup, drop: g.drop, pct: g.pct, peak: None, warnings: Vec::new(), fonts: Vec::new(), rate_error: false })
    }

    fn keep_build(&mut self, enc: &Proc) {
        if let Some(l) = lock(&enc.tail).iter().find(|l| l.contains("SVT [build]")) {
            self.seen.build = l.clone();
        }
        if lock(&enc.prog).rate_error {
            self.note("SVT-AV1 reported a rate control error at this preset: the quality may differ. Presets 0 to 5 do not have it".into());
        }
    }

    fn check_written(&self, out: &str, writer: &str) -> R<()> {
        let size = std::fs::metadata(self.tmp.join(out)).map(|m| m.len()).unwrap_or(0);
        if size == 0 {
            return Err(Fail::msg(format!("{writer} wrote nothing")));
        }
        Ok(())
    }

    /// Notes a source that ended short of `dur` or that its decoder complained about.
    fn note_damage(&mut self, dec: &Proc, out_us: i64, dur: f64) {
        // with -copyts the progress has no usable time: there the pictures and the sound's length are checked instead
        let timed = self.range.is_none_or(|r| r.seeks) && self.pictures == 0;
        let short = timed && !self.unsure && dur > 0.0 && (dur - out_us as f64 / 1e6) > 1.0;
        let n = DAMAGED.to_string();
        // the ffmpeg of an .avs also carries what the script prints
        // the FLAC encoder warns about layouts that the MKV keeps
        let said = dec.hosted.is_none() && lock(&dec.tail).iter().any(|l| !l.contains("Channel layout not supported by Flac") && !self.seek_noise(l));
        if (short || said) && !self.notes.contains(&n) {
            self.notes.push(n);
        }
    }

    /// The gain Normalize needs for what comes out of `af`; None when there is nothing to change.
    fn measure_gain(&mut self, src: &Path, index: u32, af: &str, cut: Option<trim::Cut>, delay: f64, dur: f64) -> R<Option<f64>> {
        let ff = self.tools.ffmpeg.clone();
        let mut args = encode::peak_args(src, index, af, cut);
        encode::delay_input(&mut args, delay);
        let p = self.run_tool("ffmpeg", &ff, &args, Flavor::Ffmpeg, dur)?;
        if !p.ok() {
            return Err(self.failed(&p));
        }
        let peak = lock(&p.prog).peak;
        // a range may have no sound at all: the encode tells
        if peak.is_none() && self.range.is_some() {
            return Ok(None);
        }
        let peak = peak.ok_or_else(|| Fail::msg("Cannot measure the audio level"))?;
        Ok(encode::normalize_gain(peak))
    }

    /// One tool to the end, e.g. mkvmerge. Returns it for its exit code and warnings.
    fn run_tool(&mut self, name: &str, exe: &Path, args: &[OsString], flavor: Flavor, dur: f64) -> R<Proc> {
        let mut p = self.start(name, exe, args, flavor, Stdio::null(), None)?;
        if let Err(e) = self.wait(&mut [&mut p], 0, dur) {
            p.kill();
            return Err(e);
        }
        Ok(p)
    }

    fn lang(&self, l: &str) -> String {
        if l == "und" {
            return l.to_string();
        }
        match valid_langs(&self.tools) {
            Some(set) => {
                let primary = l.split('-').next().unwrap_or(l);
                if set.contains(primary) {
                    l.to_string()
                } else {
                    "und".into()
                }
            }
            None => l.to_string(),
        }
    }

    // ----- sources -----

    fn track_src(&self, t: &Track) -> PathBuf {
        a(t.file.as_deref().unwrap_or(&self.job.media.path))
    }

    /// The mkvmerge inputs for the tracks that are copied (`copied`: indexes into media.tracks). A group whose
    /// tracks mkvmerge cannot read (or any group when `force_mkv`) goes through ffmpeg into a temporary MKV first.
    fn groups(&mut self, copied: &[usize], force_mkv: bool, want_chapters: bool, want_attach: bool) -> R<Vec<Group>> {
        let job = self.job;
        let media = &job.media;
        let mut order: Vec<Option<PathBuf>> = Vec::new();
        for &i in copied {
            let f = media.tracks[i].file.clone();
            if !order.contains(&f) {
                order.push(f);
            }
        }
        // chapters and attachments come with the source even when none of its tracks is copied
        let primary_readable = media.matroska || media.tracks.iter().any(|t| t.file.is_none() && t.mkv_id.is_some());
        if (want_chapters || want_attach) && !order.contains(&None) && primary_readable && !(force_mkv && !media.matroska) {
            order.insert(0, None);
        }
        // ffmpeg cannot carry every chapter and cover of a non-Matroska source, so what its group will not
        // bring comes from a side file; chapters stay with remuxed tracks, to share their timeline
        let absent = !order.contains(&None);
        // mkvmerge loses the times of MP4's MPEG-4 B pictures, and leaves its headers in the first picture only
        let mut asp = Vec::new();
        for t in copied.iter().map(|&i| &media.tracks[i]).filter(|t| t.codec == "mpeg4" && !(t.file.is_none() && media.matroska)) {
            let said = probe::capture(&self.tools.ffmpeg, &["-hide_banner".as_ref(), "-i".as_ref(), a(t.file.as_deref().unwrap_or(&media.path)).as_os_str()]).map_err(Fail::msg)?;
            if trim::mp4(&said.stderr) {
                asp.push(t.file.clone());
            }
        }
        let remuxed = !absent && (force_mkv || asp.contains(&None) || copied.iter().any(|&i| media.tracks[i].file.is_none() && media.tracks[i].mkv_id.is_none()));
        let side_chapters = !media.matroska && want_chapters && absent;
        let side_attach = !media.matroska && want_attach && (absent || remuxed);
        let mut out = Vec::new();
        for (gi, f) in order.into_iter().enumerate() {
            let primary = f.is_none();
            let idxs: Vec<usize> = copied.iter().copied().filter(|&i| media.tracks[i].file == f).collect();
            let path = a(f.as_deref().unwrap_or(&media.path));
            let need_remux = asp.contains(&f) || idxs.iter().any(|&i| media.tracks[i].mkv_id.is_none()) || (force_mkv && !(primary && media.matroska));
            if !need_remux {
                let tids = idxs.iter().map(|&i| (i, media.tracks[i].mkv_id.unwrap_or(0))).collect();
                let attachments = if primary && want_attach {
                    probe::mkv_info(&self.tools, &path).map(|m| m.attachments).unwrap_or_default()
                } else {
                    Vec::new()
                };
                out.push(Group { path, primary, matroska: primary && media.matroska, start: if primary { media.start } else { 0.0 }, chapters: primary && want_chapters, tids, attachments });
                continue;
            }
            // (track, its own MKV, where that starts)
            let mut timed = Vec::new();
            for &i in &idxs {
                if media.tracks[i].codec == "h264" && primary {
                    if let Some((mkv, shift)) = self.timed_h264(i)? {
                        timed.push((i, mkv, shift));
                    }
                }
            }
            // remux through ffmpeg: the copied tracks (mov_text becomes srt), chapters and attachments of the source
            let name = format!("rm{gi}.mkv");
            let mut args: Vec<OsString> =
                ["-hide_banner", "-loglevel", "error", "-nostdin", "-progress", "pipe:2", "-nostats", "-i"].iter().map(|s| os(s)).collect();
            args.push(path.clone().into_os_string());
            // B pictures of WMV and AVI may have a decoding time only: the time shown comes from the next pictures
            if idxs.iter().any(|&i| matches!(media.tracks[i].codec.as_str(), "vc1" | "wmv3" | "mpeg4")) {
                args.splice(args.len() - 2..args.len() - 2, [os("-fflags"), os("+genpts")]);
            }
            // a trimmed job measures the source's times in the result
            if primary && self.range.is_some() {
                args.insert(args.len() - 2, os("-copyts"));
            }
            encode::delay_input(&mut args, if primary { self.early } else { 0.0 });
            for (_, mkv, shift) in &timed {
                args.extend([os("-itsoffset"), os(&format!("{shift:.6}")), os("-i"), os(mkv)]);
            }
            for &i in &idxs {
                let map = match timed.iter().position(|x| x.0 == i) {
                    Some(k) => format!("{}:0", k + 1),
                    None => format!("0:{}", media.tracks[i].index),
                };
                args.extend([os("-map"), os(&map)]);
            }
            if primary && want_attach && media.matroska {
                args.extend([os("-map"), os("0:t?")]);
            }
            if !(primary && want_chapters) {
                args.extend([os("-map_chapters"), os("-1")]);
            }
            args.extend([os("-c"), os("copy")]);
            for (k, &i) in idxs.iter().enumerate() {
                if media.tracks[i].codec == "mov_text" {
                    args.extend([os(&format!("-c:{k}")), os("srt")]);
                }
            }
            // an .avs may leave its ffmpeg in another folder
            args.push(if self.host.is_some() { self.tmp.join(&name).into_os_string() } else { os(&name) });
            self.begin_hold("Muxing");
            let ff = self.tools.ffmpeg.clone();
            let p = self.run_tool("ffmpeg", &ff, &args, Flavor::Ffmpeg, 0.0)?;
            if !p.ok() {
                return Err(self.failed(&p));
            }
            for (_, mkv, _) in &timed {
                let _ = std::fs::remove_file(self.tmp.join(mkv));
            }
            let rm = self.tmp.join(&name);
            let re = probe::probe_any(&self.tools, &a(&rm)).map_err(|e| Fail::msg(format!("Cannot read the remuxed tracks: {e}")))?;
            if re.tracks.len() != idxs.len() || re.tracks.iter().any(|t| t.mkv_id.is_none()) {
                return Err(Fail::msg("The remuxed tracks do not match"));
            }
            let tids = idxs.iter().zip(&re.tracks).map(|(&i, t)| (i, t.mkv_id.unwrap_or(0))).collect();
            let attachments = if primary && want_attach && media.matroska {
                probe::mkv_info(&self.tools, &a(&rm)).map(|m| m.attachments).unwrap_or_default()
            } else {
                Vec::new()
            };
            out.push(Group { path: a(&rm), primary, matroska: true, start: re.start, chapters: primary && want_chapters && re.chapters > 0, tids, attachments });
        }
        if side_chapters || side_attach {
            // mkvmerge may read the file and still list none of its tracks
            let readable = primary_readable || probe::mkv_info(&self.tools, &a(&media.path)).is_some();
            out.extend(self.side_group(side_chapters, side_attach, readable)?);
        }
        Ok(out)
    }

    /// H.264 with B pictures in WMV says only when each packet is decoded. At a constant rate mkvmerge works the
    /// order of the pictures out from the stream: gives an MKV of the track and the time its first picture is shown
    /// at. None: the track is left as it is.
    fn timed_h264(&mut self, i: usize) -> R<Option<(String, f64)>> {
        let job = self.job;
        let t = &job.media.tracks[i];
        // made already
        if let Some((_, times)) = self.shown.iter().find(|x| x.0 == i) {
            return Ok(Some((format!("h{i}.mkv"), times.iter().copied().fold(f64::INFINITY, f64::min))));
        }
        let src = self.track_src(t);
        if !self.listed(&src, t.index, None, &["-frames", "64"], None)?.iter().any(|p| p.untimed) {
            return Ok(None);
        }
        let video = t.video.as_ref();
        let Some((num, den)) = video.and_then(|v| v.fps).filter(|_| self.range.is_none()) else { return Ok(None) };
        let fps = num as f64 / den as f64;
        let packets = self.listed(&src, t.index, None, &[], None)?;
        let Some(first) = packets.first().map(|p| p.dts) else { return Ok(None) };
        if packets.iter().enumerate().any(|(n, p)| (p.dts - first - n as f64 / fps).abs() >= 0.5 / fps) {
            return Ok(None);
        }
        let (raw, mkv) = (format!("h{i}.264"), format!("h{i}.mkv"));
        let mut args: Vec<OsString> = ["-hide_banner", "-loglevel", "error", "-nostdin", "-progress", "pipe:2", "-nostats", "-i"].iter().map(|s| os(s)).collect();
        args.push(src.clone().into_os_string());
        args.extend([os("-map"), os(&format!("0:{}", t.index))]);
        // ASF may keep the parameter sets apart from the pictures, where a raw stream has no place for them
        args.extend(["-c", "copy", "-copyinkf", "-bsf:v", "h264_mp4toannexb,dump_extra=freq=keyframe", "-f", "h264"].iter().map(|s| os(s)));
        args.push(os(&raw));
        self.begin_hold("Muxing");
        let ff = self.tools.ffmpeg.clone();
        if !self.run_tool("ffmpeg", &ff, &args, Flavor::Ffmpeg, 0.0)?.ok() {
            return Ok(None);
        }
        let mut args: Vec<OsString> = ["--gui-mode", "--ui-language", tools::ENGLISH, "-o", &mkv].iter().map(|s| os(s)).collect();
        // a shape told by the container only is not in the stream
        if let Some(d) = video.and_then(|v| v.dar) {
            args.extend([os("--aspect-ratio"), os(&format!("0:{}/{}", d.0, d.1))]);
        }
        args.extend([os("--default-duration"), os(&format!("0:{num}/{den}p")), os(&raw)]);
        let mm = self.tools.mkvmerge.clone();
        let p = self.run_tool("mkvmerge", &mm, &args, Flavor::Mkv, 0.0)?;
        let _ = std::fs::remove_file(self.tmp.join(&raw));
        if !matches!(p.code(), Some(0) | Some(1)) {
            return Ok(None);
        }
        let made = self.listed(&self.tmp.join(&mkv), 0, None, &[], None)?;
        // a picture in two fields, say
        if made.len() != packets.len() {
            return Ok(None);
        }
        let zero = made.iter().map(|p| p.time).fold(f64::INFINITY, f64::min);
        // the source's times are decoding ones: the decoder tells how many pictures it holds back
        let Some(shift) = self.first_shown(&src, t.index)? else { return Ok(None) };
        // a video from before the file's own start would lose its place against the sound
        if shift < -0.001 {
            return Ok(None);
        }
        self.shown.push((i, made.iter().map(|p| shift + p.time - zero).collect()));
        Ok(Some((mkv, shift)))
    }

    /// The source's chapters and attachments in a Matroska file of their own, with no track to use.
    fn side_group(&mut self, chapters: bool, attach: bool, readable: bool) -> R<Option<Group>> {
        let src = a(&self.job.media.path);
        let side = a(&self.tmp.join("side.mkv"));
        if readable {
            let mut args: Vec<OsString> =
                ["--gui-mode", "--ui-language", tools::ENGLISH, "-o", "side.mkv", "--no-audio", "--no-video", "--no-subtitles", "--no-buttons", "--no-track-tags", "--no-global-tags"]
                    .iter()
                    .map(|s| os(s))
                    .collect();
            if !chapters {
                args.push(os("--no-chapters"));
            }
            if !attach {
                args.push(os("--no-attachments"));
            }
            let mut input = os("=");
            input.push(&src);
            args.push(input);
            self.begin_hold("Muxing");
            let mm = self.tools.mkvmerge.clone();
            let p = self.run_tool("mkvmerge", &mm, &args, Flavor::Mkv, 0.0)?;
            if !matches!(p.code(), Some(0) | Some(1)) {
                return Err(self.failed(&p));
            }
        } else {
            let covers = if attach { self.covers()? } else { Vec::new() };
            if !chapters && covers.is_empty() {
                return Ok(None);
            }
            // a moment of silence, because ffmpeg writes no file without a stream
            let mut args: Vec<OsString> =
                ["-hide_banner", "-loglevel", "error", "-nostdin", "-progress", "pipe:2", "-nostats", "-i"].iter().map(|s| os(s)).collect();
            args.push(src.into_os_string());
            encode::delay_input(&mut args, self.early);
            args.extend(["-f", "lavfi", "-t", "0.1", "-i", "anullsrc", "-map", "1:a", "-map_chapters", if chapters { "0" } else { "-1" }, "-c", "copy"].iter().map(|s| os(s)));
            for (k, (name, mime)) in covers.iter().enumerate() {
                args.extend([os("-attach"), os(name), os(&format!("-metadata:s:t:{k}")), os(&format!("mimetype={mime}"))]);
                args.extend([os(&format!("-metadata:s:t:{k}")), os(&format!("filename={name}"))]);
            }
            args.push(os("side.mkv"));
            self.begin_hold("Muxing");
            let ff = self.tools.ffmpeg.clone();
            let p = self.run_tool("ffmpeg", &ff, &args, Flavor::Ffmpeg, 0.0)?;
            if !p.ok() {
                return Err(self.failed(&p));
            }
        }
        let info = probe::mkv_info(&self.tools, &side).ok_or_else(|| Fail::msg("Cannot read the chapters and attachments"))?;
        let attachments = if attach { info.attachments } else { Vec::new() };
        Ok(Some(Group { path: side, primary: true, matroska: false, start: 0.0, chapters: chapters && info.chapters > 0, tids: Vec::new(), attachments }))
    }

    /// The source's cover pictures, taken out into files: (name, MIME type). Notes when there is none to keep.
    fn covers(&mut self) -> R<Vec<(String, &'static str)>> {
        let src = a(&self.job.media.path);
        let streams = probe::ffmpeg_info(&self.tools, &src).map(|i| i.streams).unwrap_or_default();
        let pictures: Vec<_> = streams.iter().filter(|s| s.attached_pic).collect();
        let mut out: Vec<(String, &'static str)> = Vec::new();
        for s in &pictures {
            let (ext, mime) = match s.codec.as_str() {
                "mjpeg" => ("jpg", "image/jpeg"),
                "png" => ("png", "image/png"),
                "bmp" => ("bmp", "image/bmp"),
                "gif" => ("gif", "image/gif"),
                "tiff" => ("tiff", "image/tiff"),
                "webp" => ("webp", "image/webp"),
                _ => continue,
            };
            let name = if out.is_empty() { format!("cover.{ext}") } else { format!("cover{}.{ext}", out.len() + 1) };
            let mut args: Vec<OsString> =
                ["-hide_banner", "-loglevel", "error", "-nostdin", "-progress", "pipe:2", "-nostats", "-i"].iter().map(|s| os(s)).collect();
            args.push(src.clone().into_os_string());
            args.extend([os("-map"), os(&format!("0:{}", s.index))]);
            args.extend(["-c", "copy", "-f", "image2", "-update", "1"].iter().map(|s| os(s)));
            args.push(os(&name));
            self.begin_hold("Muxing");
            let ff = self.tools.ffmpeg.clone();
            let p = self.run_tool("ffmpeg", &ff, &args, Flavor::Ffmpeg, 0.0)?;
            if p.ok() && std::fs::metadata(self.tmp.join(&name)).is_ok_and(|m| m.len() > 0) {
                out.push((name, mime));
            }
        }
        if out.is_empty() || out.len() < pictures.len() {
            self.notes.push("Attachments left out (they cannot be read from this file)".into());
        }
        Ok(out)
    }

    /// The installed engine, with the filter script written for it, and the user's own.
    fn load_engine(&self, f: &Filters) -> R<Engine> {
        let engine = Engine::find(&self.tools).ok_or_else(|| Fail::msg(NO_ENGINE))?;
        std::fs::write(self.tmp.join(SCRIPT), filter::FILTER_PY).map_err(|e| Fail::msg(format!("Cannot write the filter script: {e}")))?;
        if let Some(path) = &f.script {
            let text = f.script_text.as_deref().ok_or_else(|| Fail::msg(script_gone(path)))?;
            std::fs::write(self.tmp.join(OWN_SCRIPT), text).map_err(|e| Fail::msg(format!("Cannot write the filter script: {e}")))?;
        } else if f.model.is_some() && !engine.ort {
            return Err(Fail::msg(NO_ORT));
        }
        Ok(engine)
    }

    // ----- convert -----

    fn convert(&mut self, taken: &[PathBuf]) -> R<Outcome> {
        let (job, o) = (self.job, self.o);
        let media = &job.media;
        let kept: Vec<usize> = (0..media.tracks.len()).filter(|&i| media.tracks[i].keep).collect();
        if kept.is_empty() {
            return Err(Fail::msg("No track selected"));
        }
        let mp4 = o.container == Container::Mp4;
        let mut vo = o.vo().clone();
        vo.ten_bit &= o.video.ten_bit_ok();
        let enc_video = o.video != VideoCodec::Copy;

        // Change speed: everything lasts `stretch` times as long
        let mut stretch = None;
        if o.rate == Rate::Speed {
            match kept.iter().map(|&i| &media.tracks[i]).find(|t| t.kind == Kind::Video) {
                Some(t) => {
                    let fps = t.video.as_ref().and_then(|v| v.fps).ok_or_else(|| Fail::msg("Change speed: the video's frame rate is unknown"))?;
                    stretch = encode::stretch(o, fps);
                }
                None => self.notes.push("Speed not changed: no video track is kept".into()),
            }
        }
        let differs = |t: &Track| t.kind == Kind::Video && t.video.as_ref().and_then(|v| v.fps).is_none_or(|f| other_rate(f, o.rate_to));
        if o.rate == Rate::Convert && !enc_video && kept.iter().any(|&i| differs(&media.tracks[i])) {
            self.notes.push("Frame rate not converted: the video is copied".into());
        }

        // what each kept track becomes
        #[derive(Clone, Copy, PartialEq)]
        enum Act {
            Copy,
            Video,
            Audio,
            Skip,
        }
        let mut act = vec![Act::Skip; media.tracks.len()];
        let mut dropped_pics = 0;
        let mut burned = kept.iter().copied().find(|&i| media.tracks[i].kind == Kind::Subtitle && media.tracks[i].burn);
        if burned.is_some() && !enc_video {
            // copied like any other track
            self.notes.push("Subtitles copied, not burned in: the video is copied".into());
            burned = None;
        }
        for &i in &kept {
            let t = &media.tracks[i];
            // neither copied nor converted: it goes onto the picture
            if burned == Some(i) {
                continue;
            }
            act[i] = match t.kind {
                Kind::Video if enc_video => Act::Video,
                // only an encode can stretch the sound itself
                Kind::Audio if stretch.is_some() && o.audio_for(t).codec != AudioCodec::Copy => Act::Audio,
                Kind::Audio if encode::audio_reencodes(&t.codec, t.channels, o.audio_for(t).codec, o.stereo, o.volume) => Act::Audio,
                // a FLAC of another depth than the one asked for
                Kind::Audio if matches!((o.audio_for(t).bits, t.bits16), (16, false) | (24, true)) => Act::Audio,
                _ => Act::Copy,
            };
            if mp4 && act[i] == Act::Copy {
                if t.kind == Kind::Subtitle && !encode::mp4_can_carry(Kind::Subtitle, &t.codec) {
                    act[i] = Act::Skip;
                    dropped_pics += 1;
                } else if !encode::mp4_can_carry(t.kind, &t.codec) {
                    return Err(Fail::msg(format!("MP4 cannot hold {} ({}); use MKV or convert it", t.codec, match t.kind { Kind::Video => "video", Kind::Audio => "audio", Kind::Subtitle => "subtitles" })));
                }
            }
        }
        if let Some(i) = burned {
            if !act.contains(&Act::Video) {
                return Err(Fail::msg("Subtitles can only be burned in when the video is encoded"));
            }
            let t = &media.tracks[i];
            if !encode::mp4_text_sub(&t.codec) && !burn::of_pictures(&t.codec) && !self.mkv_webvtt(t) {
                return Err(Fail::msg(format!("Track {} cannot be burned in: {} subtitles are not supported", i + 1, t.codec)));
            }
        }
        if act.iter().all(|x| matches!(x, Act::Skip)) {
            return Err(Fail::msg("No track selected"));
        }
        if dropped_pics > 0 {
            self.notes.push(format!("{dropped_pics} subtitle track(s) left out (MP4 holds text subtitles only)"));
        }
        let mut want_attach = job.keep_attachments && media.attachments > 0;
        if mp4 && want_attach {
            self.notes.push(edits::NO_MP4_ATTACHMENTS.into());
            want_attach = false;
        }
        // an outside chapters file takes the place of the source's
        let want_chapters = job.edits.chapters.is_none() && job.keep_chapters && media.chapters > 0;

        // checks before anything runs
        let outside = self.check_edits(mp4, &kept)?;
        let tl = self.tools.clone();
        if enc_video {
            if o.video.apple() && !cfg!(target_os = "macos") {
                return Err(Fail::msg(NO_APPLE));
            }
            let exe = match o.video {
                VideoCodec::X264 => &tl.x264,
                VideoCodec::X265 => &tl.x265,
                VideoCodec::SvtAv1 => &tl.svtav1,
                c if c.apple() => &tl.ffmpeg,
                c if c.amd_or_intel() => rigaya_exe(&tl, c),
                _ => &tl.nvencc,
            };
            if !exe.exists() {
                if o.video == VideoCodec::SvtAv1 && updates::cpu() != updates::Cpu::Avx2 {
                    return Err(Fail::msg(NO_SVT));
                }
                if o.video.amd_or_intel() {
                    let amd = exe == &tl.vceencc;
                    // Settings cannot install them on a Mac
                    if cfg!(target_os = "macos") {
                        return Err(Fail::msg(if amd { NO_AMF } else { NO_QSV }));
                    }
                    return Err(Fail::msg(format!("{} not found: install it in Settings", if amd { "VCEEncC" } else { "QSVEncC" })));
                }
                return Err(Fail::msg(format!("{} not found", exe.file_name().unwrap_or_default().to_string_lossy())));
            }
            if o.video == VideoCodec::X265 && updates::needs_newer(exe, updates::cpu()) {
                return Err(Fail::msg(updates::NEWER_X265));
            }
            for &i in &kept {
                if act[i] == Act::Video {
                    if media.tracks[i].video.as_ref().and_then(|v| v.dovi_profile) == Some(5) {
                        return Err(Fail::msg(DOVI_5));
                    }
                }
            }
        }
        if kept.iter().any(|&i| act[i] == Act::Audio) {
            for codec in [AudioCodec::Opus, AudioCodec::Aac] {
                if !kept.iter().any(|&i| act[i] == Act::Audio && o.audio_for(&media.tracks[i]).codec == codec) {
                    continue;
                }
                let exe = if codec == AudioCodec::Opus { &tl.opusenc } else { &tl.qaac };
                if !exe.exists() {
                    return Err(Fail::msg(format!("{} not found", exe.file_name().unwrap_or_default().to_string_lossy())));
                }
                if codec == AudioCodec::Aac {
                    if !crate::tools::wine_ready(exe) {
                        // on Linux Synmux brings one
                        if cfg!(target_os = "linux") {
                            return Err(Fail::msg("qaac needs Wine: see Settings"));
                        }
                        updates::need(&["wine"]).map_err(|e| Fail::msg(e.to_string()))?;
                    }
                    // a cancel is seen by the check after it
                    let needs = updates::needs_files(&engine::Real, exe, &self.tmp, self.ctl).unwrap_or(false);
                    self.check()?;
                    if needs {
                        return Err(Fail::msg("qaac needs Apple's files: see Settings"));
                    }
                }
            }
            for &i in &kept {
                if act[i] == Act::Audio && encode::layout_for(encode::out_channels(media.tracks[i].channels, o.stereo)).is_none() {
                    return Err(Fail::msg("Audio with more than 8 channels cannot be re-encoded; set Channels to Stereo"));
                }
            }
        }

        // held for the whole job: its folder cannot be removed meanwhile
        let engine = if o.filters.needs_engine() && act.contains(&Act::Video) { Some(self.load_engine(&o.filters)?) } else { None };

        if let Some(asked) = job.trim {
            let video = kept.iter().find(|&&i| act[i] != Act::Skip && media.tracks[i].kind == Kind::Video).map(|&i| &media.tracks[i]);
            let range = self.find_range(asked, video, engine.as_ref(), vo.ten_bit || video.and_then(|t| t.video.as_ref()).is_some_and(|v| self.tones(v)))?;
            for &i in &kept {
                let own = self.tagged(&media.tracks[i]) + if media.tracks[i].file.is_some() { self.outside } else { 0.0 };
                // subtitles are judged by their lines
                if act[i] != Act::Skip && media.tracks[i].kind != Kind::Subtitle && range.start > 0.0 && own <= range.start && self.ends_before(&media.tracks[i], range.start)? {
                    act[i] = Act::Skip;
                    self.notes.push(format!("Track {} left out: it ends before the start", i + 1));
                }
            }
            if act.iter().all(|x| matches!(x, Act::Skip)) {
                return Err(Fail::msg("Trim: every kept track ends before the start"));
            }
            for &i in &kept {
                let t = &media.tracks[i];
                if act[i] != Act::Video || self.host.is_some() || video.is_some_and(|v| v.index == t.index) {
                    continue;
                }
                let fps = t.video.as_ref().and_then(|v| v.fps).unwrap_or((25, 1));
                match self.picture_at(&self.track_src(t), t.index, range.start, fps) {
                    Ok((_, gap, held)) => self.holds.push((t.index, gap, held)),
                    // no picture left at the start: read as the deciding track is
                    Err(Fail::Msg(_)) => {}
                    Err(e) => return Err(e),
                }
            }
            self.range = Some(range);
        }
        self.find_early()?;

        if stretch.is_some() && kept.iter().any(|&i| act[i] == Act::Copy && media.tracks[i].kind == Kind::Audio) {
            self.notes.push("Copied sound was not resampled: it may click or drift at the new speed".into());
        }

        let mut burn = match burned {
            Some(i) => self.prepare_burn(i, None)?,
            None => None,
        };

        // stage weights: video 90, each audio 3 (and 1 to measure it), the remux steps 1, muxing 3, MP4 2
        let n_video = kept.iter().filter(|&&i| act[i] == Act::Video).count();
        let n_audio = kept.iter().filter(|&&i| act[i] == Act::Audio).count();
        let copied: Vec<usize> = kept.iter().copied().filter(|&i| act[i] == Act::Copy).collect();
        // how each video track is done: (scanned for chunks, why its quality cannot be measured, its HDR data,
        // chunks declined because the rate is converted)
        let mut ways: Vec<(bool, Option<&str>, (dynamic::Keep, Vec<String>), bool)> = Vec::new();
        // in the order the encodes will run
        let mut w: Vec<f32> = Vec::new();
        for &i in &kept {
            match act[i] {
                Act::Video => {
                    let t = &media.tracks[i];
                    let v = t.video.clone().unwrap_or_default();
                    let dur = self.length_of(t);
                    let tones = self.tones(&v);
                    let whole = chunk::needs_whole_file(o.video, &vo.extra);
                    let data = dynamic::choose(&dynamic::Case {
                        codec: o.video,
                        ten_bit: vo.ten_bit,
                        source_codec: &t.codec,
                        video: &v,
                        sdr: tones,
                        script: self.host.is_some() || o.filters.script.is_some(),
                        extra: &vo.extra,
                        rate_changes: o.filters.deint == Deint::Ivtc && v.fps.is_some_and(filter::telecined) || new_rate(o, &v).is_some(),
                        dovi_tool: tl.dovi_tool.exists(),
                        hdr10plus_tool: tl.hdr10plus_tool.exists(),
                    });
                    // a deinterlacer looks at the pictures before the first one, which a chunk does not have
                    // every worker would load a script again
                    let scan = engine.is_none()
                        && self.host.is_none()
                        && self.range_of(t).is_none_or(|r| r.seeks && r.held == 0.0)
                        && !o.video.hardware()
                        && !v.interlaced
                        && !filter::decoded(&v, &o.filters).bwdif
                        && !chunk::one_piece(o.video, &vo.extra)
                        // SVT-AV1 takes the HDR data for one encode of the whole file
                        && !(o.video == VideoCodec::SvtAv1 && data.0.any())
                        && dur > chunk::WORTH
                        && chunk::workers(v.width, v.height, chunk::free_ram()) > 1;
                    // a chunk's seek counts the source's pictures
                    let declined = scan && new_rate(o, &v).is_some();
                    let scan = scan && !declined;
                    let skip = quality::skip_reason(o.video, &if tones { encode::sdr_color() } else { encode::effective_color(&v) }, dur, &vo.extra)
                        .or(whole.then_some("the extra arguments need the whole file"));
                    let mut left = 90.0 / n_video.max(1) as f32;
                    if scan {
                        w.push(left * 0.05);
                        left *= 0.95;
                    }
                    if engine.is_some() && o.filters.crop == Crop::Auto {
                        w.push(left * 0.02);
                        left *= 0.98;
                    }
                    let capped = o.video.nvenc() && o.auto_quality && !quality::own_rate(o.video, &vo.extra);
                    if capped {
                        w.push(left * 0.01);
                        left *= 0.99;
                    }
                    if o.auto_quality && skip.is_none() {
                        let part = left * (60.0 / (60.0 + dur)) as f32;
                        if engine.is_some() || self.host.is_some() || (burn.is_some() && ways.is_empty()) || tones {
                            // the samples are filtered first (a script's: read first, subtitles: drawn first, HDR: made SDR first)
                            w.push(part * 0.3);
                            w.push(part * 0.7);
                        } else {
                            w.push(part);
                        }
                        left -= part;
                    }
                    if data.0.any() {
                        // reading the HDR data, the encode and, for HEVC, putting the data in
                        let part = left * 0.03;
                        w.push(part);
                        left -= part;
                        if dynamic::hevc(o.video) {
                            w.push(left - part);
                            left = part;
                        }
                    }
                    w.push(left);
                    ways.push((scan, skip, data, declined));
                }
                Act::Audio => {
                    if o.volume == Volume::Normalize {
                        w.push(1.0);
                    }
                    w.push(3.0);
                }
                _ => {}
            }
        }
        w.push(3.0);
        if stretch.is_some() {
            w.push(3.0);
        }
        if mp4 {
            w.push(2.0);
        }
        self.stages = Stages::new(w);
        let out_final = files::output_path(self.chosen, o, taken);

        // remux if needed, to know every copied track's mkvmerge id
        let primary_enc = kept.iter().any(|&i| act[i] != Act::Copy && media.tracks[i].file.is_none());
        let groups = self.groups(&copied, false, want_chapters, want_attach)?;
        self.check()?;

        // encode
        let mut enc_files: Vec<(usize, String, Option<(u32, u32)>)> = Vec::new(); // (track idx, file, fps)
        let mut frames: Vec<(usize, u64)> = Vec::new();
        let mut filtered: Vec<(usize, VideoInfo)> = Vec::new(); // what came out of the filters, by track
        let mut vn = 0;
        let mut an = 0;
        let mut tag_files: Vec<(usize, String)> = Vec::new(); // (track idx, file)
        let mut banner: Option<(PathBuf, String)> = None; // what the encoder says about itself
        let mut dovi: Vec<(u8, u8)> = Vec::new(); // the profile and compatibility written
        for &i in &kept {
            let t = media.tracks[i].clone();
            let src = self.track_src(&t);
            match act[i] {
                Act::Video => {
                    let v = t.video.clone().unwrap_or_default();
                    let (fps, assumed) = match v.fps {
                        Some(f) => (f, false),
                        None => ((25, 1), true),
                    };
                    let new = new_rate(o, &v);
                    if assumed && new.is_none() {
                        self.notes.push(FPS_ASSUMED.into());
                    }
                    // inverse telecine's 4/5 may be the rate asked for
                    let other = |f: (u32, u32)| filter::telecined(f) && other_rate((f.0 * 4, f.1 * 5), o.rate_to);
                    if o.rate == Rate::Convert && o.filters.deint == Deint::Ivtc && v.fps.is_some_and(other) {
                        self.note("Frame rate not converted: inverse telecine sets it".into());
                    }
                    // from here on the track is one of the new rate
                    let fps = new.unwrap_or(fps);
                    let mut filters = o.filters.clone();
                    if new.is_some() && filters.deint == Deint::Ivtc {
                        // the new rate must not pass for a telecined source
                        filters.deint = Deint::Off;
                        self.note("Inverse telecine skipped: the source is not 29.97 fps".into());
                    }
                    let name = format!("v{vn}.{}", encode::video_ext(o.video));
                    let (scan, skip, (planned, dropped), declined) = ways[vn].clone();
                    vn += 1;
                    let dur = self.length_of(&t);
                    self.unsure = self.range.is_some() && self.tagged(&t) != t.duration;
                    let seen = filter::decoded(&v, &o.filters);
                    let range = self.range_of(&t);
                    // the first video track only; its time 0 is where the range starts
                    self.burn = burn.take().map(|mut b| {
                        b.zero += range.map_or(0.0, |r| r.start);
                        b
                    });
                    let delay = self.delay_of(&t)?;
                    let source = Source { path: &src, index: t.index, info: &seen, ten_bit: vo.ten_bit || self.tones(&v), fps, range, delay };
                    let plan = match &engine {
                        Some(e) => {
                            let mut crop = None;
                            if o.filters.crop == Crop::Auto {
                                self.begin("Analysing");
                                if dur > 0.0 {
                                    crop = self.detect_crop(&source, dur)?;
                                } else {
                                    self.notes.push("Automatic crop skipped: the length is unknown".into());
                                }
                            }
                            Some(self.plan(e, &v, fps, &filters, crop, source.ten_bit, None)?)
                        }
                        None => None,
                    };
                    let script = engine.as_ref().zip(plan.as_ref()).map(|(e, p)| {
                        // the user's script keeps the source's picture numbers
                        let start = range.filter(|_| o.filters.script.is_some()).map_or(0, |r| r.first);
                        let mut args = p.args.clone();
                        if start > 0 {
                            args.push(format!("start={start}"));
                        }
                        Script { engine: e, args, rates: (fps, p.fps), start }
                    });
                    let mut dec = Source { info: plan.as_ref().map_or(&seen, |p| &p.decoded), ..source }.decode_args();
                    if new.is_some() {
                        encode::end_exactly(&mut dec, fps);
                    }
                    // what the encoder gets
                    let (out, out_fps) = plan.as_ref().map_or((&seen, fps), |p| (&p.info, p.fps));
                    self.find_tone(out, vo.ten_bit)?;
                    let out = &self.toned(out);
                    // the most a graphics card's encoder takes
                    let limit = match o.video {
                        VideoCodec::NvencH264 | VideoCodec::AmfH264 | VideoCodec::QsvH264 | VideoCodec::VtH264 => 4096,
                        c if c.hardware() => 8192,
                        _ => u32::MAX,
                    };
                    if o.filters.model.is_some() && o.filters.script.is_none() && out.width.max(out.height) > limit {
                        return Err(Fail::msg(TOO_BIG));
                    }
                    self.trt = match engine.as_ref().zip(plan.as_ref()) {
                        Some((e, p)) => self.tensorrt(e, p, &source, dur)?,
                        None => Vec::new(),
                    };
                    self.finish_burn(plan.as_ref(), &v, out).map_err(|e| match (e, burned) {
                        (Fail::Msg(why), Some(i)) => Fail::msg(format!("Track {} cannot be burned in: {why}", i + 1)),
                        (e, _) => e,
                    })?;
                    let color = encode::effective_color(out);
                    let exe = match o.video {
                        VideoCodec::X264 => tl.x264.clone(),
                        VideoCodec::X265 => tl.x265.clone(),
                        VideoCodec::SvtAv1 => tl.svtav1.clone(),
                        c if c.apple() => tl.ffmpeg.clone(),
                        c if c.amd_or_intel() => rigaya_exe(&tl, c).clone(),
                        _ => tl.nvencc.clone(),
                    };
                    let mut vo = vo.clone();
                    let scan = if scan {
                        self.begin("Analysing");
                        Some(self.scan(&source, dur)?)
                    } else {
                        None
                    };
                    let capped = o.video.nvenc() && o.auto_quality && !quality::own_rate(o.video, &vo.extra);
                    let mut starts = quality::starts(dur).to_vec();
                    let (mut source_bytes, mut source_span) = (0, None);
                    if capped {
                        self.begin("Analysing");
                        let r = self.packets(&source, dur);
                        if let Ok((bytes, span, hard)) = self.measured(r)? {
                            let model = plan.as_ref().is_some_and(|p| p.enlarged);
                            (source_bytes, source_span) = (source_bound(bytes, model, (out.width, out.height), (v.width, v.height)), span);
                            if !hard.is_empty() {
                                starts = hard;
                            }
                        }
                    }
                    let cap = capped.then(|| {
                        let most = scenes::max_bitrate(out.width, out.height, &vo.extra);
                        scenes::average_cap(out.width, out.height, source_bytes, source_span.unwrap_or(dur)).min(most).max(1)
                    });
                    let at_most = cap.map(|c| format!(", at most {c} kb/s on average")).unwrap_or_default();
                    if o.auto_quality {
                        let found = match skip {
                            Some(why) => Err(why.to_string()),
                            None => {
                                self.begin("Finding quality");
                                match (&script, &plan) {
                                    (Some(f), Some(p)) => self.find_filtered_quality(&source, f, p, &vo, &exe, &starts)?,
                                    _ if self.host.is_some() || self.burn.is_some() || self.tone.is_some() => self.find_script_quality(&source, &vo, &exe, &starts)?,
                                    _ => self.find_quality(&source, &vo, &exe, &starts)?,
                                }
                            }
                        };
                        let scale = quality::scale_name(o.video);
                        match found {
                            Ok(q) => {
                                vo.quality = q;
                                self.notes.push(format!("Auto quality: {scale} {q}{at_most}"));
                            }
                            Err(why) => self.notes.push(format!("Auto quality not used ({why}): {scale} {}{at_most}", vo.quality)),
                        }
                    }
                    for n in dropped {
                        self.note(n);
                    }
                    let mut keep = planned;
                    let mut pictures = 0;
                    if planned.any() {
                        self.begin("Reading HDR data");
                        // the borders Dolby Vision describes are cut, scaled or turned away
                        let zero = plan.as_ref().is_some_and(|p| p.kept != [0; 4])
                            || (out.width, out.height) != (v.width, v.height)
                            || o.filters.rotate != Rotate::Off
                            || v.rotated;
                        // the track is read whole, also in a trimmed job
                        let whole = if t.duration > 0.0 { t.duration } else { media.duration };
                        pictures = self.read_dynamic(&src, t.index, whole, &mut keep, zero, vn - 1, range.map(|r| (r, fps)))?;
                    }
                    self.begin("Video");
                    let mut p = Prog::default();
                    let mut chunked = false;
                    if declined {
                        self.note("Encoded in one piece (the frame rate is converted)".into());
                    }
                    if let Some(scan) = scan {
                        let done = match scan {
                            Ok(sc) => self.chunks(&source, &sc, &vo, &exe, &name)?.map(|()| sc),
                            Err(why) => Err(why),
                        };
                        match done {
                            Ok(sc) => {
                                chunked = true;
                                (p.frames, p.dup, p.drop) = (sc.crc.len() as u64, sc.dup, sc.drop);
                                if sc.damaged && !self.notes.iter().any(|n| n == DAMAGED) {
                                    self.notes.push(DAMAGED.into());
                                }
                            }
                            Err(why) if why.is_empty() => {}
                            Err(why) => {
                                self.notes.push(format!("Encoded in one piece ({why})"));
                                self.stages.restart();
                            }
                        }
                    }
                    if !chunked {
                        let mut limits = if o.video.nvenc() {
                            scenes::max_bitrate_args(scenes::max_bitrate(out.width, out.height, &vo.extra))
                        } else {
                            Vec::new()
                        };
                        if let Some(c) = cap {
                            limits.extend(scenes::cap_args(c, vo.quality));
                        }
                        let mut part = None;
                        if LINUX && matches!(o.video, VideoCodec::AmfAv1 | VideoCodec::AmfHevc | VideoCodec::AmfH264) {
                            let whole = if o.video == VideoCodec::AmfAv1 {
                                Some("AV1")
                            } else {
                                chunk::needs_one_vceencc(&vo.extra).then_some("the extra arguments need it")
                            };
                            match whole {
                                Some(why) => self.note(format!("Encoded in one piece ({why}): VCEEncC may need as much memory as the finished video is large")),
                                None => part = Some(parts::limit()),
                            }
                        }
                        let before = self.notes.len();
                        let mut draw = self.drawing(0, out_fps, out, vo.ten_bit);
                        if range.is_some_and(|r| !r.seeks) {
                            self.pictures = source.limit().unwrap_or((dur * fps.0 as f64 / fps.1 as f64).round() as u64);
                        }
                        p = loop {
                            let data = keep.encoder_args(o.video, vn - 1);
                            let mut all = limits.clone();
                            all.extend(data.iter().cloned());
                            let enc = encode::encoder_args(o.video, &vo, o.content, &color, out_fps, &all, &name);
                            self.seen.args = vec![enc.clone()];
                            let mut draw_failed = false;
                            match self.pipeline((&tl.ffmpeg, dec.clone()), script.as_ref(), draw.as_deref(), (&exe, enc), &name, dur, part, &mut draw_failed) {
                                // the graphics card may be what failed: once more on the processor
                                Err(Fail::Msg(_)) if draw_failed && self.tone.is_some() && self.card == Some(true) => {
                                    self.check()?;
                                    self.notes.truncate(before);
                                    self.card = Some(false);
                                    self.find_tone(plan.as_ref().map_or(&seen, |p| &p.info), vo.ten_bit)?;
                                    if let Some(b) = &mut self.burn {
                                        b.tone = self.tone.as_ref().map(|t| t.filters.clone());
                                    }
                                    draw = self.drawing(0, out_fps, out, vo.ten_bit);
                                    let _ = std::fs::remove_file(self.tmp.join(&name));
                                    self.stages.restart();
                                }
                                // an AV1 encoder given the HDR data may be what refuses it: once more without
                                r if refused_data(&r, &data, draw_failed) => {
                                    self.check()?;
                                    self.notes.truncate(before);
                                    for (there, what) in [(keep.dv.is_some(), "Dolby Vision"), (keep.plus, "HDR10+")] {
                                        if there {
                                            self.note(format!("{what} dropped: the encoder refused it"));
                                        }
                                    }
                                    keep = Default::default();
                                    let _ = std::fs::remove_file(self.tmp.join(&name));
                                    self.stages.restart();
                                }
                                r => break r?,
                            }
                        };
                        self.pictures = 0;
                        self.write_colours(o.video, &color, &vo.extra, &name)?;
                    }
                    if planned.any() {
                        if dynamic::hevc(o.video) {
                            self.begin("Writing HDR data");
                        }
                        self.write_dynamic(o.video, vn - 1, &name, &mut keep, pictures, &p)?;
                        if let Some(compat) = keep.dv {
                            dovi.push((if dynamic::hevc(o.video) { 8 } else { 10 }, compat));
                        }
                    }
                    if !mp4 && encode::tagged(o.video) {
                        if banner.as_ref().is_none_or(|(e, _)| *e != exe) {
                            let mut cmd = tools::command(&exe);
                            cmd.arg(if exe == tl.ffmpeg { "-version" } else { "--version" }).current_dir(&self.tmp);
                            let rigaya = o.video != VideoCodec::SvtAv1 && exe != tl.ffmpeg;
                            let said = capture_within(self.ctl, cmd, Duration::from_secs(5), rigaya).map(|c| c.stdout + &c.stderr);
                            banner = Some((exe.clone(), said.unwrap_or_default()));
                        }
                        let said = format!("{}\n{}", banner.as_ref().map_or("", |b| &b.1), self.seen.build);
                        let encoder = encode::encoder_text(o.video, &said, vo.ten_bit);
                        let xml = encode::tags_xml(&encoder, &encode::common_settings(o.video, &self.seen.args));
                        let file = format!("enctags{i}.xml");
                        // without it the file only lacks the two lines
                        if std::fs::write(self.tmp.join(&file), xml).is_ok() {
                            tag_files.push((i, file));
                        }
                    }
                    if capped {
                        let size = std::fs::metadata(self.tmp.join(&name)).map_or(0, |m| m.len());
                        self.notes.extend(scenes::size_note(size, source_bytes));
                    }
                    // some AMD cards encode AV1 in fixed blocks and leave the filling in the picture
                    if o.video == VideoCodec::AmfAv1 {
                        let made = probe::probe_any(&tl, &self.tmp.join(&name)).ok();
                        if let Some(v) = made.as_ref().and_then(|m| m.tracks.first()?.video.as_ref()).filter(|v| v.width > out.width || v.height > out.height) {
                            self.notes.push(format!("The AMD encoder enlarged the picture to {}x{}", v.width, v.height));
                        }
                    }
                    if p.dup > 0 || p.drop > 0 {
                        self.notes.push(format!("Frame rate converted: {} frame(s) repeated, {} dropped", p.dup, p.drop));
                    }
                    if let Some(n) = source.limit() {
                        let sent = |n: u64| script.as_ref().map_or(n, |s| converted(s.start + n, s.rates.0, s.rates.1) - converted(s.start, s.rates.0, s.rates.1));
                        let (all, own) = (sent(n), sent((dur * fps.0 as f64 / fps.1 as f64).round() as u64));
                        if p.frames != all {
                            // only a video known to reach the end can have lost them; a shorter one just ends
                            if range.is_some_and(|r| self.tagged(&t) >= r.end) {
                                return Err(Fail::msg(format!("Trim failed: {} of {all} pictures", p.frames)));
                            }
                            if self.tagged(&t) <= 0.0 || p.frames + 1 < own {
                                self.notes.push(format!("Track {}: the video ends early ({} of {all} pictures)", i + 1, p.frames));
                            }
                        }
                    }
                    frames.push((i, p.frames));
                    enc_files.push((i, name, Some(out_fps)));
                    filtered.push((i, out.clone()));
                    self.burn = None;
                }
                Act::Audio => {
                    an += 1;
                    let AudioPick { codec, rate, number, bits } = o.audio_for(&t);
                    let rate = rate.unwrap_or(RateMode::Vbr); // only Opus and AAC use it
                    let ext = encode::audio_ext(codec);
                    let name = format!("a{}.{ext}", an - 1);
                    let dur = self.length_of(&t);
                    // how long it lasts once encoded
                    let long = stretch.map_or(dur, |(n, d)| dur * n as f64 / d as f64);
                    self.unsure = self.range.is_some() && self.tagged(&t) != t.duration;
                    let mut cut = self.range.map(|r| r.cut(t.file.is_some()));
                    if let Some(c) = cut.as_mut().filter(|_| t.file.is_some()) {
                        (c.start, c.end) = (c.start - self.outside, c.end.map(|e| e - self.outside));
                    }
                    let delay = self.delay_of(&t)?;
                    let count = if n_audio > 1 { format!(" {an}/{n_audio}") } else { String::new() };
                    let (gain, limit) = match o.volume {
                        Volume::Original => (None, false),
                        Volume::Gain(db) => (Some(db as f64), db > 0),
                        Volume::Normalize => {
                            self.begin(&format!("Measuring audio{count}"));
                            let af = encode::audio_chain(codec, t.channels, o.stereo, mp4, None, false);
                            (self.measure_gain(&src, t.index, &af, cut, delay, dur)?, false)
                        }
                    };
                    let mut af = encode::audio_chain(codec, t.channels, o.stereo, mp4, gain, limit);
                    if let Some(r) = stretch {
                        af = format!("{af},{}", encode::speed_filter(r, t.hz, o.rate_pitch));
                    }
                    let channels = encode::out_channels(t.channels, o.stereo);
                    self.begin(&format!("Audio{count}"));
                    let noted = self.notes.len();
                    let mut flac = None;
                    if codec == AudioCodec::Flac {
                        let exact16 = t.bits16 && gain.is_none() && channels == t.channels && stretch.is_none();
                        let mut args = encode::flac_args(&src, t.index, &af, number, exact16, bits, &name, cut);
                        encode::delay_input(&mut args, delay);
                        let p = self.run_tool("ffmpeg", &tl.ffmpeg, &args, Flavor::Ffmpeg, long)?;
                        if !p.ok() {
                            return Err(self.failed(&p));
                        }
                        self.check_written(&name, &p.name)?;
                        flac = Some(p);
                    } else {
                        let mut dec = encode::audio_decoder_args(&src, t.index, &af, cut);
                        encode::delay_input(&mut dec, delay);
                        let kbps = encode::audio_bitrate(number, channels, codec);
                        let (exe, enc) = if codec == AudioCodec::Opus {
                            (tl.opusenc.clone(), encode::opus_args(rate, kbps, &o.opus_extra, &name))
                        } else {
                            // a -V level does not scale with the channels
                            let n = if rate == RateMode::Vbr { number } else { kbps };
                            (tl.qaac.clone(), encode::qaac_args(rate, n, &o.qaac_extra, &name))
                        };
                        self.pipeline((&tl.ffmpeg, dec), None, None, (&exe, enc), &name, long, None, &mut false)?;
                    }
                    let made = self.range.and_then(|_| probe::probe_any(&tl, &self.tmp.join(&name)).ok()).map(|m| m.duration);
                    // an empty Opus file still lasts its pre-skip
                    if made.is_some_and(|s| s < 0.05) {
                        self.notes.truncate(noted);
                        self.notes.push(format!("Track {} left out: it ends before the start", i + 1));
                        continue;
                    }
                    if let Some(p) = flac {
                        let out_us = lock(&p.prog).out_us;
                        self.note_damage(&p, out_us, long);
                    }
                    if let Some(made) = made.filter(|_| self.tagged(&t) > 0.0 && dur > 0.0) {
                        if long - made > 0.1 {
                            self.notes.push(format!("Track {}: the sound lasts {made:.1} s instead of {long:.1} s", i + 1));
                        }
                    }
                    enc_files.push((i, name, None));
                }
                _ => {}
            }
        }
        self.check()?;
        if self.range.is_some() && enc_files.is_empty() && copied.is_empty() {
            return Err(Fail::msg("Trim: every kept track ends before the start"));
        }

        // mux
        let mut inputs: Vec<MuxInput> = Vec::new();
        let mut place_of: Vec<Option<(usize, u32)>> = vec![None; media.tracks.len()];
        let mut chapters = self.cut_inputs(&groups, &mut inputs, &mut place_of, want_attach)?;
        // with nothing encoded a Matroska source's tracks keep its late start, and so do its own chapters: what is not
        // its own goes that much later
        let kept_start = groups.iter().find(|g| g.primary && !g.tids.is_empty()).map_or(media.start, |g| g.start);
        let kept_start = if self.range.is_none() && media.matroska && !primary_enc && kept_start > 0.0005 { kept_start } else { 0.0 };
        let later = self.outside + kept_start;
        // the second pass of Change speed moves copied tracks and text, not encoded sound
        let sync = |i: usize, s: f64| (s * stretch.filter(|_| act[i] == Act::Audio).map_or(1.0, |(n, d)| n as f64 / d as f64) * 1000.0).round() as i64;
        if let Some(xml) = &outside {
            chapters = self.outside_chapters(xml.clone(), later)?;
        }
        let attach = if mp4 {
            Vec::new()
        } else {
            let taken: Vec<&str> = groups.iter().filter(|g| g.primary && want_attach).flat_map(|g| &g.attachments).map(|x| x.name.as_str()).collect();
            self.added_attachments(&taken)
        };
        // copied tracks whose place beside the encoded ones is to be checked: (input, tracks)
        let mut late: Vec<(usize, Vec<usize>)> = Vec::new();
        let whole = self.range.is_none();
        let mut edited = Vec::new();
        for g in &groups {
            edited.push(whole && !g.primary && self.edited(g)?);
        }
        // what is put in its place beside the source needs the source in its own
        let beside = self.host.is_none() && !media.matroska && (!enc_files.is_empty() || groups.iter().any(|g| !g.primary && !g.tids.is_empty()));
        // the copied video that brings back pictures its source hides: (input, tracks)
        let mut pushed: Option<(usize, Vec<usize>)> = None;
        for (g, &added) in groups.iter().zip(&edited).filter(|_| whole) {
            // what ffmpeg remuxed of a source that is not Matroska is checked too, not shifted
            let shift = if g.matroska && !(g.primary && !media.matroska) && primary_enc && g.start > 0.0005 { Some(-((g.start * 1000.0).round() as i64)) } else { None };
            let shift = if !g.primary && later > 0.0 { Some(shift.unwrap_or(0) + (later * 1000.0).round() as i64) } else { shift };
            let inp_idx = inputs.len();
            let mut tracks = Vec::new();
            for &(i, tid) in &g.tids {
                let t = &media.tracks[i];
                tracks.push(MuxTrack {
                    kind: t.kind,
                    tid,
                    lang: self.lang(&t.lang),
                    title: t.title.clone(),
                    default: t.default,
                    forced: t.forced,
                    video: None,
                    tags: None,
                    sync_ms: shift,
                });
                place_of[i] = Some((inp_idx, tid));
            }
            let chaptered = g.primary && !media.matroska && (g.chapters || outside.is_some());
            if ((beside || chaptered) && g.primary && !g.tids.is_empty()) || added {
                let (mut first, mut next, mut heard) = (f64::INFINITY, f64::INFINITY, f64::INFINITY);
                let (mut priming, mut hidden, mut aac) = (false, false, false);
                for &(i, _) in &g.tids {
                    let t = &media.tracks[i];
                    let times: Vec<(f64, bool)> = match self.shown.iter().find(|x| x.0 == i) {
                        Some(x) => x.1.iter().map(|x| (*x, false)).collect(),
                        None => {
                            let packets = self.listed(&self.track_src(t), t.index, None, &["-frames", "8"], None)?;
                            hidden |= t.kind == Kind::Video && packets.iter().any(|p| p.discard);
                            packets.iter().filter(|p| !p.untimed && (!p.discard || t.kind == Kind::Audio)).map(|p| (p.time, p.discard)).collect()
                        }
                    };
                    // `listed` counts from the source's start
                    let zero = if added { media.start - self.early } else { 0.0 };
                    let times: Vec<(f64, bool)> = times.into_iter().map(|x| (x.0 + zero, x.1)).collect();
                    if let Some(least) = times.iter().min_by(|a, b| a.0.total_cmp(&b.0)).filter(|x| x.0 < first) {
                        (first, priming) = *least;
                        aac = t.codec == "aac";
                        next = times.iter().map(|x| x.0).filter(|x| *x > -0.001).fold(f64::INFINITY, f64::min);
                        heard = times.iter().filter(|x| !x.1).map(|x| x.0).fold(f64::INFINITY, f64::min);
                    }
                }
                // mkvmerge starts such a source at the first packet it keeps, without the priming of delayed sound.
                // Where a cut hides more than was listed here (`heard` is infinite) it keeps all, from before the list
                let delayed = priming && heard > 0.001 && !hidden && !g.matroska;
                if hidden && g.primary {
                    pushed = Some((inp_idx, g.tids.iter().map(|x| x.0).collect()));
                } else if !beside && !added {
                    // chapters alone do not move the tracks
                } else if first.is_finite() && (first > 0.001 || (first < -0.001 && delayed)) {
                    late.push((inp_idx, g.tids.iter().map(|x| x.0).collect()));
                } else if first < -0.001 && (priming || next < -first || (aac && first < -0.005)) && !g.matroska {
                    // the encoder's priming, which an MP4 hides before its zero, would put the rest that much late: moved
                    // back, mkvmerge drops it. Not where that loses more sound than it moves (AC-3), nor beside hidden
                    // pictures: the key picture of the shown ones would go. A remux has the sound in its place already.
                    // An AAC packet hidden in part is priming too: without the one before it, it does not decode whole.
                    // Rounded so that the next packet stays
                    tracks.iter_mut().for_each(|t| t.sync_ms = Some(shift.unwrap_or(0) + (first * 1000.0).trunc() as i64));
                }
            }
            inputs.push(MuxInput {
                file: g.path.to_string_lossy().into_owned(),
                primary: g.primary,
                chapters: g.chapters,
                attachments: g.primary && want_attach,
                chapter_sync_ms: shift,
                tracks,
            });
        }
        for (i, name, fps) in &enc_files {
            let t = &media.tracks[*i];
            let video = match (t.kind, fps) {
                (Kind::Video, Some(f)) => {
                    let seen = filtered.iter().find(|(x, _)| x == i).map(|(_, v)| v.clone());
                    let v = seen.or_else(|| t.video.clone()).unwrap_or_default();
                    Some(EncodedVideo { fps: *f, dar: v.dar, color: encode::effective_color(&v) })
                }
                _ => None,
            };
            let tags = tag_files.iter().find(|(x, _)| x == i).map(|(_, f)| f.clone());
            let inp_idx = inputs.len();
            inputs.push(MuxInput {
                file: name.clone(),
                primary: false,
                chapters: false,
                attachments: false,
                chapter_sync_ms: None,
                tracks: vec![MuxTrack { kind: t.kind, tid: 0, lang: self.lang(&t.lang), title: t.title.clone(), default: t.default, forced: t.forced, video, tags, sync_ms: (kept_start > 0.0).then(|| sync(*i, kept_start)) }],
            });
            place_of[*i] = Some((inp_idx, 0));
        }
        let order: Vec<(usize, u32)> = job.track_order().into_iter().filter_map(|i| place_of[i]).collect();
        if self.range.is_some() && order.is_empty() {
            return Err(Fail::msg("Trim: every kept track ends before the start"));
        }
        let mkv = self.tmp.join("out.mkv");
        let mut again = false;
        loop {
            let mut margs = encode::mux_args("out.mkv", &inputs, &order, if mp4 { Some(10000) } else { None });
            if let Some(file) = chapters {
                margs.splice(0..0, ["--chapters".to_string(), file.to_string()]);
            }
            margs.splice(0..0, attach.iter().cloned());
            if again {
                self.begin_hold("Adjusting sync");
            } else {
                self.begin("Muxing");
            }
            self.mkvmerge_opts(margs)?;
            self.verify_mkv(&mkv, &order, &frames, &place_of)?;
            if again {
                break;
            }
            again = self.resync(&late, later, &mut inputs, &order, &place_of, &mkv)?;
            // moved back, those pictures would take the key one along: all the rest goes later instead
            let push = match &pushed {
                Some((_, tracks)) => self.apart(tracks, 0.0, &order, &place_of, &mkv)?,
                None => 0.0,
            };
            if push > 0.001 {
                let ms = (push * 1000.0).round() as i64;
                let own = pushed.as_ref().map(|x| x.0);
                for (k, input) in inputs.iter_mut().enumerate() {
                    input.chapter_sync_ms = Some(input.chapter_sync_ms.unwrap_or(0) + ms);
                    if Some(k) != own {
                        let encoded = place_of.iter().position(|p| *p == Some((k, 0))).filter(|&i| enc_files.iter().any(|x| x.0 == i));
                        let ms = encoded.map_or(ms, |i| sync(i, push));
                        input.tracks.iter_mut().for_each(|t| t.sync_ms = Some(t.sync_ms.unwrap_or(0) + ms));
                    }
                }
                if let Some(xml) = &outside {
                    chapters = self.outside_chapters(xml.clone(), push + self.outside)?;
                }
                again = true;
            } else if let Some((input, _)) = pushed.as_ref().filter(|_| push < -0.001) {
                // they start later than what is hidden of them: moved on, nothing is lost
                inputs[*input].tracks.iter_mut().for_each(|t| t.sync_ms = Some(t.sync_ms.unwrap_or(0) - (push * 1000.0).round() as i64));
                again = true;
            }
            if !again {
                break;
            }
        }
        // copied sound is cut at packets: held to the range where the source's own end is known to reach it
        if let Some(r) = self.range {
            let made = probe::probe_any(&tl, &a(&mkv)).ok();
            for &i in &copied {
                let t = &media.tracks[i];
                if t.kind != Kind::Audio || self.tagged(t) < r.end {
                    continue;
                }
                let Some(at) = order.iter().position(|x| Some(*x) == place_of[i]) else { continue };
                // mkvmerge's tag is a length; laced packets have no times of their own to take an end from
                let length = made.as_ref().and_then(|m| m.tracks.get(at)).map_or(0.0, |t| t.duration);
                // listed takes the source's start off; the result starts at 0
                let first = self.listed(&mkv, at as u32, None, &["-frames", "1"], None)?.first().map_or(0.0, |p| (p.time + media.start).max(0.0));
                let got = first + length;
                if length > 0.0 && (got - r.length()).abs() > 0.1 {
                    self.notes.push(format!("Track {}: the sound ends at {got:.1} s instead of {:.1} s", i + 1, r.length()));
                }
            }
        }

        if let Some(r) = stretch {
            let tracks: Vec<encode::Retime> = order
                .iter()
                .map(|x| {
                    let i = place_of.iter().position(|p| *p == Some(*x)).unwrap_or(0);
                    match act[i] {
                        Act::Video => enc_files.iter().find(|e| e.0 == i).and_then(|e| e.2).map_or(encode::Retime::Times, |f| encode::Retime::Rate(encode::retimed(f, r))),
                        Act::Audio => encode::Retime::Kept,
                        _ => encode::Retime::Times,
                    }
                })
                .collect();
            self.begin("Muxing");
            let chaptered = chapters.is_some() || inputs.iter().any(|x| x.primary && x.chapters);
            self.mkvmerge_opts(encode::speed_args("fast.mkv", "out.mkv", &tracks, !job.edits.order.is_empty(), chaptered, r, if mp4 { Some(10000) } else { None }))?;
            let fast = self.tmp.join("fast.mkv");
            self.verify_mkv(&fast, &order, &frames, &place_of)?;
            // over out.mkv, in the job's own folder
            std::fs::rename(&fast, &mkv).map_err(|e| Fail::msg(format!("Cannot replace the muxed file: {e}")))?;
            for e in &mut enc_files {
                e.2 = e.2.map(|f| encode::retimed(f, r));
            }
        }

        let result = if mp4 {
            self.to_mp4(&mkv, &enc_files)?
        } else {
            mkv
        };
        self.check()?;
        if !result.exists() {
            return Err(Fail::msg("The result is missing"));
        }
        self.check_dovi(&result, &dovi);
        let placed = place(&result, &out_final).map_err(|e| Fail::msg(format!("Cannot write {}: {e}", out_final.display())))?;
        Ok(Outcome { output: placed, note: self.notes.join("; ") })
    }

    /// Whether the group is sound in an MP4, whose edit list hides priming or delays the sound: mkvmerge starts what
    /// is taken from it at 0 all the same.
    fn edited(&self, g: &Group) -> R<bool> {
        if g.path.starts_with(a(&self.tmp)) || !g.tids.iter().any(|x| self.job.media.tracks[x.0].kind == Kind::Audio) {
            return Ok(false);
        }
        let said = probe::capture(&self.tools.ffmpeg, &["-hide_banner".as_ref(), "-i".as_ref(), g.path.as_os_str()]).map_err(Fail::msg)?;
        Ok(trim::mp4(&said.stderr))
    }

    /// Holds the copied tracks of `late` against the source in the muxed file: sets their inputs' sync and says
    /// whether to mux again. `later`: see `apart`.
    fn resync(&mut self, late: &[(usize, Vec<usize>)], later: f64, inputs: &mut [MuxInput], order: &[(usize, u32)], place_of: &[Option<(usize, u32)>], mkv: &Path) -> R<bool> {
        let mut moved = false;
        for (input, tracks) in late {
            let apart = self.apart(tracks, later, order, place_of, mkv)?;
            if apart.abs() > 0.001 {
                inputs[*input].tracks.iter_mut().for_each(|t| t.sync_ms = Some(t.sync_ms.unwrap_or(0) - (apart * 1000.0).round() as i64));
                moved = true;
            }
        }
        Ok(moved)
    }

    /// How much later the muxed file has the copied tracks of one input than the source, each from its container's start.
    /// `later`: how much later than its own times another file belongs.
    fn apart(&mut self, tracks: &[usize], later: f64, order: &[(usize, u32)], place_of: &[Option<(usize, u32)>], mkv: &Path) -> R<f64> {
        let media = &self.job.media;
        let mkv = a(mkv);
        let own: Vec<(usize, u32)> = tracks.iter().filter_map(|&i| Some((i, order.iter().position(|x| Some(*x) == place_of[i])? as u32))).collect();
        let zero = if own.iter().any(|x| media.tracks[x.0].file.is_some()) { -later } else { media.start - self.early };
        if let Some(apart) = self.same_packet(media, &own, &mkv)? {
            return Ok(apart + zero);
        }
        let &(i, at) = own.iter().find(|x| media.tracks[x.0].kind == Kind::Audio).unwrap_or(&own[0]);
        let first = |p: Vec<trim::Packet>| p.into_iter().map(|p| p.time).reduce(f64::min);
        let there = first(self.listed(&mkv, at, None, &["-frames", "8"], None)?);
        let here = self.listed(&self.track_src(&media.tracks[i]), media.tracks[i].index, None, &["-frames", "8"], None)?;
        let here = first(trim::unprimed(here, media.tracks[i].kind));
        there.zip(here).map(|(there, here)| there + zero - here).ok_or_else(|| Fail::msg("The tracks' times cannot be read"))
    }

    /// The finished MKV has every track and every frame sent.
    fn verify_mkv(&mut self, mkv: &Path, order: &[(usize, u32)], frames: &[(usize, u64)], place_of: &[Option<(usize, u32)>]) -> R<()> {
        let info = probe::mkv_info(&self.tools, &a(mkv)).ok_or_else(|| Fail::msg("The muxed file cannot be read back"))?;
        if info.tracks.iter().filter(|t| t.kind.is_some()).count() != order.len() {
            return Err(Fail::msg("The muxed file lacks tracks"));
        }
        // not every mkvmerge tells the count it writes in the tags
        let counts = if info.tracks.iter().any(|t| t.kind == Some(Kind::Video) && t.frames.is_none()) { probe::counted_pictures(&self.tools, &a(mkv)) } else { Vec::new() };
        let media = &self.job.media;
        // output position k (in `order`) is the k-th track listed in the file
        for &(i, sent) in frames {
            let pos = order.iter().position(|x| Some(*x) == place_of[i]).unwrap_or(usize::MAX);
            let t = info.tracks.get(pos);
            if t.and_then(|t| t.kind) != Some(Kind::Video) || media.tracks[i].kind != Kind::Video {
                return Err(Fail::msg("The muxed file's tracks are not as planned"));
            }
            match t.and_then(|t| t.frames).or_else(|| *counts.get(pos)?) {
                Some(n) if n == sent => {}
                Some(n) => return Err(Fail::msg(format!("Video incomplete: {n} of {sent} frames reached the file"))),
                None => return Err(Fail::msg("Cannot verify the video frame count")),
            }
        }
        Ok(())
    }

    /// One mkvmerge run with its options in a file; its warnings become notes.
    fn mkvmerge_opts(&mut self, margs: Vec<String>) -> R<()> {
        // the @option file keeps odd characters and long lines safe
        let json = format!("[{}]", margs.iter().map(|s| json_str(s)).collect::<Vec<_>>().join(",\n"));
        std::fs::write(self.tmp.join("opts.json"), json).map_err(|e| Fail::msg(format!("Cannot write the option file: {e}")))?;
        let mm = self.tools.mkvmerge.clone();
        let p = self.run_tool("mkvmerge", &mm, &[os("@opts.json")], Flavor::Mkv, 0.0)?;
        match p.code() {
            Some(0) => {}
            Some(1) => {
                for wline in lock(&p.prog).warnings.iter() {
                    let n = format!("mkvmerge: {wline}");
                    if !self.notes.contains(&n) {
                        self.notes.push(n);
                    }
                }
            }
            _ => return Err(self.failed(&p)),
        }
        Ok(())
    }

    /// The MKV becomes an MP4; picture subtitles and attachments are already out of it.
    fn to_mp4(&mut self, mkv: &Path, enc_files: &[(usize, String, Option<(u32, u32)>)]) -> R<PathBuf> {
        let info = probe::probe_any(&self.tools, &a(mkv)).map_err(|e| Fail::msg(format!("Cannot read the muxed file: {e}")))?;
        let maps: Vec<u32> = info.tracks.iter().map(|t| t.index).collect();
        let mut hevc = Vec::new();
        let mut vpos = 0;
        for t in &info.tracks {
            if t.kind == Kind::Video {
                if t.codec == "hevc" {
                    hevc.push(vpos);
                }
                vpos += 1;
            }
        }
        let fps = enc_files.iter().find_map(|(_, _, f)| *f);
        let args = encode::mp4_args("out.mkv", "out.mp4", &maps, &hevc, fps.map(encode::mp4_timescale));
        self.begin("Muxing");
        let ff = self.tools.ffmpeg.clone();
        let p = self.run_tool("ffmpeg", &ff, &args, Flavor::Ffmpeg, info.duration)?;
        if !p.ok() {
            return Err(self.failed(&p));
        }
        let out = self.tmp.join("out.mp4");
        let back = probe::probe_any(&self.tools, &a(&out)).map_err(|e| Fail::msg(format!("The MP4 cannot be read back: {e}")))?;
        for k in [Kind::Video, Kind::Audio, Kind::Subtitle] {
            let (x, y) = (info.tracks.iter().filter(|t| t.kind == k).count(), back.tracks.iter().filter(|t| t.kind == k).count());
            if x != y {
                return Err(Fail::msg("The MP4 lacks tracks"));
            }
        }
        Ok(out)
    }

    /// The source's own video, when it is one of a WMV that says only when it is decoded (H.264) or lacks some times
    /// (MPEG-4 with B pictures).
    fn untimed_video(&mut self) -> R<Option<usize>> {
        let media = &self.job.media;
        if self.host.is_some() || media.matroska {
            return Ok(None);
        }
        let Some(i) = media.tracks.iter().position(|t| t.keep && t.file.is_none() && t.kind == Kind::Video) else { return Ok(None) };
        let t = &media.tracks[i];
        if !matches!(t.codec.as_str(), "h264" | "mpeg4") || t.mkv_id.is_some() {
            return Ok(None);
        }
        let untimed = self.listed(&self.track_src(t), t.index, None, &["-frames", "64"], None)?.iter().any(|p| p.untimed);
        Ok(untimed.then_some(i))
    }

    /// The job on a temporary MKV of its source, when it trims a WMV whose video cannot be cut by the source's times:
    /// H.264 that says only when it is decoded, or MPEG-4 whose B pictures lack some times. None: the job as it is.
    fn retimed(&mut self) -> R<Option<Job>> {
        let job = self.job;
        let media = &job.media;
        let Some((asked, video)) = job.trim.zip(self.untimed_video()?) else { return Ok(None) };
        let own: Vec<usize> = (0..media.tracks.len()).filter(|&i| media.tracks[i].keep && media.tracks[i].file.is_none()).collect();
        self.find_early()?;
        // not at a constant rate: its times stay unknown
        if media.tracks[video].codec == "h264" && self.timed_h264(video)?.is_none() {
            (self.early, self.outside) = (0.0, 0.0);
            return Ok(None);
        }
        let mp4 = self.o.container == Container::Mp4;
        let groups = self.groups(&own, true, job.keep_chapters && media.chapters > 0, job.keep_attachments && media.attachments > 0 && !mp4)?;
        // the MKV has these times
        let early = std::mem::take(&mut self.early);
        self.shown.clear();
        let main = groups.iter().find(|g| !g.tids.is_empty()).ok_or_else(|| Fail::msg("The remuxed tracks do not match"))?;
        let path = a(&self.tmp.join("source.mkv"));
        match groups.iter().find(|g| !g.attachments.is_empty()) {
            Some(side) => {
                let mut args: Vec<OsString> = ["--gui-mode", "--ui-language", tools::ENGLISH, "-o", "source.mkv", "--track-order"].iter().map(|s| os(s)).collect();
                // or the video goes first
                args.push(os(&(0..own.len()).map(|n| format!("0:{n}")).collect::<Vec<_>>().join(",")));
                args.push(main.path.clone().into_os_string());
                args.extend([os("--no-audio"), os("--no-chapters"), side.path.clone().into_os_string()]);
                let mm = self.tools.mkvmerge.clone();
                let p = self.run_tool("mkvmerge", &mm, &args, Flavor::Mkv, 0.0)?;
                if !matches!(p.code(), Some(0) | Some(1)) {
                    return Err(self.failed(&p));
                }
                let _ = std::fs::remove_file(&main.path);
            }
            None => std::fs::rename(&main.path, &path).map_err(|e| Fail::msg(format!("Cannot rename a temporary file: {e}")))?,
        }
        let made = probe::probe_any(&self.tools, &path).map_err(|e| Fail::msg(format!("Cannot read the remuxed tracks: {e}")))?;
        if made.tracks.len() != own.len() || own.iter().zip(&made.tracks).any(|(&i, m)| media.tracks[i].kind != m.kind) {
            return Err(Fail::msg("The remuxed tracks do not match"));
        }
        let mut new = job.clone();
        for (&i, m) in own.iter().zip(&made.tracks) {
            let t = &mut new.media.tracks[i];
            (t.index, t.mkv_id, t.duration) = (m.index, m.mkv_id, m.duration);
            t.codec.clone_from(&m.codec);
        }
        // the range and what is in other files go by the source's times, which are behind the MKV's by this: less than
        // nothing when all that is left of the source starts late. From 0 it is from the very first picture
        let by = early - made.start;
        self.outside = by;
        let start = if asked.0 > 0.0 { (asked.0 + by).max(0.0) } else { 0.0 };
        new.trim = Some((start, if asked.1 >= media.duration { asked.1.max(made.duration) } else { asked.1 + by }));
        let m = &mut new.media;
        (m.path, m.matroska, m.duration, m.start) = (path, true, made.duration, made.start);
        if !mp4 {
            (m.attachments, m.chapters) = (made.attachments, made.chapters);
        }
        Ok(Some(new))
    }

    // ----- extract -----

    fn extract(&mut self) -> R<Outcome> {
        let (job, o) = (self.job, self.o);
        let media = &job.media;
        let kept: Vec<usize> = (0..media.tracks.len()).filter(|&i| media.tracks[i].keep).collect();
        let want_chapters = job.keep_chapters && media.chapters > 0;
        let want_attach = job.keep_attachments && media.attachments > 0;
        if kept.is_empty() && !want_chapters && !want_attach {
            return Err(Fail::msg("No track selected"));
        }
        self.find_early()?;
        let groups = self.groups(&kept, true, want_chapters, want_attach)?;
        self.check()?;
        let steps: usize =
            groups.iter().map(|g| (!g.tids.is_empty()) as usize + (g.primary && g.chapters) as usize + (g.primary && !g.attachments.is_empty()) as usize).sum();
        if steps == 0 {
            return Err(Fail::msg(if self.notes.is_empty() { "Nothing to extract".to_string() } else { self.notes.join("; ") }));
        }
        self.stages = Stages::new(vec![1.0; steps.max(1)]);
        let stem = {
            let c = files::clean_name(&crate::media::model::stem(&media.path));
            if c.is_empty() {
                "output".to_string()
            } else {
                c
            }
        };
        let tl = self.tools.clone();
        // (temp name, final directory-relative name)
        let mut results: Vec<(String, String)> = Vec::new();
        let mut attach_results: Vec<(String, String)> = Vec::new();
        let mut n = 0;
        for (gi, g) in groups.iter().enumerate() {
            let mut tr_args: Vec<OsString> = vec![os("--ui-language"), os(tools::ENGLISH), os("--gui-mode"), g.path.clone().into_os_string(), os("tracks")];
            let mut pending: Vec<(String, String)> = Vec::new();
            for &(i, tid) in &g.tids {
                let t = &media.tracks[i];
                let ext = encode::extract_ext(&t.codec);
                let tmp_name = format!("t{n}.{ext}");
                n += 1;
                tr_args.push(os(&format!("{tid}:{tmp_name}")));
                let mut tt = t.clone();
                tt.lang = probe::clean_lang(&tt.lang);
                pending.push((tmp_name, encode::extract_name(&stem, &tt)));
            }
            if !g.tids.is_empty() {
                self.begin("Extracting");
                let p = self.run_tool("mkvextract", &tl.mkvextract, &tr_args, Flavor::Mkv, 0.0)?;
                if !matches!(p.code(), Some(0) | Some(1)) {
                    return Err(self.failed(&p));
                }
                for (t, _) in &pending {
                    if !self.tmp.join(t).exists() {
                        return Err(Fail::msg(format!("mkvextract wrote no {t}")));
                    }
                }
                results.extend(pending);
            }
            if g.primary && g.chapters {
                let name = format!("chapters{gi}.xml");
                let args = [os("--ui-language"), os(tools::ENGLISH), os("--gui-mode"), g.path.clone().into_os_string(), os("chapters"), os(&name)];
                self.begin("Extracting");
                let p = self.run_tool("mkvextract", &tl.mkvextract, &args, Flavor::Mkv, 0.0)?;
                if !matches!(p.code(), Some(0) | Some(1)) {
                    return Err(self.failed(&p));
                }
                if !self.tmp.join(&name).exists() {
                    return Err(Fail::msg("mkvextract wrote no chapters"));
                }
                results.push((name, format!("{stem}.chapters.xml")));
            }
            if g.primary && !g.attachments.is_empty() {
                let names = files::attachment_names(&g.attachments.iter().map(|x| (x.id, x.name.clone())).collect::<Vec<_>>());
                let mut args = vec![os("--ui-language"), os(tools::ENGLISH), os("--gui-mode"), g.path.clone().into_os_string(), os("attachments")];
                let mut tmp_names = Vec::new();
                for x in &g.attachments {
                    let t = format!("att{}", x.id);
                    args.push(os(&format!("{}:{t}", x.id)));
                    tmp_names.push(t);
                }
                self.begin("Extracting");
                let p = self.run_tool("mkvextract", &tl.mkvextract, &args, Flavor::Mkv, 0.0)?;
                if !matches!(p.code(), Some(0) | Some(1)) {
                    return Err(self.failed(&p));
                }
                for (t, nm) in tmp_names.into_iter().zip(names) {
                    if self.tmp.join(&t).exists() {
                        attach_results.push((t, nm));
                    }
                }
            }
        }
        self.check()?;
        // everything worked: now the files get their final names, none replaced
        let dir = files::out_folder(job, o);
        for (t, f) in &results {
            let placed = place(&self.tmp.join(t), &dir.join(f)).map_err(|e| Fail::msg(format!("Cannot write {f}: {e}")))?;
            // a VobSub pair keeps one stem
            if t.ends_with(".idx") {
                let sub_from = self.tmp.join(t.replace(".idx", ".sub"));
                if sub_from.exists() {
                    place(&sub_from, &placed.with_extension("sub")).map_err(|e| Fail::msg(format!("Cannot write the .sub file: {e}")))?;
                }
            }
        }
        if !attach_results.is_empty() {
            let adir = dir.join(format!("{stem} attachments"));
            std::fs::create_dir_all(&adir).map_err(|e| Fail::msg(format!("Cannot create {}: {e}", adir.display())))?;
            for (t, f) in &attach_results {
                place(&self.tmp.join(t), &adir.join(f)).map_err(|e| Fail::msg(format!("Cannot write {f}: {e}")))?;
            }
        }
        Ok(Outcome { output: dir, note: self.notes.join("; ") })
    }
}

/// The source video's bytes that the result is capped by and compared with; 0, neither, for a picture a model made
/// bigger than the source's, which needs more.
fn source_bound(bytes: u64, model: bool, out: (u32, u32), source: (u32, u32)) -> u64 {
    let area = |(w, h): (u32, u32)| w as u64 * h as u64;
    if model && area(out) > area(source) { 0 } else { bytes }
}

fn exe_name(p: &Path) -> String {
    p.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_else(|| "tool".into())
}

fn json_str(s: &str) -> String {
    serde_json::Value::String(s.to_string()).to_string()
}

/// Runs one job to the end on the calling thread. `taken`: outputs of earlier jobs of the same run.
/// `report(stage, overall 0..1, speed)` is called every ~60 ms while something runs.
pub fn run_job(
    tools: &Tools,
    job: &Job,
    o: &Options,
    taken: &[PathBuf],
    control: &Control,
    report: &mut dyn FnMut(String, f32, Speed),
) -> State {
    let started = control.now();
    let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| run_inner(tools, job, o, taken, control, report)));
    if matches!(res, Ok(Err(Fail::Memory(_)))) {
        forget_fitted();
        control.set_memory_failed();
    }
    match res {
        Ok(Ok(out)) => State::Done { output: out.output, seconds: control.now().duration_since(started).as_secs() as u32, note: out.note },
        Ok(Err(Fail::Cancelled)) => State::Cancelled,
        Ok(Err(Fail::Msg(m) | Fail::Memory(m))) => State::Failed { error: m },
        Err(_) => State::Failed { error: "Internal error".into() },
    }
}

/// Where the kept part of a trimmed job that copies its video really starts and ends: at key pictures. Runs only
/// what the job does to find it, on the calling thread.
pub fn real_range(tools: &Tools, job: &Job, o: &Options, control: &Control) -> Result<(f64, f64), String> {
    let Some(asked) = job.trim else { return Err("Nothing is trimmed".into()) };
    if !job.media.path.is_file() {
        return Err("Source file not found".into());
    }
    if files::script_format(&job.media.path).is_some() {
        return Err("A script's video cannot be copied: choose a video codec".into());
    }
    let tools = tools.absolute();
    if !tools.ffmpeg.exists() {
        return Err("ffmpeg not found".into());
    }
    let tmp = make_tmp(&std::env::temp_dir()).map_err(|e| format!("Cannot make a temporary folder: {e}"))?;
    let mut report = |_: String, _: f32, _: Speed| {};
    let mut r = Runner { tools, job, chosen: &job.media.path, o, ctl: control, report: &mut report, tmp: tmp.clone(), notes: Vec::new(), stages: Stages::new(vec![1.0]), span: WHOLE, host: None, seen: Default::default(), trt: Vec::new(), processor: false, range: None, pictures: 0, unsure: false, holds: Vec::new(), key: None, burn: None, tone: None, card: None, shown: Vec::new(), early: 0.0, outside: 0.0 };
    let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        // the job makes an MKV of the whole source to find them: too much for each change of the range
        if r.untimed_video()?.is_some_and(|i| job.media.tracks[i].codec == "h264") {
            return Err(Fail::msg("The key pictures of this WMV are only known once it is converted"));
        }
        let video = job.media.tracks.iter().find(|t| t.keep && t.kind == Kind::Video);
        r.find_range(asked, video, None, o.vo().ten_bit)
    }));
    remove_tmp(&tmp);
    match res {
        // pictures an edit list hides are before the file's zero
        Ok(Ok(range)) => Ok((range.start.max(0.0), range.end)),
        Ok(Err(Fail::Cancelled)) => Err("Cancelled".into()),
        Ok(Err(Fail::Msg(m) | Fail::Memory(m))) => Err(m),
        Err(_) => Err("Internal error".into()),
    }
}

fn run_inner(tools: &Tools, job: &Job, o: &Options, taken: &[PathBuf], ctl: &Control, report: &mut dyn FnMut(String, f32, Speed)) -> R<Outcome> {
    if !job.media.path.is_file() {
        return Err(Fail::msg("Source file not found"));
    }
    if ctl.cancelled() {
        return Err(Fail::Cancelled);
    }
    let tools = tools.absolute();
    if !tools.ffmpeg.exists() || !tools.mkvmerge.exists() {
        return Err(Fail::msg("ffmpeg or mkvmerge not found"));
    }
    let script = files::script_format(&job.media.path).is_some();
    let copies_video = o.mode == Mode::Extract || o.video == VideoCodec::Copy;
    if script && copies_video && job.media.tracks.iter().any(|t| t.keep && t.file.is_none() && t.kind == Kind::Video) {
        return Err(Fail::msg("A script's video cannot be copied: choose a video codec"));
    }
    let dir = a(&files::out_folder(job, o));
    std::fs::create_dir_all(&dir).map_err(|e| Fail::msg(format!("Cannot create the output folder: {e}")))?;
    let tmp = make_tmp(&dir).map_err(|e| Fail::msg(format!("Cannot make a temporary folder: {e}")))?;
    // without a marker the folder is not noted, and a dead run's stays
    let marker = mark_tmp(&tmp).ok();
    ctl.set_temp(marker.as_ref().map(|m| Temp { dir: dir.clone(), path: tmp.clone(), token: m.1.clone() }));
    let host = match script.then(|| open_script(&tools, job, &tmp, ctl)).transpose() {
        Ok(h) => h,
        Err(e) => {
            drop(marker);
            remove_tmp(&tmp);
            ctl.set_temp(None);
            return Err(if ctl.cancelled() { Fail::Cancelled } else { e });
        }
    };
    let retimed = std::cell::OnceCell::new();
    let mut r = Runner { tools, job, chosen: &job.media.path, o, ctl, report, tmp: tmp.clone(), notes: Vec::new(), stages: Stages::new(vec![1.0]), span: WHOLE, host, seen: Default::default(), trt: Vec::new(), processor: false, range: None, pictures: 0, unsure: false, holds: Vec::new(), key: None, burn: None, tone: None, card: None, shown: Vec::new(), early: 0.0, outside: 0.0 };
    let res = match o.mode {
        Mode::Convert => r.retimed().and_then(|j| {
            if let Some(j) = j {
                r.job = retimed.get_or_init(|| j);
            }
            r.convert(taken)
        }),
        Mode::Extract => r.extract(),
    };
    drop(marker);
    remove_tmp(&tmp);
    ctl.set_temp(None);
    res
}

/// What reads the script for a job, once it still gives what was listed.
fn open_script(tools: &Tools, job: &Job, tmp: &Path, ctl: &Control) -> R<Host> {
    let host = Host::open(tools, &job.media.path, Some(tmp)).map_err(Fail::Msg)?;
    let now = probe::script_media(&host, ctl).map_err(|e| if host.short() { Fail::Memory(e) } else { Fail::Msg(e) })?;
    let own = |m: &Media| -> Vec<_> {
        let shape = |v: &VideoInfo| (v.width, v.height, v.fps);
        m.tracks.iter().filter(|t| t.file.is_none()).map(|t| (t.index, t.kind, t.video.as_ref().map(shape))).collect()
    };
    if own(&now) != own(&job.media) || (now.duration - job.media.duration).abs() >= 0.001 {
        return Err(Fail::Msg(script::CHANGED.into()));
    }
    Ok(host)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn both_lists_of_ai_words_agree() {
        let line = include_str!("../filters/guard.py").lines().find_map(|l| l.strip_prefix(r#"AI = r"\b("#)).unwrap();
        assert_eq!(line.split_once(r")\b").unwrap().0.split('|').collect::<Vec<_>>(), AI_WORDS);
        assert!(AI_WORDS.iter().all(|w| has_model(&[], Some(format!("core.{w}.Model()").as_bytes()))));
    }

    /// What every argument that differs hangs on: with Keep there is no new rate and no stretch.
    #[test]
    fn keep_changes_nothing() {
        let mut o = Options { video: VideoCodec::X264, rate_to: (60, 1), rate_pitch: true, ..Options::default() };
        for fps in [Some((25, 1)), Some((30000, 1001)), None] {
            let v = VideoInfo { fps, ..Default::default() };
            assert_eq!(new_rate(&o, &v), None);
            assert_eq!(encode::stretch(&o, fps.unwrap_or((25, 1))), None);
        }
        o.rate = Rate::Convert;
        assert_eq!(new_rate(&o, &VideoInfo { fps: Some((25, 1)), ..Default::default() }), Some((60, 1)));
        assert_eq!(new_rate(&o, &VideoInfo { fps: Some((60000, 1000)), ..Default::default() }), None);
    }

    #[test]
    fn a_picture_a_model_made_bigger_is_not_held_to_the_source() {
        let (sd, hd) = ((720, 480), (1440, 960));
        assert_eq!(source_bound(1000, true, hd, sd), 0);
        assert_eq!(source_bound(1000, true, sd, sd), 1000, "resized back");
        assert_eq!(source_bound(1000, false, hd, sd), 1000);
    }

    #[test]
    fn only_filters_that_use_a_card_are_run_again_on_the_processor() {
        let uses = |args: &str, script: Option<&str>| on_card(&args.split_whitespace().map(String::from).collect::<Vec<_>>(), script.map(str::as_bytes));
        for row in ["denoise=nlmeans", "denoise=degrain", "denoise=bm3d", "denoise=dfttest", "aa=eedi3", "aa=nnedi3"] {
            assert!(uses(&format!("gpu=1 {row}"), None), "{row}");
            assert!(!uses(row, None), "{row}");
        }
        assert!(!uses("gpu=1 cpu=dfttest denoise=dfttest", None));
        assert!(uses("gpu=1 cpu=dfttest denoise=degrain", None));
        assert!(uses("vulkan=bm3d,nnedi3 denoise=bm3d", None) && uses("vulkan=nnedi3 aa=nnedi3", None));
        assert!(!uses("vulkan=nnedi3 denoise=bm3d", None) && !uses("vulkan=bm3d,nnedi3 aa=eedi3 denoise=nlmeans", None));
        assert!(uses("vulkan=qtgmc deint=qtgmc", None) && !uses("vulkan=bm3d,nnedi3 deint=qtgmc", None));
        assert!(uses("vulkan=qtgmc deint=qtgmc", Some("clip.set_output()")) && !uses("vulkan=qtgmc deint=ivtc", Some("clip.set_output()")));
        assert!(!uses("gpu=1 deint=qtgmc deblock=20 dehalo=50 sharpen=10 deband=1 grain=5 size=640x360", None));
        assert!(!uses("gpu=1 model=m.onnx model_run=2:0:0", None));
        assert!(uses("gpu=1", Some("if gpu:")) && uses("vulkan=bm3d", Some("x = vulkan")));
        assert!(!uses("", Some("if gpu:")) && !uses("gpu=1", Some("gpus = my_gpu = 1\nclip.set_output()")));
        assert!(!uses("gpu=1 vulkan=bm3d", Some("# gpu, vulkan\r\n  # if gpu:\r\nclip.set_output()")));
        assert!(uses("gpu=1", Some("# Synmux sets: gpu\nif gpu:  # card")));
    }

    #[test]
    fn a_card_rows_own_failure_leaves_tensorrt_in_place() {
        for why in ["Filters: denoise: x", "Filters: anti-aliasing: x"] {
            assert!(!drops_trt(true, true, why), "{why}");
            assert!(drops_trt(true, false, why), "{why}");
        }
        assert!(drops_trt(true, true, "Filters: filters: x") && drops_trt(true, true, "Filters: AI model: x"));
        assert!(!drops_trt(false, false, "Filters: AI model: x"));
    }

    #[test]
    fn hdr_data_is_not_blamed_for_a_models_memory() {
        let data = ["--dhdr10-info".to_string()];
        let failed = |e| Err::<(), Fail>(e);
        assert!(refused_data(&failed(Fail::msg("x")), &data, false));
        assert!(!refused_data(&failed(Fail::Memory("x".into())), &data, false));
        assert!(!refused_data(&failed(Fail::msg("x")), &[], false) && !refused_data(&failed(Fail::msg("x")), &data, true));
    }

    #[test]
    fn progress_is_weighted_monotonic_and_never_one() {
        let mut s = Stages::new(vec![90.0, 3.0, 3.0]);
        s.idx = 0;
        assert_eq!(s.overall(0.0), 0.0);
        let half = s.overall(0.5);
        assert!((half - 45.0 / 96.0).abs() < 1e-5);
        assert!(s.overall(0.2) >= half, "never goes back");
        s.idx = 2;
        let v = s.overall(1.0);
        assert!(v < 1.0 && v > 0.98);
        s.hold = true;
        s.idx = 0;
        assert!(s.overall(1.0) >= v, "a held side step moves nothing");
    }

    #[test]
    fn a_stage_that_starts_over_takes_the_bar_back_to_its_start() {
        let mut s = Stages::new(vec![10.0, 80.0, 10.0]);
        s.idx = 1;
        assert!(s.overall(0.9) > 0.8);
        s.restart();
        assert!((s.overall(0.0) - 0.1).abs() < 1e-5);
        assert!((s.overall(0.5) - 0.5).abs() < 1e-5);
    }
}
