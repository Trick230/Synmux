// What a file holds. There is no ffprobe, so ffmpeg's `-i` text (stderr) and mkvmerge's `-J` JSON are read;
// the parsers are pure functions over text.
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use crate::media::files;
use crate::filters::filter;
use crate::media::model::{Color, Kind, Mastering, Media, Track, VideoInfo};
use crate::convert::run::Control;
use crate::media::script::{self, Host};
use crate::tools::{self, Tools};

// ---------- ffmpeg -i ----------

#[derive(Clone, Debug, Default, PartialEq)]
pub struct FfStream {
    pub index: u32,
    pub kind: Option<Kind>, // None: attachment or data
    pub codec: String,
    pub lang: String, // as written, "" when none
    pub title: String,
    pub default: bool,
    pub forced: bool,
    pub attached_pic: bool,
    pub channels: u32,
    pub hz: u32,
    pub bits16: bool,
    pub video: Option<VideoInfo>,
    pub tbr: Option<(u32, u32)>,
    pub seconds: Option<f64>, // the stream's own DURATION tag
    pub canvas: Option<(u32, u32)>, // the size picture subtitles were made for
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct FfInfo {
    pub opened: bool,
    pub duration: f64,
    pub start: f64,
    /// Video, audio and subtitle streams (cover pictures included, flagged); attachments and data are not here.
    pub streams: Vec<FfStream>,
    pub attachments: usize,
    pub chapters: usize,
    /// `duration` is only a guess from the bitrate.
    pub estimated: bool,
}

/// Splits at commas outside () and [].
fn split_top(s: &str) -> Vec<String> {
    let (mut out, mut cur, mut depth) = (Vec::new(), String::new(), 0i32);
    for c in s.chars() {
        match c {
            '(' | '[' => {
                depth += 1;
                cur.push(c);
            }
            ')' | ']' => {
                depth -= 1;
                cur.push(c);
            }
            ',' if depth == 0 => {
                out.push(cur.trim().to_string());
                cur.clear();
            }
            _ => cur.push(c),
        }
    }
    if !cur.trim().is_empty() {
        out.push(cur.trim().to_string());
    }
    out
}

fn parse_clock(s: &str) -> Option<f64> {
    let mut it = s.trim().split(':');
    let (h, m, sec) = (it.next()?, it.next()?, it.next()?);
    Some(h.parse::<f64>().ok()? * 3600.0 + m.parse::<f64>().ok()? * 60.0 + sec.parse::<f64>().ok()?)
}

fn gcd(a: u64, b: u64) -> u64 {
    if b == 0 {
        a
    } else {
        gcd(b, a % b)
    }
}

/// A frame rate as the nearest standard fraction (24000/1001, 25, 60000/1001 ...).
pub fn snap_fps(f: f64) -> Option<(u32, u32)> {
    if !(f > 0.0 && f < 1000.0) {
        return None;
    }
    let r = f.round();
    if (f - r).abs() < 0.01 {
        return Some((r as u32, 1));
    }
    let n = (f * 1001.0 / 1000.0).round();
    if (f - n * 1000.0 / 1001.0).abs() < 0.01 {
        return Some((n as u32 * 1000, 1001));
    }
    let num = (f * 1000.0).round() as u64;
    let g = gcd(num, 1000);
    Some(((num / g) as u32, (1000 / g) as u32))
}

/// The rate for a video of average `avg`: `tbr` where that is a standard rate at most 10% above an average that is
/// none, as when one picture is held (ffmpeg's MP4s of a late video) or a few are missing. The average would drop pictures.
fn steady_fps(avg: (u32, u32), tbr: Option<(u32, u32)>) -> (u32, u32) {
    let r = |x: (u32, u32)| x.0 as f64 / x.1 as f64;
    let standard = |x: (u32, u32)| x.1 == 1 || x.1 == 1001;
    match tbr {
        Some(t) if !standard(avg) && standard(t) && r(t) > r(avg) && r(t) <= r(avg) * 1.1 => t,
        _ => avg,
    }
}

fn parse_rate(s: &str) -> Option<f64> {
    let s = s.trim();
    if let Some(k) = s.strip_suffix('k') {
        return k.parse::<f64>().ok().map(|v| v * 1000.0);
    }
    s.parse::<f64>().ok()
}

fn matrix_code(n: &str) -> Option<u8> {
    Some(match n {
        "gbr" | "rgb" => 0,
        "bt709" => 1,
        "fcc" => 4,
        "bt470bg" => 5,
        "smpte170m" => 6,
        "smpte240m" => 7,
        "ycgco" | "ycocg" => 8,
        "bt2020nc" => 9,
        "bt2020c" => 10,
        "smpte2085" => 11,
        "chroma-derived-nc" => 12,
        "chroma-derived-c" => 13,
        "ictcp" => 14,
        _ => return None,
    })
}

fn primaries_code(n: &str) -> Option<u8> {
    Some(match n {
        "bt709" => 1,
        "bt470m" => 4,
        "bt470bg" => 5,
        "smpte170m" => 6,
        "smpte240m" => 7,
        "film" => 8,
        "bt2020" => 9,
        "smpte428" => 10,
        "smpte431" => 11,
        "smpte432" => 12,
        "ebu3213" | "jedec-p22" => 22,
        _ => return None,
    })
}

fn transfer_code(n: &str) -> Option<u8> {
    Some(match n {
        "bt709" => 1,
        "gamma22" | "bt470m" => 4,
        "gamma28" | "bt470bg" => 5,
        "smpte170m" => 6,
        "smpte240m" => 7,
        "linear" => 8,
        "log100" | "log" => 9,
        "log316" | "log_sqrt" => 10,
        "iec61966-2-4" => 11,
        "bt1361e" | "bt1361" => 12,
        "iec61966-2-1" | "srgb" => 13,
        "bt2020-10" => 14,
        "bt2020-12" => 15,
        "smpte2084" => 16,
        "smpte428" => 17,
        "arib-std-b67" => 18,
        _ => return None,
    })
}

/// The pixel format and what ffmpeg prints in its parens: range, colour, field order.
fn parse_pix(pix: &str) -> (String, Color, bool) {
    let mut color = Color::default();
    let mut interlaced = false;
    let (name, inner) = match pix.find('(') {
        Some(i) => (pix[..i].trim().to_string(), pix[i + 1..].trim_end_matches(')').to_string()),
        None => (pix.trim().to_string(), String::new()),
    };
    for item in split_top(&inner) {
        let it = item.trim();
        match it {
            "tv" | "limited" => {}
            "pc" | "full" | "jpeg" => color.full_range = true,
            "progressive" | "unknown" | "" => {}
            _ if it.starts_with("top") || it.starts_with("bottom") || matches!(it, "tt" | "bb" | "tb" | "bt") => interlaced = true,
            _ => {
                let parts: Vec<&str> = it.split('/').collect();
                if parts.len() == 3 {
                    color.matrix = matrix_code(parts[0]);
                    color.primaries = primaries_code(parts[1]);
                    color.transfer = transfer_code(parts[2]);
                } else if parts.len() == 1 {
                    color.matrix = matrix_code(it);
                    color.primaries = primaries_code(it);
                    color.transfer = transfer_code(it);
                }
            }
        }
    }
    if name.starts_with("gbr") || name.starts_with("rgb") || name.starts_with("bgr") {
        color.rgb = true;
    }
    (name, color, interlaced)
}

fn dims(field: &str) -> Option<(u32, u32)> {
    let w = field.split_whitespace().next()?;
    let (a, b) = w.split_once('x')?;
    Some((a.parse().ok()?, b.parse().ok()?))
}

fn ratio(s: &str) -> Option<(u32, u32)> {
    let (a, b) = s.split_once(':')?;
    Some((a.trim().parse().ok()?, b.trim().parse().ok()?))
}

/// "5.1(side)" -> 6, "stereo" -> 2, "6 channels" -> 6
pub fn channels_of(layout: &str) -> u32 {
    let l = layout.trim();
    match l {
        "mono" => return 1,
        "stereo" | "downmix" => return 2,
        "quad" => return 4,
        "hexagonal" => return 6,
        "octagonal" => return 8,
        _ => {}
    }
    if let Some(n) = l.strip_suffix(" channels").or_else(|| l.strip_suffix(" channel")) {
        return n.trim().parse().unwrap_or(0);
    }
    let head: String = l.chars().take_while(|c| c.is_ascii_digit() || *c == '.').collect();
    if !head.contains('.') {
        return 0;
    }
    head.split('.').map(|n| n.parse::<u32>().unwrap_or(0)).sum()
}

const FLAG_WORDS: &[&str] = &[
    "default", "forced", "attached pic", "dub", "original", "comment", "lyrics", "karaoke", "hearing impaired", "visual impaired",
    "clean effects", "captions", "descriptions", "metadata", "dependent", "still image", "timed thumbnails", "non_diegetic",
    "multilayer",
];

/// Reads "Duration", every "Stream" with its metadata and side data, chapters.
pub fn parse_ffmpeg(text: &str) -> FfInfo {
    let mut info = FfInfo::default();
    #[derive(PartialEq)]
    enum Sec {
        None,
        Meta,
        Side,
    }
    let mut sec = Sec::None;
    let mut cur: Option<usize> = None; // index into info.streams
    let mut cur_is_stream = false;
    for line in text.lines() {
        let t = line.trim();
        let indent = line.len() - line.trim_start().len();
        if t.starts_with("Input #0") {
            info.opened = true;
        }
        info.estimated |= t.contains("Estimating duration from bitrate");
        if indent <= 2 {
            sec = Sec::None;
            cur = None;
            cur_is_stream = false;
        }
        if let Some(rest) = t.strip_prefix("Duration:") {
            if indent <= 2 {
                let fields = split_top(rest);
                info.duration = fields.first().and_then(|f| parse_clock(f)).unwrap_or(0.0);
                for f in &fields {
                    if let Some(s) = f.strip_prefix("start:") {
                        info.start = s.trim().parse().unwrap_or(0.0);
                    }
                }
            }
            continue;
        }
        if t.starts_with("Chapter #") {
            info.chapters += 1;
            continue;
        }
        if let Some(rest) = t.strip_prefix("Stream #0:") {
            if indent <= 4 {
                if let Some(s) = parse_stream_line(rest) {
                    match s.kind {
                        Some(_) => {
                            info.streams.push(s);
                            cur = Some(info.streams.len() - 1);
                        }
                        None => {
                            if rest.contains(": Attachment:") {
                                info.attachments += 1;
                            }
                            cur = None;
                        }
                    }
                    cur_is_stream = true;
                    sec = Sec::None;
                }
                continue;
            }
        }
        if !cur_is_stream {
            continue;
        }
        if t == "Metadata:" && indent == 4 {
            sec = Sec::Meta;
            continue;
        }
        if t == "Side data:" && indent == 4 {
            sec = Sec::Side;
            continue;
        }
        let Some(i) = cur else { continue };
        match sec {
            Sec::Meta => {
                if let Some((k, v)) = t.split_once(':') {
                    let (k, v) = (k.trim().to_lowercase(), v.trim());
                    let s = &mut info.streams[i];
                    match k.as_str() {
                        "title" => s.title = v.to_string(),
                        "name" if s.title.is_empty() => s.title = v.to_string(), // MP4 keeps a track's title here
                        "handler_name" if s.title.is_empty() => {
                            let l = v.to_lowercase();
                            if !(l.contains("handler") || l.starts_with("iso media") || l.starts_with("core media") || v == "?") {
                                s.title = v.to_string();
                            }
                        }
                        "duration" => s.seconds = parse_clock(v),
                        _ => {}
                    }
                }
            }
            Sec::Side => {
                let s = &mut info.streams[i];
                if let Some(v) = s.video.as_mut() {
                    parse_side_data(t, &mut v.color);
                    // ffmpeg's decoder turns the picture
                    let turn = t.strip_prefix("Display Matrix: rotation of ").or_else(|| t.strip_prefix("displaymatrix: rotation of "));
                    if let Some(a) = turn.and_then(|r| r.split_whitespace().next()?.parse::<f64>().ok()) {
                        v.rotated |= a.abs() >= 1.0;
                        v.angle = a.round() as i32;
                        if (a.abs() % 180.0 - 90.0).abs() < 1.0 {
                            (v.width, v.height) = (v.height, v.width);
                            v.dar = v.dar.map(|(n, d)| (d, n));
                        }
                    }
                    if let Some(p) = t.strip_prefix("DOVI configuration record") {
                        let field = |key: &str| p.split(key).nth(1)?.trim().split(|c: char| !c.is_ascii_digit()).next()?.parse::<u8>().ok();
                        v.dovi_profile = field("profile:");
                        v.dovi_compat = field("compatibility id:");
                        v.dovi_usable = field("rpu flag:") == Some(1) && field("bl flag:") == Some(1);
                    }
                }
            }
            Sec::None => {}
        }
    }
    info
}

fn parse_stream_line(rest: &str) -> Option<FfStream> {
    // rest: "1[0x2](eng): Audio: aac (LC), 44100 Hz, stereo, fltp (default)"
    let (head, desc) = rest.split_once(": ")?;
    let digits: String = head.chars().take_while(|c| c.is_ascii_digit()).collect();
    let mut s = FfStream { index: digits.parse().ok()?, ..Default::default() };
    if let (Some(a), Some(b)) = (head.rfind('('), head.rfind(')')) {
        if b > a {
            s.lang = head[a + 1..b].to_string();
        }
    }
    let (kind, mut body) = desc.split_once(": ").map(|(k, b)| (k.trim(), b.trim().to_string()))?;
    // trailing flags: "(default) (forced)"
    loop {
        let b = body.trim_end().to_string();
        let Some(open) = b.rfind('(') else { break };
        if !b.ends_with(')') {
            break;
        }
        let word = &b[open + 1..b.len() - 1];
        if !FLAG_WORDS.contains(&word) {
            break;
        }
        match word {
            "default" => s.default = true,
            "forced" => s.forced = true,
            "attached pic" => s.attached_pic = true,
            _ => {}
        }
        body = b[..open].trim_end().to_string();
    }
    let fields = split_top(&body);
    s.codec = fields.first()?.split_whitespace().next().unwrap_or("").to_string();
    match kind {
        "Video" => {
            s.kind = Some(Kind::Video);
            let mut v = VideoInfo::default();
            let mut fps = None;
            // the last group in parentheses that is no fourcc: "h264 (High) (avc1 / 0x31637661)"
            let groups = fields[0].split('(').skip(1).filter_map(|g| g.split_once(')').map(|g| g.0));
            v.profile = groups.filter(|g| !g.contains(" / ")).last().unwrap_or("").to_string();
            for (n, f) in fields.iter().enumerate().skip(1) {
                if let Some(r) = f.strip_suffix(" fps") {
                    fps = parse_rate(r);
                } else if let Some(r) = f.strip_suffix(" tbr") {
                    s.tbr = parse_rate(r).and_then(snap_fps);
                } else if f.ends_with(" tbn") || f.ends_with(" tbc") || f.ends_with("kb/s") {
                } else if let Some(d) = dims(f).filter(|_| f.chars().next().is_some_and(|c| c.is_ascii_digit())) {
                    v.width = d.0;
                    v.height = d.1;
                    let sar = f.split("SAR ").nth(1).and_then(|x| x.split_whitespace().next()).and_then(ratio);
                    let dar = f.split("DAR ").nth(1).and_then(|x| x.split(|c: char| c == ']' || c.is_whitespace()).next()).and_then(ratio);
                    if let (Some(sar), Some(dar)) = (sar, dar) {
                        if sar.0 != sar.1 && dar.0 > 0 && dar.1 > 0 {
                            v.dar = Some(dar);
                        }
                    }
                } else if n == 1 {
                    let (name, color, il) = parse_pix(f);
                    v.pix_fmt = name;
                    v.color = color;
                    v.interlaced = il;
                }
            }
            v.fps = fps.and_then(snap_fps).map(|f| steady_fps(f, s.tbr)).or(s.tbr);
            s.video = Some(v);
        }
        "Audio" => {
            s.kind = Some(Kind::Audio);
            if let Some(h) = fields.iter().position(|f| f.ends_with(" Hz")) {
                s.channels = fields.get(h + 1).map(|l| channels_of(l)).unwrap_or(0);
                s.hz = fields[h].strip_suffix(" Hz").and_then(|x| x.trim().parse().ok()).unwrap_or(0);
                // "s16", "s16p", "u8", "s16 (default)"; 24 bits are "s32 (24 bit)"
                let depth = fields.get(h + 2).and_then(|f| f.split_whitespace().next()).unwrap_or("");
                s.bits16 = matches!(depth.trim_end_matches('p'), "s16" | "u8");
            }
        }
        "Subtitle" => {
            s.kind = Some(Kind::Subtitle);
            s.canvas = fields.iter().skip(1).find_map(|f| dims(f));
        }
        _ => s.kind = None,
    }
    Some(s)
}

fn pair_after(text: &str, key: &str) -> Option<(f64, f64)> {
    let i = text.find(key)? + key.len();
    let inner = &text[i..text[i..].find(')')? + i];
    let mut v = inner.split(|c: char| c == ',' || c.is_whitespace()).filter(|x| !x.is_empty()).map(|x| match x.split_once('/') {
        Some((a, b)) => a.parse::<f64>().unwrap_or(0.0) / b.parse::<f64>().unwrap_or(1.0),
        None => x.parse::<f64>().unwrap_or(f64::NAN),
    });
    let (a, b) = (v.next()?, v.next()?);
    (a.is_finite() && b.is_finite()).then_some((a, b))
}

fn num_after(text: &str, key: &str) -> Option<f64> {
    let i = text.find(key)? + key.len();
    let s: String = text[i..].trim_start().chars().take_while(|c| c.is_ascii_digit() || *c == '.' || *c == '-').collect();
    s.parse().ok()
}

/// A line of ffmpeg's side data or of showinfo's output: mastering display and content light level.
pub fn parse_side_data(line: &str, color: &mut Color) {
    let l = line.to_lowercase();
    if l.contains("mastering display metadata") {
        let line = l.as_str();
        if let (Some(r), Some(g), Some(b), Some(wp)) =
            (pair_after(line, " r("), pair_after(line, " g("), pair_after(line, " b("), pair_after(line, " wp("))
        {
            let min = num_after(line, "min_luminance=").unwrap_or(0.0);
            let max = num_after(line, "max_luminance=").unwrap_or(0.0);
            color.mastering = Some(Mastering { r, g, b, white: wp, min, max });
        }
    } else if l.contains("content light level") {
        if let (Some(a), Some(b)) = (num_after(&l, "maxcll="), num_after(&l, "maxfall=")) {
            color.cll = Some((a as u32, b as u32));
        }
    }
}

// ---------- mkvmerge -J ----------

#[derive(Clone, Debug, Default, PartialEq)]
pub struct MkTrack {
    pub id: u32,
    pub kind: Option<Kind>,
    pub codec: String,
    pub lang: String,
    pub name: String,
    pub default: bool,
    pub forced: bool,
    pub default_duration: Option<u64>, // ns
    pub frames: Option<u64>,           // tag_number_of_frames
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct MkAttachment {
    pub id: u32,
    pub name: String,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct MkInfo {
    pub supported: bool,
    pub matroska: bool,
    pub tracks: Vec<MkTrack>,
    pub attachments: Vec<MkAttachment>,
    pub chapters: usize,
    pub warnings: Vec<String>,
}

fn json_u64(v: Option<&serde_json::Value>) -> Option<u64> {
    let v = v?;
    v.as_u64().or_else(|| v.as_str().and_then(|s| s.trim().parse().ok()))
}

pub fn parse_mkvmerge(json: &str) -> Result<MkInfo, String> {
    let v: serde_json::Value = serde_json::from_str(json).map_err(|e| format!("mkvmerge -J: {e}"))?;
    let mut info = MkInfo::default();
    let c = &v["container"];
    info.supported = c["supported"].as_bool().unwrap_or(false);
    info.matroska = matches!(c["type"].as_str(), Some("Matroska") | Some("WebM"));
    for t in v["tracks"].as_array().map(|a| a.as_slice()).unwrap_or(&[]) {
        let p = &t["properties"];
        let lang = p["language_ietf"].as_str().filter(|s| !s.is_empty()).or(p["language"].as_str()).unwrap_or("und");
        info.tracks.push(MkTrack {
            id: t["id"].as_u64().unwrap_or(0) as u32,
            kind: match t["type"].as_str() {
                Some("video") => Some(Kind::Video),
                Some("audio") => Some(Kind::Audio),
                Some("subtitles") => Some(Kind::Subtitle),
                _ => None,
            },
            codec: t["codec"].as_str().unwrap_or("").to_string(),
            lang: lang.to_string(),
            name: p["track_name"].as_str().unwrap_or("").to_string(),
            default: p["default_track"].as_bool().unwrap_or(false),
            forced: p["forced_track"].as_bool().unwrap_or(false),
            default_duration: json_u64(p.get("default_duration")),
            frames: json_u64(p.get("tag_number_of_frames")),
        });
    }
    for a in v["attachments"].as_array().map(|a| a.as_slice()).unwrap_or(&[]) {
        info.attachments.push(MkAttachment {
            id: a["id"].as_u64().unwrap_or(0) as u32,
            name: a["file_name"].as_str().unwrap_or("").to_string(),
        });
    }
    info.chapters = v["chapters"].as_array().map(|a| a.iter().map(|c| c["num_entries"].as_u64().unwrap_or(1) as usize).sum()).unwrap_or(0);
    for w in v["warnings"].as_array().into_iter().flatten().chain(v["errors"].as_array().into_iter().flatten()) {
        if let Some(s) = w.as_str() {
            info.warnings.push(s.to_string());
        }
    }
    Ok(info)
}

// ---------- running ----------

pub struct Captured {
    pub stdout: String,
    pub stderr: String,
    pub code: i32,
    /// Linux, from `capture_scoped`: the signal that ended it.
    pub signal: Option<i32>,
}

/// Runs a tool to the end (probing is quick), without a console window.
pub fn capture(exe: &Path, args: &[&std::ffi::OsStr]) -> Result<Captured, String> {
    let out = tools::command(exe)
        .args(args)
        .stdin(std::process::Stdio::null())
        .output()
        .map_err(|e| format!("Cannot run {}: {e}", exe.file_name().unwrap_or_default().to_string_lossy()))?;
    Ok(Captured {
        stdout: String::from_utf8_lossy(&out.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
        code: out.status.code().unwrap_or(-1),
        signal: None,
    })
}

pub fn ffmpeg_info(tools: &Tools, path: &Path) -> Result<FfInfo, String> {
    let c = capture(&tools.ffmpeg, &["-hide_banner".as_ref(), "-i".as_ref(), path.as_os_str()])?;
    let info = parse_ffmpeg(&c.stderr);
    if !info.opened {
        return Err("Cannot read this file".into());
    }
    Ok(info)
}

/// How many pictures or packets each track of an MKV has, by the statistics mkvmerge wrote in its tags.
/// For the mkvmerge of a Linux system, which may be too old to tell them; empty on Windows, where it comes with Synmux.
pub fn counted_pictures(tools: &Tools, path: &Path) -> Vec<Option<u64>> {
    if cfg!(windows) {
        return Vec::new();
    }
    capture(&tools.ffmpeg, &["-hide_banner".as_ref(), "-i".as_ref(), path.as_os_str()]).map_or_else(|_| Vec::new(), |c| parse_counts(&c.stderr))
}

fn parse_counts(text: &str) -> Vec<Option<u64>> {
    let mut counts: Vec<Option<u64>> = Vec::new();
    for line in text.lines().map(str::trim_start) {
        if line.starts_with("Stream #0:") {
            counts.push(None);
        } else if let (Some(last), Some((key, n))) = (counts.last_mut(), line.split_once(':')) {
            // the key may end in a language: NUMBER_OF_FRAMES-eng
            if key.trim_end().split('-').next() == Some("NUMBER_OF_FRAMES") {
                *last = n.trim().parse().ok();
            }
        }
    }
    counts
}

/// None when mkvmerge cannot read the file at all.
pub fn mkv_info(tools: &Tools, path: &Path) -> Option<MkInfo> {
    let mut arg = std::ffi::OsString::from("=");
    arg.push(path);
    let c = capture(&tools.mkvmerge, &["--ui-language".as_ref(), tools::ENGLISH.as_ref(), "-J".as_ref(), arg.as_os_str()]).ok()?;
    parse_mkvmerge(&c.stdout).ok().filter(|i| i.supported)
}

/// A language the file says, only if it is a plausible ISO 639 / BCP 47 tag; else "und".
pub fn clean_lang(raw: &str) -> String {
    let parts: Vec<&str> = raw.trim().split('-').collect();
    let ok = parts.len() >= 1
        && (2..=3).contains(&parts[0].len())
        && parts[0].chars().all(|c| c.is_ascii_alphabetic())
        && parts[1..].iter().all(|p| (1..=8).contains(&p.len()) && p.chars().all(|c| c.is_ascii_alphanumeric()));
    if !ok {
        return "und".into();
    }
    // keep a primary tag and at most a script and a region: the shapes mkvmerge knows
    let mut out = parts[0].to_lowercase();
    for p in &parts[1..] {
        if p.len() == 4 && p.chars().all(|c| c.is_ascii_alphabetic()) && !out.contains('-') {
            let mut c = p.chars();
            out.push('-');
            out.extend(c.next().map(|f| f.to_ascii_uppercase()));
            out.push_str(&c.as_str().to_ascii_lowercase());
        } else if (p.len() == 2 && p.chars().all(|c| c.is_ascii_alphabetic())) || (p.len() == 3 && p.chars().all(|c| c.is_ascii_digit())) {
            out.push('-');
            out.push_str(&p.to_ascii_uppercase());
            break;
        } else {
            break;
        }
    }
    out
}

fn mkv_pairs(kind: Kind, ff: &[&FfStream], mk: &Option<MkInfo>) -> Vec<Option<u32>> {
    let ids: Vec<u32> = match mk {
        Some(m) => m.tracks.iter().filter(|t| t.kind == Some(kind)).map(|t| t.id).collect(),
        None => Vec::new(),
    };
    if mk.is_some() && ids.len() == ff.len() {
        ids.into_iter().map(Some).collect()
    } else {
        vec![None; ff.len()]
    }
}

/// Showinfo of the first frames carries the HDR side data that sits in the bitstream (SEI) only. True: HDR10+.
fn hdr_from_first_frame(tools: &Tools, path: &Path, index: u32, color: &mut Color) -> bool {
    let map = format!("0:{index}");
    let Ok(c) = capture(
        &tools.ffmpeg,
        &[
            "-hide_banner".as_ref(),
            "-nostdin".as_ref(),
            "-i".as_ref(),
            path.as_os_str(),
            "-map".as_ref(),
            map.as_ref(),
            "-frames:v".as_ref(),
            "5".as_ref(),
            "-vf".as_ref(),
            "showinfo".as_ref(),
            "-f".as_ref(),
            "null".as_ref(),
            "-".as_ref(),
        ],
    ) else {
        return false;
    };
    for l in c.stderr.lines() {
        parse_side_data(l, color);
    }
    c.stderr.contains("SMPTE2094-40")
}

fn snap_ns(ns: u64) -> Option<(u32, u32)> {
    if ns == 0 {
        None
    } else {
        snap_fps(1e9 / ns as f64)
    }
}

/// True when ffmpeg has no rate or its rate is within 1% of `f`.
fn fps_agree(ff: Option<(u32, u32)>, f: (u32, u32)) -> bool {
    let r = |x: (u32, u32)| x.0 as f64 / x.1 as f64;
    ff.is_none_or(|a| (r(a) - r(f)).abs() <= r(a) * 0.01)
}

fn build_track(s: &FfStream, id: Option<u32>, mk: &Option<MkInfo>, file: Option<PathBuf>) -> Track {
    let mkt = id.and_then(|i| mk.as_ref().and_then(|m| m.tracks.iter().find(|t| t.id == i)));
    let lang_raw = match mkt {
        Some(t) if t.lang.len() > 3 => t.lang.clone(),
        _ => s.lang.clone(),
    };
    let mut video = s.video.clone();
    if let (Some(v), Some(dd)) = (video.as_mut(), mkt.and_then(|t| t.default_duration)) {
        // field-duration (interlaced) and VFR files give a doubled or odd value: trust it only when ffmpeg agrees
        if let Some(f) = snap_ns(dd) {
            if fps_agree(v.fps, f) {
                v.fps = Some(f);
            }
        }
    }
    Track {
        kind: s.kind.unwrap_or(Kind::Video),
        index: s.index,
        mkv_id: id,
        file,
        codec: s.codec.clone(),
        lang: clean_lang(&lang_raw),
        title: s.title.clone(),
        channels: if s.kind == Some(Kind::Audio) { s.channels } else { 0 },
        hz: s.hz,
        bits16: s.bits16,
        default: s.default,
        forced: s.forced,
        video,
        duration: s.seconds.unwrap_or(0.0),
        keep: true,
        audio: None,
        burn: false,
    }
}

/// Reads a source. Blocking. Err: a short message for the user.
pub fn probe(tools: &Tools, path: &Path) -> Result<Media, String> {
    probe_media(tools, path, true, &Control::new())
}

/// Like `probe`, but cancelling `ctl` stops a script that is being read.
pub fn probe_with(tools: &Tools, path: &Path, ctl: &Control) -> Result<Media, String> {
    probe_media(tools, path, true, ctl)
}

/// Like `probe`, but a file without a video track is fine (a temporary remux of audio and subtitles).
pub fn probe_any(tools: &Tools, path: &Path) -> Result<Media, String> {
    probe_media(tools, path, false, &Control::new())
}

/// The first picture of an .avs: ffmpeg's stream line has neither its colours nor its pixels' shape. False: none came.
fn first_picture(said: &str, v: &mut VideoInfo) -> bool {
    let (mut seen, mut coloured) = (false, false);
    for l in said.lines().filter(|l| l.contains("Parsed_showinfo")) {
        let value = |key: &str| l.split(key).nth(1).and_then(|x| x.split_whitespace().next()).unwrap_or("");
        parse_side_data(l, &mut v.color);
        if !seen && l.contains("] n:") {
            seen = true;
            v.interlaced |= matches!(value(" i:"), "T" | "B");
            if let Some((n, d)) = value(" sar:").split_once('/').and_then(|(n, d)| Some((n.parse::<u64>().ok()?, d.parse::<u64>().ok()?))) {
                if n != d && n > 0 && d > 0 {
                    v.dar = Some(filter::reduced(v.width as u64 * n, v.height as u64 * d));
                }
            }
        }
        if !coloured && l.contains("color_range:") {
            coloured = true;
            v.color.full_range = value("color_range:") == "pc";
            // 0 is RGB: a plane taken from an RGB clip keeps saying so
            v.color.matrix = matrix_code(value("color_space:")).filter(|m| *m != 0);
            v.color.primaries = primaries_code(value("color_primaries:"));
            v.color.transfer = transfer_code(value("color_trc:"));
        }
    }
    seen
}

/// The only track of a .vpy and its length, from source.py's JSON.
fn vpy_track(j: &serde_json::Value) -> Option<(Track, f64)> {
    let int = |k: &str| j[k].as_u64().and_then(|n| u32::try_from(n).ok());
    let prop = |k: &str| j["props"][k].as_i64();
    // 2 is unspecified
    let code = |k: &str| prop(k).and_then(|n| u8::try_from(n).ok()).filter(|n| *n != 2);
    let (width, height) = (int("width")?, int("height")?);
    let fps = (int("num")?, int("den").filter(|d| *d > 0)?);
    let mut color = Color { primaries: code("_Primaries"), transfer: code("_Transfer"), matrix: code("_Matrix"), ..Default::default() };
    color.full_range = prop("_Range") == Some(1) || prop("_ColorRange") == Some(0);
    if let (Some(a), Some(b)) = (prop("ContentLightLevelMax"), prop("ContentLightLevelAverage")) {
        color.cll = Some((a.max(0) as u32, b.max(0) as u32));
    }
    let m: Vec<f64> = j["props"]["mastering"].as_array().map(|a| a.iter().filter_map(|v| v.as_f64()).collect()).unwrap_or_default();
    if let [rx, ry, gx, gy, bx, by, wx, wy, min, max] = m[..] {
        color.mastering = Some(Mastering { r: (rx, ry), g: (gx, gy), b: (bx, by), white: (wx, wy), min, max });
    }
    let (n, d) = (prop("_SARNum").unwrap_or(1).max(0) as u64, prop("_SARDen").unwrap_or(1).max(0) as u64);
    let video = VideoInfo {
        width,
        height,
        fps: Some(fps),
        dar: (n != d && n > 0 && d > 0).then(|| filter::reduced(width as u64 * n, height as u64 * d)),
        interlaced: matches!(prop("_FieldBased"), Some(1 | 2)),
        pix_fmt: String::new(),
        profile: String::new(),
        angle: 0,
        bwdif: false,
        tall: false,
        unmark: false,
        color,
        dovi_profile: None,
        dovi_compat: None,
        dovi_usable: false,
        hdr10plus: false,
        rotated: false,
        turn: Default::default(),
    };
    let duration = j["frames"].as_u64()? as f64 * fps.1 as f64 / fps.0 as f64;
    let s = FfStream { kind: Some(Kind::Video), codec: "script".into(), video: Some(video), ..Default::default() };
    Some((build_track(&s, None, &None, None), duration))
}

/// A script as a source, read once through its Host. No mkvmerge: it cannot open one.
pub(crate) fn script_media(host: &Host, ctl: &Control) -> Result<Media, String> {
    if let Some(info) = host.info(ctl) {
        let (track, duration) = vpy_track(&info?).ok_or("The script cannot be read")?;
        return Ok(Media { matroska: false, path: host.script().to_path_buf(), duration, start: 0.0, tracks: vec![track], attachments: 0, chapters: 0 });
    }
    let mut args: Vec<std::ffi::OsString> = vec!["-hide_banner".into(), "-nostdin".into(), "-i".into(), host.script().into()];
    args.extend(["-map", "0:v:0?", "-frames:v", "1", "-vf", "showinfo", "-f", "null", "-"].map(Into::into));
    let said = host.capture(&args, ctl)?.stderr;
    let why = |or: &str| host.wrapper().and_then(|w| script::error_of(&said, w)).unwrap_or_else(|| or.to_string());
    let ff = parse_ffmpeg(&said[..said.find("Stream mapping:").unwrap_or(said.len())]);
    if !ff.opened {
        return Err(why("Cannot read this file"));
    }
    if !ff.streams.iter().any(|s| s.kind == Some(Kind::Video)) {
        return Err("No video track".into());
    }
    let mut tracks = Vec::new();
    for s in &ff.streams {
        let mut t = build_track(s, None, &None, None);
        if let Some(v) = t.video.as_mut() {
            t.codec = "script".into();
            if v.width == 0 || v.height == 0 {
                return Err("The script's picture has no size".into());
            }
            if v.fps.is_none() {
                return Err("The script has no constant frame rate".into());
            }
            if ff.duration <= 0.0 {
                return Err("The script's length is unknown".into());
            }
            if !first_picture(&said, v) {
                return Err(why("The script gives no picture"));
            }
        }
        tracks.push(t);
    }
    if !host.unchanged() {
        return Err(script::CHANGED.into());
    }
    Ok(Media { matroska: false, path: host.script().to_path_buf(), duration: ff.duration, start: ff.start, tracks, attachments: 0, chapters: 0 })
}

fn probe_media(tools: &Tools, path: &Path, need_video: bool, ctl: &Control) -> Result<Media, String> {
    if !path.is_file() {
        return Err("File not found".into());
    }
    let path = std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());
    if files::script_format(&path).is_some() {
        let host = Host::open(tools, &path, None)?;
        let media = script_media(&host, ctl)?;
        host.listed();
        return Ok(media);
    }
    let ff = ffmpeg_info(tools, &path)?;
    let mk = mkv_info(tools, &path);
    let real: Vec<&FfStream> = ff.streams.iter().filter(|s| !s.attached_pic).collect();
    let by = |k: Kind| real.iter().copied().filter(|s| s.kind == Some(k)).collect::<Vec<_>>();
    let (vs, as_, ss) = (by(Kind::Video), by(Kind::Audio), by(Kind::Subtitle));
    if need_video && vs.is_empty() {
        return Err("No video track".into());
    }
    let (vi, ai, si) = (mkv_pairs(Kind::Video, &vs, &mk), mkv_pairs(Kind::Audio, &as_, &mk), mkv_pairs(Kind::Subtitle, &ss, &mk));
    let mut tracks = Vec::new();
    for s in &real {
        let pos = |list: &Vec<&FfStream>| list.iter().position(|x| x.index == s.index).unwrap_or(0);
        let id = match s.kind {
            Some(Kind::Video) => vi[pos(&vs)],
            Some(Kind::Audio) => ai[pos(&as_)],
            Some(Kind::Subtitle) => si[pos(&ss)],
            None => None,
        };
        let mut t = build_track(s, id, &mk, None);
        if let Some(v) = t.video.as_mut() {
            let hdr = v.color.transfer == Some(16) || v.color.transfer == Some(18);
            let bare = hdr && v.color.mastering.is_none() && v.color.cll.is_none();
            // a source only: a file the app made is not asked about HDR10+
            let pq = need_video && v.color.transfer == Some(16);
            if bare || pq {
                let mut color = v.color.clone();
                let plus = hdr_from_first_frame(tools, &path, s.index, &mut color);
                if bare {
                    v.color = color;
                }
                v.hdr10plus = pq && plus;
            }
        }
        tracks.push(t);
    }
    let attachments = match &mk {
        Some(m) => m.attachments.len(),
        None => ff.attachments + ff.streams.iter().filter(|s| s.attached_pic).count(),
    };
    let chapters = match &mk {
        Some(m) => m.chapters,
        None => ff.chapters,
    };
    Ok(Media {
        matroska: mk.as_ref().is_some_and(|m| m.matroska),
        path,
        duration: ff.duration,
        start: ff.start,
        tracks,
        attachments,
        chapters,
    })
}

/// An external audio or subtitle file: its first such track. `lang` (from the file name) wins unless it is "und".
pub fn probe_external(tools: &Tools, path: &Path, lang: impl AsRef<str>) -> Result<Track, String> {
    external(tools, path, lang.as_ref()).map(|(t, _)| t)
}

/// `probe_external` with the file's length in seconds: the track's own, else the container's; 0 when unknown.
pub fn probe_external_timed(tools: &Tools, path: &Path, lang: impl AsRef<str>) -> Result<(Track, f64), String> {
    let (t, ff) = external(tools, path, lang.as_ref())?;
    let seconds = match &t.file {
        _ if t.duration > 0.0 => t.duration,
        _ if ff.estimated => 0.0,
        _ if ff.duration > 0.0 => ff.duration,
        // ffmpeg gives a subtitle file no duration: its packets do
        Some(file) if t.kind == Kind::Subtitle => last_end(tools, file, t.index),
        _ => 0.0,
    };
    Ok((t, seconds))
}

/// When the last packet of a stream ends, in seconds; 0 when it cannot be read, or not in 15 s.
fn last_end(tools: &Tools, path: &Path, index: u32) -> f64 {
    let map = format!("0:{index}");
    let mut c = tools::command(&tools.ffmpeg);
    c.args(["-hide_banner", "-nostdin", "-i"]).arg(path).args(["-map", map.as_str(), "-c", "copy", "-f", "framecrc", "-"]);
    let Ok(mut child) = c.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn() else { return 0.0 };
    let Some(out) = child.stdout.take() else { return 0.0 };
    let (send, end) = std::sync::mpsc::channel();
    std::thread::spawn(move || send.send(framecrc_end(BufReader::new(out).lines().map_while(Result::ok))));
    let end = end.recv_timeout(Duration::from_secs(15));
    if end.is_err() {
        let _ = child.kill();
    }
    let _ = child.wait();
    end.unwrap_or(0.0)
}

/// framecrc lines are "stream, dts, pts, duration, size, crc", after "#tb 0: num/den".
fn framecrc_end(lines: impl Iterator<Item = impl AsRef<str>>) -> f64 {
    let mut tb = 0.0;
    let mut end = 0i64;
    for l in lines {
        let l = l.as_ref();
        if let Some(r) = l.strip_prefix("#tb 0:") {
            tb = r.trim().split_once('/').and_then(|(n, d)| Some(n.parse::<f64>().ok()? / d.parse::<f64>().ok()?)).unwrap_or(0.0);
        } else if !l.starts_with('#') {
            let mut f = l.split(',').skip(2).map(|x| x.trim().parse::<i64>().ok());
            if let (Some(Some(pts)), Some(Some(duration))) = (f.next(), f.next()) {
                end = end.max(pts.saturating_add(duration.max(0)));
            }
        }
    }
    end as f64 * tb
}

fn external(tools: &Tools, path: &Path, lang: &str) -> Result<(Track, FfInfo), String> {
    if !path.is_file() {
        return Err("File not found".into());
    }
    if files::script_format(path).is_some() {
        return Err("Add a script as a source, not as a track".into());
    }
    let path = std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());
    let ff = ffmpeg_info(tools, &path)?;
    let real: Vec<&FfStream> = ff.streams.iter().filter(|s| !s.attached_pic).collect();
    let first = real
        .iter()
        .copied()
        .find(|s| matches!(s.kind, Some(Kind::Audio) | Some(Kind::Subtitle)))
        .ok_or_else(|| "No audio or subtitle track".to_string())?;
    let kind = first.kind.unwrap_or(Kind::Audio);
    let mk = mkv_info(tools, &path);
    let same: Vec<&FfStream> = real.iter().copied().filter(|s| s.kind == Some(kind)).collect();
    let ids = mkv_pairs(kind, &same, &mk);
    let id = ids[same.iter().position(|s| s.index == first.index).unwrap_or(0)];
    let mut t = build_track(first, id, &mk, Some(path));
    let l = clean_lang(lang);
    if l != "und" {
        t.lang = l;
    }
    Ok((t, ff))
}

#[cfg(test)]
mod tests {
    use super::*;

