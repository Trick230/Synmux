// The texts the list and the track boxes show, made from the model: no GUI code in here.
use std::path::Path;
use std::time::Instant;

use synmux_core::batch::pairs::{How, Pair, Problem};
use synmux_core::convert::{encode, trim};
use synmux_core::media::model::{AudioCodec, Container, Crop, Deband, Deint, Filters, Job, Kind, Media, Mode, Options, RateMode, Rotate, Row, State, Track, VideoCodec, Volume};

/// What stands between the parts of one line: a wide space, no sign.
pub const GAP: &str = "\u{2003}";

/// 3:12 or 1:03:12.
pub fn clock(seconds: u64) -> String {
    let (h, m, s) = (seconds / 3600, seconds / 60 % 60, seconds % 60);
    if h > 0 {
        format!("{h}:{m:02}:{s:02}")
    } else {
        format!("{m}:{s:02}")
    }
}

/// 0:12:34.568.
pub fn time(seconds: f64) -> String {
    let ms = (seconds * 1000.).round() as u64;
    format!("{}:{:02}:{:02}.{:03}", ms / 3_600_000, ms / 60_000 % 60, ms / 1000 % 60, ms % 1000)
}

/// `83.4`, `1:23` or `0:01:23.456` in seconds; a part that follows a larger unit is under 60.
pub fn parse_time(typed: &str) -> Option<f64> {
    let parts: Vec<&str> = typed.split(':').collect();
    if parts.len() > 3 {
        return None;
    }
    let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    let mut seconds = 0.;
    for (i, &part) in parts.iter().enumerate() {
        let number = if i + 1 < parts.len() { digits(part) } else { part.split_once('.').map_or_else(|| digits(part), |(a, b)| digits(a) && digits(b)) };
        let n: f64 = part.parse().ok().filter(|&n: &f64| number && n.is_finite() && (i == 0 || n < 60.))?;
        seconds = seconds * 60. + n;
    }
    Some(seconds)
}

/// A job's trim from the typed start and end: None with both empty; NaN for a text that cannot be read,
/// which `trim::check` refuses.
pub fn trim_of(typed: &[String; 2], duration: f64) -> Option<(f64, f64)> {
    let [start, end] = typed.each_ref().map(|s| s.trim());
    if start.is_empty() && end.is_empty() {
        return None;
    }
    let at = |s: &str, empty: f64| if s.is_empty() { Some(empty) } else { parse_time(s) };
    Some(at(start, 0.).zip(at(end, duration)).unwrap_or((f64::NAN, f64::NAN)))
}

/// What "Set" puts in the start or end box for picture `frame` of `frames`: an end keeps that picture,
/// and is empty at the last one.
pub fn set_at(frame: u64, frames: u64, fps: f64, end: bool) -> String {
    match end {
        false => time(frame as f64 / fps),
        true if frame + 1 >= frames => String::new(),
        true => time((frame + 1) as f64 / fps),
    }
}

/// The length of the kept part, when a trim applies.
pub fn trimmed(job: &Job, mode: Mode) -> Option<f64> {
    let asked = job.trim.filter(|_| mode == Mode::Convert)?;
    trim::check(asked, job.media.duration).ok().map(|(start, end, _)| end - start)
}

/// How many times as long Change speed makes a job's result.
pub fn stretch(job: &Job, o: &Options) -> f64 {
    let video = job.media.tracks.iter().find(|t| t.keep && t.kind == Kind::Video);
    let fps = video.and_then(|t| t.video.as_ref()).and_then(|v| v.fps);
    fps.and_then(|f| encode::stretch(o, f)).map_or(1.0, |(n, d)| n as f64 / d as f64)
}

/// Why a job's trim cannot run; None: it can, or none applies.
pub fn bad_trim(job: &Job, mode: Mode) -> Option<&'static str> {
    trim::check(job.trim.filter(|_| mode == Mode::Convert)?, job.media.duration).err()
}

/// Where a copied video's kept part really starts and ends; the end is left out when it is the file's.
pub fn cut_at(start: f64, end: f64, duration: f64) -> String {
    let end = if end >= duration - 0.01 { String::new() } else { format!(", ends at {}", time(end)) };
    format!("Starts at {}{end} (key pictures)", time(start))
}

/// A codec's usual name; ffmpeg's own short name in capitals when it has no better one.
fn codec_name(codec: &str) -> String {
    let name = match codec {
        "hevc" => "HEVC",
        "h264" => "H.264",
        "av1" => "AV1",
        "vp9" => "VP9",
        "vc1" => "VC-1",
        "mpeg2video" => "MPEG-2",
        "mpeg4" => "MPEG-4",
        "ac3" => "AC-3",
        "eac3" => "E-AC-3",
        "dts" => "DTS",
        "truehd" => "TrueHD",
        "flac" => "FLAC",
        "opus" => "Opus",
        "vorbis" => "Vorbis",
        "aac" => "AAC",
        "mp3" => "MP3",
        "subrip" => "SRT",
        "ass" => "ASS",
        "ssa" => "SSA",
        "webvtt" => "WebVTT",
        "mov_text" => "TX3G",
        "hdmv_pgs_subtitle" => "PGS",
        "dvd_subtitle" => "VobSub",
        c if c.starts_with("pcm_") => "PCM",
        c => return c.to_uppercase(),
    };
    name.to_string()
}

fn layout(channels: u32) -> String {
    match channels {
        1 => "mono".into(),
        2 => "2.0".into(),
        3 => "2.1".into(),
        6 => "5.1".into(),
        8 => "7.1".into(),
        n => format!("{n}ch"),
    }
}

/// 24000/1001 as 23.976, 25 as 25.
pub fn rate(fps: (u32, u32)) -> String {
    if fps.1 == 0 {
        return String::new();
    }
    let s = format!("{:.3}", fps.0 as f64 / fps.1 as f64);
    s.trim_end_matches('0').trim_end_matches('.').to_string()
}

/// A track's columns: `Audio`, `jpn`, `FLAC 5.1`, `title (forced)`. The language is empty for video.
pub fn track_label(t: &Track) -> Vec<String> {
    let mut parts: Vec<String> = vec![match t.kind {
        Kind::Video => "Video",
        Kind::Audio => "Audio",
        Kind::Subtitle => "Subtitle",
    }
    .to_string()];
    parts.push(if t.kind == Kind::Video { String::new() } else { t.lang.clone() });
    let mut codec = codec_name(&t.codec);
    if t.kind == Kind::Audio && t.channels > 0 {
        codec = format!("{codec} {}", layout(t.channels));
    }
    parts.push(codec);
    if let Some(v) = t.video.as_ref().filter(|v| v.width > 0) {
        parts.push(format!("{}x{}", v.width, v.height));
    }
    if !t.title.is_empty() {
        parts.push(t.title.clone());
    }
    if let Some(last) = parts.last_mut().filter(|_| t.forced) {
        last.push_str(" (forced)");
    }
    parts
}

/// `HEVC 1920x1080 23.976 HDR10`, `2 audio`, `3 subtitles`, `24:01`, with a gap between them.
/// `trimmed`: the kept length, shown instead of the file's. `stretch`: how many times as long the result lasts.
pub fn summary(m: &Media, trimmed: Option<f64>, stretch: f64) -> String {
    let own = || m.tracks.iter().filter(|t| t.file.is_none());
    let mut parts: Vec<String> = vec![];
    if let Some(t) = own().find(|t| t.kind == Kind::Video) {
        let mut v = vec![codec_name(&t.codec)];
        if let Some(i) = &t.video {
            if i.width > 0 {
                v.push(format!("{}x{}", i.width, i.height));
            }
            if i.interlaced {
                v.push("Interlaced".into());
            }
            if let Some(f) = i.fps.map(rate).filter(|f| !f.is_empty()) {
                v.push(f);
            }
            if i.dovi_profile.is_some() {
                v.push("Dolby Vision".into());
            }
            if i.hdr10plus {
                v.push("HDR10+".into());
            } else if i.dovi_profile.is_some() {
            } else if i.color.transfer == Some(16) {
                v.push("HDR10".into());
            } else if i.color.transfer == Some(18) {
                v.push("HLG".into());
            }
        }
        parts.push(v.join(" "));
    }
    let audio = own().filter(|t| t.kind == Kind::Audio).count();
    let subs = own().filter(|t| t.kind == Kind::Subtitle).count();
    if audio > 0 {
        parts.push(format!("{audio} audio"));
    }
    if subs > 0 {
        parts.push(format!("{subs} subtitle{}", if subs == 1 { "" } else { "s" }));
    }
    match trimmed {
        Some(length) => parts.push(format!("{} trimmed", clock((length * stretch) as u64))),
        None if m.duration > 0. => parts.push(clock((m.duration * stretch) as u64)),
        None => {}
    }
    parts.join(GAP)
}

/// Rounded down, so that nothing says 100% before it is done.
pub fn percent(done: f32) -> String {
    format!("{:.0}%", (done.clamp(0., 1.) * 100.).floor())
}

/// What the right side of a row says: nothing while waiting.
pub fn status(state: &State) -> String {
    match state {
        State::Waiting => String::new(),
        State::Running { stage, progress, fps, left, .. } => {
            let mut s = format!("{stage} {}", percent(*progress));
            if *fps >= 1. {
                s.push_str(&format!("{GAP}{:.0} fps", fps));
            }
            s.push_str(GAP);
            match left {
                Some(left) => s.push_str(&format!("{} left", clock(left.round() as u64))),
                None => s.push_str("estimating time left"),
            }
            s
        }
        State::Done { seconds, note, .. } => {
            let mut s = format!("Done{GAP}{}", clock(*seconds as u64));
            if !note.is_empty() {
                s.push_str(GAP);
                s.push_str(note);
            }
            s
        }
        State::Failed { error } => format!("Failed: {}", error.lines().next().unwrap_or("").trim()),
        State::Cancelled => "Cancelled".into(),
    }
}

/// What the right side of the running row says while the run is paused.
pub fn paused(progress: f32) -> String {
    format!("Paused{GAP}{}", percent(progress))
}

/// What a source weighs in the run's total time: its length times its picture's size; 0: not known, or
/// no video is kept, which this measure says nothing about.
pub fn cost(job: Option<&Job>, mode: Mode) -> f64 {
    let Some(job) = job else { return 0. };
    let m = &job.media;
    let video = m.tracks.iter().find(|t| t.keep && t.kind == Kind::Video).and_then(|t| t.video.as_ref());
    trimmed(job, mode).unwrap_or(m.duration) * video.map_or(0., |v| v.width as f64 * v.height as f64)
}