    const HDR: &str = "Input #0, matroska,webm, from 'hdr.mkv':
  Metadata:
    ENCODER         : Lavf63.7.100
  Duration: 00:00:02.02, start: 0.000000, bitrate: 289 kb/s
  Stream #0:0: Video: hevc (Main 10), yuv420p10le(tv, bt2020nc/bt2020/smpte2084, progressive), 320x180 [SAR 1:1 DAR 16:9], 23.98 fps, 23.98 tbr, 1k tbn
    Metadata:
      ENCODER         : Lavc63.13.100 libx265
      DURATION        : 00:00:02.002000000
  Stream #0:1(jpn): Audio: aac (LC), 44100 Hz, mono, fltp
    Metadata:
      title           : Japanese 2.0
      ENCODER         : Lavc63.13.100 aac
      DURATION        : 00:00:02.023000000
  Stream #0:2: Audio: aac (LC), 44100 Hz, mono, fltp (default) (forced)
    Metadata:
      ENCODER         : Lavc63.13.100 aac
      DURATION        : 00:00:02.023000000
At least one output file must be specified
";

    const RICH: &str = "Input #0, matroska,webm, from 'rich.mkv':
  Metadata:
    ENCODER         : Lavf63.7.100
  Duration: 00:00:02.01, start: 0.500000, bitrate: 694 kb/s
  Chapters:
    Chapter #0:0: start 0.000000, end 1.000000
      Metadata:
        title           : One
  Stream #0:0: Video: h264 (High), yuv420p(tv, top coded first (swapped)), 320x180 [SAR 4:3 DAR 64:27], 25 fps, 25 tbr, 1k tbn
    Metadata:
      ENCODER         : Lavc63.13.100 libx264
  Stream #0:1(eng): Audio: ac3, 44100 Hz, 5.1(side), fltp, 448 kb/s
    Metadata:
      ENCODER         : Lavc63.13.100 ac3
  Stream #0:2(por): Subtitle: subrip (srt)
    Metadata:
      ENCODER         : Lavc63.13.100 srt
  Stream #0:3: Attachment: none
    Metadata:
      filename        : att.txt
      mimetype        : text/plain
  Stream #0:4: Video: mjpeg (Baseline), yuvj420p(pc, bt470bg/unknown/unknown), 64x64 [SAR 1:1 DAR 1:1], 25 fps, 25 tbr, 25 tbn (attached pic)
";

    #[test]
    fn hdr_file() {
        let i = parse_ffmpeg(HDR);
        assert!(i.opened);
        assert_eq!(i.streams.len(), 3);
        assert!((i.duration - 2.02).abs() < 1e-9);
        let v = &i.streams[0];
        assert_eq!(v.codec, "hevc");
        let vi = v.video.as_ref().unwrap();
        assert_eq!((vi.width, vi.height), (320, 180));
        assert_eq!(vi.fps, Some((24000, 1001)));
        assert_eq!(vi.dar, None);
        assert!(!vi.interlaced);
        assert_eq!((vi.color.matrix, vi.color.primaries, vi.color.transfer), (Some(9), Some(9), Some(16)));
        assert!(!vi.color.full_range);
        assert_eq!(v.seconds, Some(2.002));
        assert_eq!(i.streams[1].lang, "jpn");
        assert_eq!(i.streams[1].title, "Japanese 2.0");
        assert_eq!(i.streams[1].channels, 1);
        assert!(!i.streams[1].default);
        assert!(i.streams[2].default && i.streams[2].forced);
    }

    #[test]
    fn guessed_lengths() {
        let said = "[in#0/aac @ 000001b5] Estimating duration from bitrate, this may be inaccurate
Input #0, aac, from 'a.aac':
  Duration: 00:00:04.16, bitrate: 68 kb/s
";
        assert!(parse_ffmpeg(said).estimated);
        assert!(!parse_ffmpeg(HDR).estimated);
    }