/// Seconds until the whole run ends, from each of its sources' state, cost and kind: a waiting one is
/// taken to go as fast as those of its kind done and running. None: no source waits, or too little is known.
/// `now`: the run's clock, which the running source's start was taken from.
pub fn total_left<K: PartialEq>(run: &[(&State, f64, K)], now: Instant) -> Option<u64> {
    let mut known: Vec<(&K, f64, f64)> = vec![]; // kind, seconds, cost
    let (mut waiting, mut running) = (vec![], None);
    for (state, cost, kind) in run {
        let cost = *cost;
        if matches!(state, State::Failed { .. } | State::Cancelled) {
            continue;
        }
        if cost <= 0. {
            return None;
        }
        let took = match state {
            State::Waiting => {
                waiting.push((kind, cost));
                None
            }
            State::Done { seconds, .. } => Some(*seconds as f64),
            State::Running { left, started, .. } => {
                let elapsed = now.duration_since(*started).as_secs_f64();
                running = Some((elapsed, *left, cost, kind));
                left.map(|left| elapsed + left as f64)
            }
            State::Failed { .. } | State::Cancelled => None,
        };
        if let Some(took) = took {
            match known.iter_mut().find(|k| k.0 == kind) {
                Some(k) => (k.1, k.2) = (k.1 + took, k.2 + cost),
                None => known.push((kind, took, cost)),
            }
        }
    }
    if waiting.is_empty() {
        return None;
    }
    let rate = |kind: &K| known.iter().find(|k| k.0 == kind && k.1 > 0.).map(|k| k.1 / k.2);
    let mut total = match running {
        Some((_, Some(left), _, _)) => left as f64,
        Some((elapsed, None, cost, kind)) => (cost * rate(kind)? - elapsed).max(0.),
        None => 0.,
    };
    for (kind, cost) in waiting {
        total += rate(kind)? * cost;
    }
    Some(total.round() as u64)
}

/// The line of a page whose changes go to several sources; `other` of them use another video codec.
pub fn selected_note(selected: usize, other: usize) -> String {
    let mut s = format!("{selected} sources selected: a change goes to all of them");
    if other > 0 {
        s.push_str(&format!(", {other} use{} another video codec", if other == 1 { "s" } else { "" }));
    }
    s
}

/// The same on the Tracks tab.
pub fn selected_files_note(selected: usize) -> String {
    format!("Changes go to the {selected} selected files. Trim, adding or removing a track, and a chapters file, only to this one.")
}

pub const ONE_CHAPTERS_FILE: &str = "Drop one chapters file at a time";

/// The start of a chapters file, in the simple or the XML form.
pub fn is_chapters(head: &[u8]) -> bool {
    [&b"CHAPTER01="[..], b"<Chapters"].iter().any(|mark| head.windows(mark.len()).any(|w| w == *mark))
}

pub const NO_MP4_ATTACHMENTS: &str = "MP4 cannot hold attachments: they are left out";

/// Said after a track's columns when its default flag is not what its file says.
pub fn default_mark(job: &Job, i: usize) -> &'static str {
    match (job.edits.was.get(&i), job.media.tracks.get(i)) {
        (Some(was), Some(t)) if was.1 != t.default => {
            if t.default { " (default)" } else { " (not default)" }
        }
        _ => "",
    }
}

/// What a file dropped on the Tracks tab is.
#[derive(Debug, PartialEq)]
pub enum Dropped {
    Attach,
    Chapters,
    Other,
}

pub fn dropped_on_tracks(path: &Path) -> Dropped {
    match path.extension().and_then(|e| e.to_str()).map(str::to_ascii_lowercase).as_deref() {
        Some("ttf" | "otf" | "ttc") => Dropped::Attach,
        Some("xml" | "txt") => Dropped::Chapters,
        _ => Dropped::Other,
    }
}

/// The filters in use, in the rows' order. A script takes the place of those from denoise on.
pub fn in_use(f: &Filters) -> Vec<&'static str> {
    let rows = f.script.is_none();
    let before = [
        (f.crop != Crop::Off, "Crop"),
        (f.rotate != Rotate::Off, "Rotate"),
        (f.deint != Deint::Off, "Deinterlace"),
        (f.deblock, "Deblock"),
    ];
    let after = [
        (rows && f.grade.on, "Color"),
        (rows && f.deband != Deband::Off, "Deband"),
        (rows && f.grain, "Grain"),
        (!rows, "Script"),
        (f.sdr, "HDR to SDR"),
    ];
    let on = |(on, name): (bool, &'static str)| on.then_some(name);
    before.into_iter().filter_map(on).chain(f.rows().into_iter().map(Row::label)).chain(after.into_iter().filter_map(on)).collect()
}

/// What is set behind the closed "Advanced" line. `used`: the codecs some audio is re-encoded to.
pub fn more_set(o: &Options, used: &[AudioCodec]) -> Vec<String> {
    let mut set = Vec::new();
    if o.video != VideoCodec::Copy {
        let vo = o.vo();
        let presets = o.video.preset_labels();
        set.push(o.content.label().to_string());
        set.extend(presets.get(vo.preset.min(presets.len().saturating_sub(1))).cloned());
        if vo.ten_bit {
            set.push("10-bit".to_string());
        }
        if !vo.extra.trim().is_empty() {
            set.push("extra arguments".to_string());
        }
    }
    if !used.is_empty() {
        if o.stereo {
            set.push("Stereo".to_string());
        }
        if o.volume != Volume::Original {
            set.push(o.volume.label());
        }
        let extra = |c: &AudioCodec| match c {
            AudioCodec::Opus => !o.opus_extra.trim().is_empty(),
            AudioCodec::Aac => !o.qaac_extra.trim().is_empty(),
            AudioCodec::Copy | AudioCodec::Flac => false,
        };
        if used.iter().any(extra) {
            set.push("extra audio arguments".to_string());
        }
    }
    set
}