    #[test]
    fn packets_end() {
        let said = "#software: Lavf
#tb 0: 1/1000
#codec_id 0: subrip
0,       1000,       1000,     2000,        2, 0x013900d1
0,       5000,       5000,    85500,        3, 0x027d0140
0,      10000,      10000,     1000,        1, 0x00780078
";
        assert_eq!(framecrc_end(said.lines()), 90.5);
        assert_eq!(framecrc_end("".lines()), 0.0);
    }

    #[test]
    fn rich_file() {
        let i = parse_ffmpeg(RICH);
        assert_eq!(i.start, 0.5);
        assert_eq!(i.chapters, 1);
        assert_eq!(i.attachments, 1);
        assert_eq!(i.streams.len(), 4);
        let v = i.streams[0].video.as_ref().unwrap();
        assert!(v.interlaced);
        assert_eq!(v.dar, Some((64, 27)));
        assert_eq!(v.fps, Some((25, 1)));
        assert_eq!(i.streams[1].channels, 6);
        assert_eq!(i.streams[2].kind, Some(Kind::Subtitle));
        assert_eq!(i.streams[2].codec, "subrip");
        let pic = &i.streams[3];
        assert!(pic.attached_pic);
        assert!(pic.video.as_ref().unwrap().color.full_range);
    }

    #[test]
    fn a_quarter_turn_swaps_the_size_and_the_aspect() {
        let turned = |name: &str, degrees: &str| {
            let text = format!(
                "Input #0, mov,mp4,m4a,3gp,3g2,mj2, from 'turned.mp4':
  Duration: 00:00:01.00, start: 0.000000, bitrate: 100 kb/s
  Stream #0:0[0x1](und): Video: h264 (High) (avc1 / 0x31637661), yuv420p(progressive), 720x480 [SAR 8:9 DAR 4:3], 90 kb/s, 25 fps, 25 tbr, 12800 tbn (default)
    Metadata:
      handler_name    : VideoHandler
    Side data:
      {name}: rotation of {degrees} degrees
"
            );
            let v = parse_ffmpeg(&text).streams[0].video.clone().unwrap();
            (v.width, v.height, v.dar)
        };
        for degrees in ["-90.00", "90.00", "270.00", "-270.00", "89.99"] {
            assert_eq!(turned("Display Matrix", degrees), (480, 720, Some((3, 4))), "{degrees}");
        }
        assert_eq!(turned("displaymatrix", "-90.00"), (480, 720, Some((3, 4))));
        for degrees in ["180.00", "-180.00", "0.00", "45.00"] {
            assert_eq!(turned("Display Matrix", degrees), (720, 480, Some((4, 3))), "{degrees}");
        }
    }