/// What the watch row says after the folder; all empty while a source is converted.
pub fn watching(converting: bool, unreadable: bool, copying: usize, done: usize, note: Option<&str>, notes: usize) -> (String, String) {
    if converting {
        return Default::default();
    }
    let mut state = match (unreadable, copying) {
        (true, _) => "- cannot be read, trying again".to_string(),
        (false, 0) => "- waiting for new videos".to_string(),
        (false, n) => format!("- {n} still being copied"),
    };
    if done > 0 {
        state.push_str(&format!("{GAP}{done} already done"));
    }
    let note = match note {
        Some(n) if notes > 1 => format!("{n} and {} more", notes - 1),
        Some(n) => n.to_string(),
        None => String::new(),
    };
    (state, note)
}

/// The footer's line when there are sources and nothing else to say: what Start would do.
pub fn ready(files: usize, o: &Options, own_audio: bool, burned: bool) -> String {
    let count = |n: usize, what: &str| format!("{n} {what}{}", if n == 1 { "" } else { "s" });
    let files = count(files, "file");
    if o.mode == Mode::Extract {
        return format!("{files}{GAP}Extracts the chosen tracks");
    }
    if o.video == VideoCodec::Copy && o.audio == AudioCodec::Copy && !own_audio {
        return format!("{files}{GAP}Copies the tracks without re-encoding");
    }
    let container = if o.container == Container::Mp4 { "MP4" } else { "MKV" };
    let mut s = format!("{files}{GAP}{}, {}, {container}", o.video.label(), o.audio.label());
    let filters = in_use(&o.filters).len();
    if filters > 0 && o.video != VideoCodec::Copy {
        s.push_str(&format!("{GAP}{}", count(filters, "filter")));
    }
    if own_audio && o.audio == AudioCodec::Copy {
        s.push_str(GAP);
        s.push_str("some audio re-encoded");
    }
    if burned && o.video != VideoCodec::Copy {
        s.push_str(GAP);
        s.push_str("subtitles burned in");
    }
    s
}

/// What a row's second line ends with: what the job will do with the source.
pub fn job_summary(job: &Job, o: &Options) -> String {
    if o.mode == Mode::Extract {
        return "Extract".into();
    }
    let kept = |kind| job.media.tracks.iter().filter(move |t| t.keep && t.kind == kind);
    let mut parts: Vec<String> = vec![];
    if kept(Kind::Video).next().is_none() {
        // nothing is said of a video that is not there
    } else if o.video == VideoCodec::Copy {
        parts.push("Copy video".into());
    } else {
        parts.push(o.video.label().into());
        let crf = matches!(o.video, VideoCodec::X264 | VideoCodec::X265 | VideoCodec::SvtAv1);
        parts.push(match o.auto_quality {
            true => "Auto quality".into(),
            false => format!("{} {}", if crf { "CRF" } else { "quality" }, o.vo().quality),
        });
        match in_use(&o.filters).len() {
            0 => {}
            1 => parts.push("1 filter".into()),
            n => parts.push(format!("{n} filters")),
        }
    }
    let mut picks = kept(Kind::Audio).map(|t| o.audio_for(t));
    if let Some(first) = picks.next() {
        let copied = |codec| codec == AudioCodec::Copy;
        let (mut same, mut encoded) = (true, !copied(first.codec));
        for p in picks {
            same &= p == first;
            encoded |= !copied(p.codec);
        }
        match first.codec {
            _ if !encoded => {}
            _ if !same => parts.push("some audio re-encoded".into()),
            AudioCodec::Aac if first.rate == Some(RateMode::Vbr) => parts.push(format!("AAC V{}", first.number)),
            AudioCodec::Aac => parts.push(format!("AAC {}", first.number)),
            AudioCodec::Opus => parts.push(format!("Opus {}", first.number)),
            AudioCodec::Copy | AudioCodec::Flac => parts.push(first.codec.label().into()),
        }
    }
    parts.join(", ")
}

/// The footer's line for the listed sources, by their options: what Start would do when it would do the same
/// with all of them, else only how many there are.
pub fn ready_all(rows: &[&Options], own_audio: bool, burned: bool) -> String {
    let files = rows.len();
    let mut said = rows.iter().map(|o| ready(files, o, own_audio, burned));
    match said.next() {
        Some(first) if said.all(|s| s == first) => first,
        _ => format!("{files} file{}", if files == 1 { "" } else { "s" }),
    }
}

/// What a job has from files beside its video: "+1 audio +1 subtitle".
pub fn extras(job: &Job) -> String {
    let parts = [(Kind::Audio, "audio"), (Kind::Subtitle, "subtitle")].iter().filter_map(|&(kind, name)| {
        let n = job.media.tracks.iter().filter(|t| t.file.is_some() && t.kind == kind).count();
        (n > 0).then(|| format!("+{n} {name}"))
    });
    parts.collect::<Vec<_>>().join(" ")
}

/// Why a row is to be checked, each reason once; empty when it is not.
pub fn problems(found: &[Problem]) -> String {
    let mut parts: Vec<String> = vec![];
    for p in found {
        let said = match p {
            Problem::Unsure(How::Only) => "only video?".to_string(),
            Problem::Unsure(How::Order) => "paired in order".to_string(),
            Problem::Unsure(_) => "names differ".to_string(),
            Problem::Length(d) => format!("{} {}", clock(d.abs().round() as u64), if *d > 0. { "longer" } else { "shorter" }),
            Problem::Missing(kind, lang) => format!("missing {} ({lang})", if *kind == Kind::Audio { "audio" } else { "subtitle" }),
        };
        if !parts.contains(&said) {
            parts.push(said);
        }
    }
    parts.join(", ")
}

/// How a row's outside files got there, each way once; for a row with nothing to check.
pub fn matched(pairs: &[Pair]) -> String {
    let mut parts: Vec<&str> = vec![];
    for p in pairs {
        let said = match p.how {
            How::Name => "same name",
            How::Episode => "same episode",
            How::Only => "only video",
            How::Hand | How::Doubtful | How::Order => "by hand",
        };
        if !parts.contains(&said) {
            parts.push(said);
        }
    }
    parts.join(", ")
}

/// "1 file", "3 files".
pub fn count_files(n: usize) -> String {
    format!("{n} file{}", if n == 1 { "" } else { "s" })
}

/// "50 files, 1 not used"; a part that counts none is left out.
pub fn list_note(files: usize, unused: usize) -> String {
    let mut parts = vec![];
    if files > 0 {
        parts.push(count_files(files));
    }
    if unused > 0 {
        parts.push(format!("{unused} not used"));
    }
    parts.join(", ")
}

/// What all the rows of a group say, for its header to say it once; each is (not read yet, a warning, what it says).
/// None: they differ, one is still to be read, or there is only one. Warnings are left out: their rows keep them.
pub fn common_info<'a>(rows: &[(bool, bool, &'a str)]) -> Option<&'a str> {
    if rows.len() < 2 || rows.iter().any(|r| r.0) {
        return None;
    }
    let mut said = rows.iter().filter(|r| !r.1).map(|r| r.2);
    let first = said.next().filter(|s| !s.is_empty())?;
    said.all(|s| s == first).then_some(first)
}

/// What a Start pressed while files were still read does once they are.
#[derive(Debug, PartialEq)]
pub enum Deferred {
    Start,
    Check(usize), // that many files are to be checked first
    Nothing,      // nothing to run
    Again,        // the user is elsewhere: to be pressed again
    Drop,
}

/// `held`: something else runs by then, such as a join; `away`: a dialog, the settings or a profile question is
/// open; `todo`: the sources a Start would run.
pub fn deferred_start(held: bool, away: bool, to_check: usize, can_start: bool, todo: usize) -> Deferred {
    match () {
        _ if held => Deferred::Drop,
        _ if away => Deferred::Again,
        _ if to_check > 0 => Deferred::Check(to_check),
        _ if can_start => Deferred::Start,
        _ if todo == 0 => Deferred::Nothing,
        _ => Deferred::Drop,
    }
}

/// What stands beside the closed "Trim" line.
pub fn trim_note(job: &Job) -> String {
    let at = |s: f64| time(s).split('.').next().unwrap_or_default().to_string();
    match job.trim.and_then(|t| trim::check(t, job.media.duration).ok()) {
        Some((start, end, _)) => format!("{} to {}", at(start), at(end)),
        None => "Whole file".into(),
    }
}