    #[test]
    fn colour_forms() {
        let (n, c, il) = parse_pix("yuv420p(tv, bt709, progressive)");
        assert_eq!(n, "yuv420p");
        assert_eq!((c.matrix, c.primaries, c.transfer), (Some(1), Some(1), Some(1)));
        assert!(!il);
        let (_, c, il) = parse_pix("gbrp10le(pc, gbr/bt709/iec61966-2-1, tb)");
        assert!(c.rgb && c.full_range && il);
        assert_eq!((c.matrix, c.primaries, c.transfer), (Some(0), Some(1), Some(13)));
        let (_, c, _) = parse_pix("yuv420p(tv, bt470bg/unknown/unknown)");
        assert_eq!((c.matrix, c.primaries, c.transfer), (Some(5), None, None));
        let (_, c, il) = parse_pix("yuv420p");
        assert_eq!(c, Color::default());
        assert!(!il);
    }

    #[test]
    fn hdr_text() {
        let mut c = Color::default();
        parse_side_data(
            "side data - Mastering display metadata: has_primaries:1 has_luminance:1 r(0.6800,0.3200) g(0.2650,0.6900) b(0.1500 0.0600) wp(0.3127, 0.3290) min_luminance=0.000100, max_luminance=1000.000000",
            &mut c,
        );
        parse_side_data("side data - Content light level metadata: MaxCLL=1000, MaxFALL=400", &mut c);
        let m = c.mastering.unwrap();
        assert_eq!((m.r, m.g, m.b, m.white), ((0.68, 0.32), (0.265, 0.69), (0.15, 0.06), (0.3127, 0.329)));
        assert_eq!((m.min, m.max), (0.0001, 1000.0));
        assert_eq!(c.cll, Some((1000, 400)));
        let mut c = Color::default();
        parse_side_data("Mastering Display Metadata, has_primaries:1 has_luminance:1 r(0.6800,0.3200) g(0.2650,0.6900) b(0.1500,0.0600) wp(0.3127,0.3290) min_luminance=0.0050, max_luminance=4000", &mut c);
        assert_eq!(c.mastering.unwrap().max, 4000.0);
    }

    #[test]
    fn dovi() {
        let t = "Input #0, mov,mp4, from 'x.mp4':
  Duration: 00:00:01.00, start: 0.000000, bitrate: 1 kb/s
  Stream #0:0[0x1](und): Video: hevc (Main 10), yuv420p10le(tv, bt2020nc/bt2020/smpte2084), 320x180, 24 fps, 24 tbr, 24k tbn (default)
    Side data:
      DOVI configuration record: version: 1.0, profile: 5, level: 6, rpu flag: 1, el flag: 0, bl flag: 1, compatibility id: 0, compression: 0
";
        let i = parse_ffmpeg(t);
        assert_eq!(i.streams[0].video.as_ref().unwrap().dovi_profile, Some(5));
        assert!(i.streams[0].default);

        for (rpu, el, bl, compat, usable) in [(1, 0, 1, 1, true), (1, 1, 1, 6, true), (1, 0, 1, 4, true), (0, 0, 1, 1, false), (1, 1, 0, 0, false)] {
            let t = t.replace("rpu flag: 1, el flag: 0, bl flag: 1, compatibility id: 0", &format!("rpu flag: {rpu}, el flag: {el}, bl flag: {bl}, compatibility id: {compat}"));
            let v = parse_ffmpeg(&t).streams.remove(0).video.unwrap();
            assert_eq!((v.dovi_compat, v.dovi_usable), (Some(compat), usable), "{t}");
        }
    }