/// The row a key moves `row` past: the one above or below it among those in use.
pub fn neighbour(rows: &[Row], row: Row, up: bool) -> Option<Row> {
    let at = rows.iter().position(|r| *r == row)?;
    rows.get(if up { at.checked_sub(1)? } else { at + 1 }).copied()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use std::time::{Duration, Instant};
    use synmux_core::media::model::{Color, Denoise, VideoInfo};

    #[test]
    fn what_the_list_says_of_extra_files() {
        let mut media = Media { path: "a.mkv".into(), matroska: true, duration: 1., start: 0., tracks: vec![], attachments: 0, chapters: 0 };
        media.tracks = vec![track(Kind::Audio, "aac", "jpn"), track(Kind::Audio, "aac", "eng"), track(Kind::Subtitle, "ass", "por")];
        media.tracks[1].file = Some("b.aac".into());
        media.tracks[2].file = Some("a.ass".into());
        assert_eq!(extras(&Job { media, keep_chapters: true, keep_attachments: true, trim: None, edits: Default::default() }), "+1 audio +1 subtitle");

        let found = [
            Problem::Unsure(How::Only),
            Problem::Unsure(How::Only),
            Problem::Unsure(How::Order),
            Problem::Unsure(How::Doubtful),
            Problem::Length(190.2),
            Problem::Length(-31.),
            Problem::Missing(Kind::Subtitle, "por".into()),
        ];
        assert_eq!(problems(&found), "only video?, paired in order, names differ, 3:10 longer, 0:31 shorter, missing subtitle (por)");
        assert_eq!(problems(&[]), "");

        assert_eq!(list_note(50, 1), "50 files, 1 not used");
        assert_eq!(list_note(1, 0), "1 file");
        assert_eq!(list_note(0, 3), "3 not used");
    }

    #[test]
    fn a_header_says_what_all_its_rows_say() {
        let (a, b) = ((false, false, "+1 audio"), (false, false, "+2 audio"));
        let warn = (false, true, "names differ");
        assert_eq!(common_info(&[a, a, warn]), Some("+1 audio"));
        assert_eq!(common_info(&[a, b]), None);
        assert_eq!(common_info(&[a]), None);
        assert_eq!(common_info(&[a, a, (true, false, "Reading...")]), None);
        assert_eq!(common_info(&[(false, false, ""), (false, false, "")]), None);
        assert_eq!(common_info(&[warn, warn]), None);
    }

    #[test]
    fn a_start_pressed_while_reading() {
        assert_eq!(deferred_start(false, false, 0, true, 2), Deferred::Start);
        assert_eq!(deferred_start(false, false, 3, true, 2), Deferred::Check(3));
        assert_eq!(deferred_start(false, false, 0, false, 0), Deferred::Nothing);
        // a bad trim and the like say so themselves
        assert_eq!(deferred_start(false, false, 0, false, 2), Deferred::Drop);
        assert_eq!(deferred_start(true, false, 3, true, 2), Deferred::Drop);
        assert_eq!(deferred_start(false, true, 3, true, 2), Deferred::Again);
        // what runs already stays silent, wherever the user is
        assert_eq!(deferred_start(true, true, 0, true, 2), Deferred::Drop);
    }

    #[test]
    fn the_closed_trim_line() {
        let media = Media { path: "a.mkv".into(), matroska: true, duration: 60., start: 0., tracks: vec![], attachments: 0, chapters: 0 };
        let mut job = Job { media, keep_chapters: true, keep_attachments: true, trim: None, edits: Default::default() };
        assert_eq!(trim_note(&job), "Whole file");
        job.trim = trim_of(&["5".into(), "20".into()], 60.);
        assert_eq!(trim_note(&job), "0:00:05 to 0:00:20");
    }

    fn track(kind: Kind, codec: &str, lang: &str) -> Track {
        Track {
            kind,
            index: 0,
            mkv_id: None,
            file: None,
            codec: codec.into(),
            lang: lang.into(),
            title: String::new(),
            channels: 0,
            hz: 0,
            bits16: false,
            default: false,
            forced: false,
            video: None,
            duration: 0.0,
            keep: true,
            audio: None,
            burn: false,
        }
    }

    #[test]
    fn dropped_files_and_default_marks() {
        let said = ["a.TTF", "c.xml", "c.txt", "a.srt", "folder"].map(|p| dropped_on_tracks(Path::new(p)));
        assert_eq!(said, [Dropped::Attach, Dropped::Chapters, Dropped::Chapters, Dropped::Other, Dropped::Other]);
        assert!(is_chapters(b"CHAPTER01=00:00:00.000") && is_chapters(b"<?xml?>\n<Chapters>") && !is_chapters(b"notes"));
        let tracks = vec![track(Kind::Audio, "aac", "jpn"), track(Kind::Audio, "aac", "eng")];
        let media = Media { path: "a.mkv".into(), matroska: true, duration: 3., start: 0., tracks, attachments: 0, chapters: 0 };
        let mut job = Job { media, keep_chapters: true, keep_attachments: true, trim: None, edits: Default::default() };
        assert_eq!(default_mark(&job, 0), "");
        job.set_default(0, true);
        assert_eq!((default_mark(&job, 0), default_mark(&job, 1)), (" (default)", ""));
    }

    #[test]
    fn clocks() {
        assert_eq!(clock(0), "0:00");
        assert_eq!(clock(310), "5:10");
        assert_eq!(clock(1441), "24:01");
        assert_eq!(clock(3792), "1:03:12");
    }

    #[test]
    fn frame_rates() {
        assert_eq!(rate((24000, 1001)), "23.976");
        assert_eq!(rate((25, 1)), "25");
        assert_eq!(rate((30000, 1001)), "29.97");
        assert_eq!(rate((1, 0)), "");
    }

    #[test]
    fn labels() {
        let mut a = track(Kind::Audio, "flac", "jpn");
        a.channels = 6;
        a.title = "Commentary".into();
        assert_eq!(track_label(&a), ["Audio", "jpn", "FLAC 5.1", "Commentary"]);
        let mut s = track(Kind::Subtitle, "ass", "eng");
        s.forced = true;
        assert_eq!(track_label(&s), ["Subtitle", "eng", "ASS (forced)"]);
        let mut v = track(Kind::Video, "hevc", "und");
        v.video = Some(VideoInfo { width: 1920, height: 1080, ..VideoInfo::default() });
        assert_eq!(track_label(&v), ["Video", "", "HEVC", "1920x1080"]);
        assert_eq!(track_label(&track(Kind::Subtitle, "xsub", "und")), ["Subtitle", "und", "XSUB"]);
    }

    #[test]
    fn summaries() {
        let mut v = track(Kind::Video, "hevc", "und");
        v.video = Some(VideoInfo {
            width: 1920,
            height: 1080,
            fps: Some((24000, 1001)),
            color: Color { transfer: Some(16), ..Color::default() },
            ..VideoInfo::default()
        });
        let mut ext = track(Kind::Subtitle, "subrip", "eng");
        ext.file = Some(PathBuf::from("x.srt"));
        let tracks = vec![
            v,
            track(Kind::Audio, "aac", "jpn"),
            track(Kind::Audio, "aac", "eng"),
            track(Kind::Subtitle, "ass", "eng"),
            ext,
        ];
        let mut m = Media { path: PathBuf::from("a.mkv"), matroska: true, duration: 1441.2, start: 0., tracks, attachments: 0, chapters: 0 };
        assert_eq!(summary(&m, Some(70.07), 1.0), "HEVC 1920x1080 23.976 HDR10\u{2003}2 audio\u{2003}1 subtitle\u{2003}1:10 trimmed");
        assert_eq!(summary(&m, None, 1.0), "HEVC 1920x1080 23.976 HDR10\u{2003}2 audio\u{2003}1 subtitle\u{2003}24:01");
        m.tracks[0].video.as_mut().unwrap().interlaced = true;
        assert!(summary(&m, None, 1.0).starts_with("HEVC 1920x1080 Interlaced 23.976 HDR10\u{2003}"));
    }

    #[test]
    fn a_script_takes_the_place_of_the_filters_from_denoise_on() {
        let mut f = Filters::default();
        assert!(in_use(&f).is_empty());
        f.deint = Deint::Bwdif;
        f.denoise = Denoise::Dfttest;
        f.grain = true;
        assert_eq!(in_use(&f), ["Deinterlace", "Denoise", "Grain"]);
        f.model = Some(PathBuf::from("a.onnx"));
        f.height = 1080;
        assert_eq!(in_use(&f), ["Deinterlace", "Denoise", "AI model", "Resize", "Grain"]);
        f.script = Some(PathBuf::from("a.vpy"));
        assert_eq!(in_use(&f), ["Deinterlace", "Script"]);
        f.sdr = true;
        assert_eq!(in_use(&f), ["Deinterlace", "Script", "HDR to SDR"]);
        f.script = None;
        assert_eq!(in_use(&f), ["Deinterlace", "Denoise", "AI model", "Resize", "Grain", "HDR to SDR"]);
        assert!(!Filters { sdr: true, ..Filters::default() }.needs_engine());
        f.move_row(Row::Resize, Row::Denoise);
        assert_eq!(in_use(&f), ["Deinterlace", "Resize", "Denoise", "AI model", "Grain", "HDR to SDR"]);
    }

    #[test]
    fn a_key_moves_a_row_past_the_next_one_in_use() {
        let rows = [Row::Denoise, Row::Model, Row::Sharpen];
        assert_eq!(neighbour(&rows, Row::Model, true), Some(Row::Denoise));
        assert_eq!(neighbour(&rows, Row::Model, false), Some(Row::Sharpen));
        assert_eq!(neighbour(&rows, Row::Denoise, true), None);
        assert_eq!(neighbour(&rows, Row::Sharpen, false), None);
        assert_eq!(neighbour(&rows, Row::Resize, true), None);
    }

    #[test]
    fn the_footer_says_what_start_would_do() {
        let mut o = Options::default();
        o.filters.grain = true;
        assert_eq!(ready(1, &o, false, false), "1 file\u{2003}Copies the tracks without re-encoding");
        assert_eq!(ready(2, &o, true, false), "2 files\u{2003}Copy, Copy, MKV\u{2003}some audio re-encoded");
        o.video = VideoCodec::X265;
        o.container = Container::Mp4;
        assert_eq!(ready(2, &o, false, false), "2 files\u{2003}HEVC (x265), Copy, MP4\u{2003}1 filter");
        o.filters.dehalo = true;
        assert_eq!(ready(1, &o, false, false), "1 file\u{2003}HEVC (x265), Copy, MP4\u{2003}2 filters");
        assert_eq!(ready(1, &o, false, true), "1 file\u{2003}HEVC (x265), Copy, MP4\u{2003}2 filters\u{2003}subtitles burned in");
        o.video = VideoCodec::Copy;
        assert_eq!(ready(1, &o, false, true), "1 file\u{2003}Copies the tracks without re-encoding");
        o.mode = Mode::Extract;
        assert_eq!(ready(3, &o, false, true), "3 files\u{2003}Extracts the chosen tracks");
    }

    #[test]
    fn what_a_row_says_the_job_will_do() {
        let tracks = vec![track(Kind::Video, "h264", "und"), track(Kind::Audio, "flac", "jpn")];
        let media = Media { path: PathBuf::from("a.mkv"), matroska: true, duration: 3., start: 0., tracks, attachments: 0, chapters: 0 };
        let mut job = Job { media, keep_chapters: true, keep_attachments: true, trim: None, edits: Default::default() };
        let mut o = Options { video: VideoCodec::Copy, ..Options::default() };
        assert_eq!(job_summary(&job, &o), "Copy video");
        let copy = o.clone();
        assert_eq!(ready_all(&[&copy, &o], false, false), "2 files\u{2003}Copies the tracks without re-encoding");
        o.video = VideoCodec::X265;
        o.vo_mut().quality = 18;
        o.filters.grain = true;
        o.audio = AudioCodec::Opus;
        assert_eq!(job_summary(&job, &o), "HEVC (x265), CRF 18, 1 filter, Opus 160");
        assert_eq!(ready_all(&[&copy, &o], false, false), "2 files");
        o.mode = Mode::Extract;
        assert_eq!(job_summary(&job, &o), "Extract");
        o.mode = Mode::Convert;
        job.media.tracks.iter_mut().filter(|t| t.kind == Kind::Video).for_each(|t| t.keep = false);
        assert_eq!(job_summary(&job, &o), "Opus 160");
    }

    #[test]
    fn what_is_set_behind_more_options() {
        let mut o = Options { video: VideoCodec::X265, opus_extra: "--framesize 40".into(), ..Options::default() };
        assert_eq!(more_set(&o, &[]), ["Anime", "slower", "10-bit"]);
        o.video = VideoCodec::Copy;
        o.stereo = true;
        o.volume = Volume::Gain(3);
        assert!(more_set(&o, &[]).is_empty());
        assert_eq!(more_set(&o, &[AudioCodec::Aac]), ["Stereo", "+3 dB"]);
        o.volume = Volume::Normalize;
        assert_eq!(more_set(&o, &[AudioCodec::Aac, AudioCodec::Opus]), ["Stereo", "Normalize", "extra audio arguments"]);
    }

    #[test]
    fn statuses() {
        assert_eq!(percent(0.996), "99%");
        assert_eq!(percent(1.), "100%");
        assert_eq!(status(&State::Waiting), "");
        assert_eq!(status(&State::Cancelled), "Cancelled");
        assert_eq!(status(&State::Failed { error: "boom\nmore".into() }), "Failed: boom");
        let done = State::Done { output: PathBuf::new(), seconds: 310, note: "no chapters".into() };
        assert_eq!(status(&done), "Done\u{2003}5:10\u{2003}no chapters");
        let running = |left| State::Running { stage: "Video".into(), progress: 0.5, fps: 24., left, started: Instant::now() };
        assert_eq!(status(&running(Some(64.6))), "Video 50%\u{2003}24 fps\u{2003}1:05 left");
        assert_eq!(status(&running(None)), "Video 50%\u{2003}24 fps\u{2003}estimating time left");
    }

    #[test]
    fn what_the_watch_row_says() {
        let said = |unreadable, copying, done| watching(false, unreadable, copying, done, None, 0).0;
        assert_eq!(said(false, 0, 0), "- waiting for new videos");
        assert_eq!(said(false, 1, 2), "- 1 still being copied\u{2003}2 already done");
        assert_eq!(said(true, 1, 0), "- cannot be read, trying again");
        assert_eq!(watching(false, false, 0, 0, Some("b is left out"), 1).1, "b is left out");
        assert_eq!(watching(false, false, 0, 0, Some("c is left out"), 3).1, "c is left out and 2 more");
        assert_eq!(watching(true, false, 1, 2, Some("b is left out"), 1), (String::new(), String::new()));
    }

    #[test]
    fn the_total_time_left() {
        let started = Instant::now() - Duration::from_secs(20);
        let running = |left| State::Running { stage: "Video".into(), progress: 0.2, fps: 24., left, started };
        let done = State::Done { output: PathBuf::new(), seconds: 50, note: String::new() };
        let waiting = State::Waiting;
        let now = Instant::now();
        // 100 s for a cost of 10, then 10 s for each of cost
        assert_eq!(total_left(&[(&running(Some(80.)), 10., 1), (&waiting, 5., 1), (&waiting, 20., 1)], now), Some(330));
        assert_eq!(total_left(&[(&done, 5., 1), (&running(None), 10., 1), (&waiting, 20., 1)], now), Some(280));
        assert_eq!(total_left(&[(&done, 5., 1), (&State::Cancelled, 0., 2), (&waiting, 20., 1)], now), Some(200));
        // no speed yet, a source still being read, nothing waiting
        assert_eq!(total_left(&[(&running(None), 10., 1), (&waiting, 5., 1)], now), None);
        assert_eq!(total_left(&[(&done, 5., 1), (&waiting, cost(None, Mode::Convert), 1)], now), None);
        assert_eq!(total_left(&[(&running(Some(80.)), 10., 1)], now), None);
        // only those of a kind say how long one of it takes
        assert_eq!(total_left(&[(&done, 5., 1), (&waiting, 20., 2)], now), None);
        assert_eq!(total_left(&[(&done, 5., 1), (&done, 50., 2), (&waiting, 20., 2)], now), Some(20));
        let mut v = track(Kind::Video, "hevc", "und");
        v.video = Some(VideoInfo { width: 20, height: 10, ..VideoInfo::default() });
        let media = Media { path: PathBuf::new(), matroska: true, duration: 3., start: 0., tracks: vec![v], attachments: 0, chapters: 0 };
        let mut job = Job { media, keep_chapters: true, keep_attachments: true, trim: None, edits: Default::default() };
        assert_eq!(cost(Some(&job), Mode::Convert), 600.);
        job.trim = Some((1., 2.5));
        assert_eq!((cost(Some(&job), Mode::Convert), cost(Some(&job), Mode::Extract)), (300., 600.));
        job.media.tracks[0].keep = false;
        assert_eq!(cost(Some(&job), Mode::Convert), 0.);
    }

    #[test]
    fn the_time_has_milliseconds() {
        assert_eq!(time(0.), "0:00:00.000");
        assert_eq!(time(754.5678), "0:12:34.568");
        assert_eq!(time(3600.), "1:00:00.000");
    }

    #[test]
    fn typed_times() {
        for (typed, seconds) in [("83.4", 83.4), ("0", 0.), ("1:23", 83.), ("90:00", 5400.), ("0:01:23.456", 83.456)] {
            assert_eq!(parse_time(typed), Some(seconds), "{typed}");
        }
        for typed in ["", "1:60", "1:60:00", "1:2:3:4", "-1", "+1", "1e3", "inf", "nan", ".5", "5.", "1.5:00", "1:", "a"] {
            assert_eq!(parse_time(typed), None, "{typed}");
        }
        let of = |a: &str, b: &str| trim_of(&[a.into(), b.into()], 100.);
        assert_eq!(of("", " "), None);
        assert_eq!(of("", "1:00"), Some((0., 60.)));
        assert_eq!(of(" 5 ", ""), Some((5., 100.)));
        assert!(of("x", "9").is_some_and(|t| trim::check(t, 100.).is_err()));
    }

    /// "Set start" on picture N and "Set end" on picture M give N first and M last, in spite of the milliseconds.
    #[test]
    fn set_start_and_end_keep_their_pictures() {
        for fps in [(24000, 1001), (25, 1), (30000, 1001), (60000, 1001), (60, 1)] {
            let rate = fps.0 as f64 / fps.1 as f64;
            let frames = 200_000u64;
            let pictures: Vec<(f64, bool)> = (0..400).map(|n| (n as f64 / rate, n == 0)).collect();
            let at = |frame, end| parse_time(&set_at(frame, frames, rate, end)).unwrap();
            for n in 0..300 {
                let placed = trim::place(&pictures, at(n, false), fps).unwrap();
                assert_eq!((placed.0, placed.2), (pictures[n as usize].0, 0.), "{fps:?} {n}");
            }
            for n in (0..frames - 100).step_by(97) {
                assert_eq!(trim::number(at(n, false), fps, 1), n, "{fps:?}");
                for m in [n + 30, n + 31, n + 77] {
                    let range = trim::Range { start: n as f64 / rate, end: at(m, true), to_end: false, gap: 0., held: 0., first: 0, origin: 0., seeks: true };
                    assert_eq!(range.frames(fps), Some(m - n + 1), "{fps:?} {n} {m}");
                }
            }
            assert_eq!(set_at(frames - 1, frames, rate, true), "");
        }
    }
}