    #[test]
    fn mp4_titles_and_languages() {
        let t = "Input #0, mov,mp4,m4a,3gp,3g2,mj2, from 'x.mp4':
  Duration: 00:00:01.04, start: 0.000000, bitrate: 287 kb/s
  Stream #0:0[0x1](und): Video: h264 (High) (avc1 / 0x31637661), yuv420p(progressive), 320x180 [SAR 1:1 DAR 16:9], 30 fps, 30 tbr, 15360 tbn (default)
    Metadata:
      handler_name    : VideoHandler
  Stream #0:1[0x2](por): Audio: aac (LC) (mp4a / 0x6134706D), 44100 Hz, stereo, fltp, 130 kb/s (default)
    Metadata:
      handler_name    : Portuguese track
  Stream #0:2[0x3](eng): Subtitle: mov_text (text / 0x74786574), 0 kb/s (forced)
    Metadata:
      handler_name    : SubtitleHandler
";
        let i = parse_ffmpeg(t);
        assert_eq!(i.streams[0].title, "");
        assert_eq!(i.streams[1].title, "Portuguese track");
        assert_eq!(i.streams[1].lang, "por");
        assert_eq!(i.streams[1].channels, 2);
        assert_eq!(i.streams[2].codec, "mov_text");
        assert!(i.streams[2].forced);
        assert_eq!(i.streams[0].video.as_ref().unwrap().fps, Some((30, 1)));
    }

    #[test]
    fn subtitle_canvases() {
        let t = "Input #0, matroska,webm, from 'x.mkv':
  Stream #0:0: Subtitle: hdmv_pgs_subtitle (pgssub), 1920x1080, start 1.0
  Stream #0:1: Subtitle: dvd_subtitle (dvdsub), 720x576 (default)
  Stream #0:2: Subtitle: dvb_subtitle (dvbsub)
";
        let i = parse_ffmpeg(t);
        assert_eq!(i.streams.iter().map(|s| s.canvas).collect::<Vec<_>>(), [Some((1920, 1080)), Some((720, 576)), None]);
        assert!(i.streams[1].default);
    }

    #[test]
    fn fps_snapping() {
        assert_eq!(snap_fps(23.98), Some((24000, 1001)));
        assert_eq!(snap_fps(29.97), Some((30000, 1001)));
        assert_eq!(snap_fps(59.94), Some((60000, 1001)));
        assert_eq!(snap_fps(119.88), Some((120000, 1001)));
        assert_eq!(snap_fps(25.0), Some((25, 1)));
        assert_eq!(snap_fps(12.5), Some((25, 2)));
        assert_eq!(snap_ns(41708333), Some((24000, 1001)));
        assert_eq!(snap_fps(0.0), None);
    }

    #[test]
    fn a_held_picture_does_not_lower_the_rate() {
        let of = |avg: f64, tbr: f64| steady_fps(snap_fps(avg).unwrap(), snap_fps(tbr));
        assert_eq!(of(23.15, 25.0), (25, 1));
        assert_eq!(of(29.6, 29.97), (30000, 1001));
        assert_eq!(of(23.98, 24.0), (24000, 1001)); // a standard average stays
        assert_eq!(of(24.0, 25.0), (24, 1));
        assert_eq!(of(24.7, 29.97), snap_fps(24.7).unwrap()); // mixed rates
        assert_eq!(of(23.15, 1000.0), snap_fps(23.15).unwrap());
        assert_eq!(steady_fps((25, 2), None), (25, 2));
    }

    #[test]
    fn mkvmerge_fps_needs_ffmpeg_to_agree() {
        assert!(fps_agree(Some((25, 1)), (25, 1)));
        assert!(fps_agree(Some((24000, 1001)), (24, 1))); // 0.1%
        assert!(!fps_agree(Some((25, 1)), (50, 1))); // field duration
        assert!(!fps_agree(Some((24, 1)), (1000, 1))); // VFR
        assert!(fps_agree(None, (25, 1)));
    }

    #[test]
    fn channel_names() {
        for (l, n) in [("mono", 1), ("stereo", 2), ("5.1(side)", 6), ("7.1", 8), ("5.1.4", 10), ("6 channels", 6), ("2.1", 3), ("quad", 4), ("what", 0)] {
            assert_eq!(channels_of(l), n, "{l}");
        }
    }

    #[test]
    fn languages_are_untrusted() {
        assert_eq!(clean_lang("eng"), "eng");
        assert_eq!(clean_lang("pt-br"), "pt-BR");
        assert_eq!(clean_lang("zh-hant-tw"), "zh-Hant-TW");
        assert_eq!(clean_lang("zh-Hant-TW-x-private"), "zh-Hant-TW");
        assert_eq!(clean_lang("e"), "und");
        assert_eq!(clean_lang("en us"), "und");
        assert_eq!(clean_lang("--language"), "und");
        assert_eq!(clean_lang("en;rm"), "und");
        assert_eq!(clean_lang(""), "und");
    }

    #[test]
    fn counts_in_the_tags() {
        let said = "  Metadata:\n    NUMBER_OF_FRAMES: 9\n  Stream #0:0: Video: h264\n      Metadata:\n        NUMBER_OF_FRAMES: 24\n        _STATISTICS_TAGS: BPS NUMBER_OF_FRAMES\n\
                      Stream #0:1(eng): Audio: aac\n  Stream #0:2: Subtitle: ass\n        NUMBER_OF_FRAMES-eng: 3\n";
        assert_eq!(parse_counts(said), [Some(24), None, Some(3)]);
    }

    #[test]
    fn mkvmerge_json() {
        let j = r#"{"attachments":[{"id":3,"file_name":"..\\x.ttf","size":4}],"chapters":[{"num_entries":2}],
          "container":{"supported":true,"type":"Matroska"},
          "tracks":[{"id":0,"type":"video","codec":"HEVC","properties":{"default_duration":41708333,"tag_number_of_frames":"48","language":"und"}},
                    {"id":1,"type":"audio","codec":"AAC","properties":{"language":"jpn","language_ietf":"ja","default_track":true,"track_name":"A"}},
                    {"id":2,"type":"buttons","codec":"x","properties":{}}]}"#;
        let m = parse_mkvmerge(j).unwrap();
        assert!(m.matroska && m.supported);
        assert_eq!(m.tracks.len(), 3);
        assert_eq!(m.tracks[0].frames, Some(48));
        assert_eq!(m.tracks[0].default_duration, Some(41708333));
        assert_eq!(m.tracks[1].lang, "ja");
        assert!(m.tracks[1].default);
        assert_eq!(m.tracks[2].kind, None);
        assert_eq!(m.attachments, vec![MkAttachment { id: 3, name: "..\\x.ttf".into() }]);
        assert_eq!(m.chapters, 2);
        assert!(parse_mkvmerge("not json").is_err());
    }
}
