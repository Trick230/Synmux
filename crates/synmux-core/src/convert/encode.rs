// Argument builders for every tool. Pure functions: no process is started here.
use std::ffi::OsString;
use std::path::Path;

use crate::convert::burned;
use crate::convert::chunk;
use crate::convert::trim::{Cut, Range};
use crate::filters::filter;
use crate::media::model::{AudioCodec, Color, Content, Deint, Kind, Mastering, Mode, Options, Rate, RateMode, Rotate, Track, VideoCodec, VideoInfo, VideoOptions, Volume};
use crate::convert::quality;
use crate::tools;

fn os(s: &str) -> OsString {
    OsString::from(s)
}

/// Splits like a shell: spaces separate, "double" and 'single' quotes group, a backslash is plain
/// (Windows paths).
pub fn split_args(s: &str) -> Vec<String> {
    let (mut out, mut cur, mut quote, mut has) = (Vec::new(), String::new(), None::<char>, false);
    for c in s.chars() {
        match quote {
            Some(q) if c == q => quote = None,
            Some(_) => cur.push(c),
            None if c == '"' || c == '\'' => {
                quote = Some(c);
                has = true;
            }
            None if c.is_whitespace() => {
                if has || !cur.is_empty() {
                    out.push(std::mem::take(&mut cur));
                    has = false;
                }
            }
            None => cur.push(c),
        }
    }
    if has || !cur.is_empty() {
        out.push(cur);
    }
    out
}

// ---------- video ----------

/// The colour the encoder is told about, after the decoder has converted: RGB becomes BT.709 limited.
pub fn effective_color(v: &VideoInfo) -> Color {
    let mut c = v.color.clone();
    if c.rgb {
        c.matrix = Some(1);
        c.primaries = c.primaries.or(Some(1));
        c.transfer = c.transfer.or(Some(1));
        c.rgb = false;
    }
    c.full_range = false;
    c
}

/// The same once HDR was made SDR.
pub fn sdr_color() -> Color {
    Color { primaries: Some(1), transfer: Some(1), matrix: Some(1), ..Color::default() }
}

/// Makes PQ or HLG pictures of `color` BT.709 with white at 203 nits, on the graphics card (`card`) or the processor;
/// `ten_bit`: what comes out.
pub fn tone_filters(card: bool, color: &Color, ten_bit: bool) -> String {
    // y4m does not carry them
    let matrix = match color.matrix {
        Some(0 | 11 | 12) => None, // the filters refuse these
        Some(10) if !card => None, // and zscale this one
        n => n.and_then(matrix_name),
    };
    let matrix = matrix.unwrap_or("bt2020nc");
    let primaries = color.primaries.and_then(prim_name).unwrap_or("bt2020");
    let transfer = color.transfer.and_then(transfer_name).unwrap_or("smpte2084");
    let pix = if ten_bit { "yuv420p10" } else { "yuv420p" };
    let to = if card {
        format!("libplacebo=colorspace=bt709:color_primaries=bt709:color_trc=bt709:range=tv:format={pix}:tonemapping=mobius")
    } else {
        // the peak is 1000 nits over 203: brighter is clipped, and the curve is near the card's
        format!("zscale=t=linear:npl=203,format=gbrpf32le,zscale=p=bt709,tonemap=mobius:desat=0:peak=4.93,zscale=t=bt709:m=bt709:r=tv:d=error_diffusion,format={pix}")
    };
    format!("setparams=colorspace={matrix}:color_primaries={primaries}:color_trc={transfer}:range=tv,{to}")
}

/// Puts the pictures from stdin through `filters` to stdout.
pub fn tone_args(filters: &str, (num, den): (u32, u32)) -> Vec<OsString> {
    let mut a = Vec::new();
    push(&mut a, &["-hide_banner", "-loglevel", "error", "-nostdin", "-progress", "pipe:2", "-nostats", "-f", "yuv4mpegpipe", "-i", "pipe:0"]);
    push(&mut a, &["-vf", filters, "-r", &format!("{num}/{den}")]);
    push(&mut a, Y4M);
    a
}

/// The filters every reading of a track goes through, so that all of them see the same pictures.
fn filters(v: &VideoInfo) -> Vec<String> {
    let mut vf: Vec<String> = Vec::new();
    if v.bwdif {
        vf.push("bwdif=mode=send_frame:deint=all".into());
    }
    if v.width % 2 == 1 || v.height % 2 == 1 {
        vf.push("crop=trunc(iw/2)*2:trunc(ih/2)*2".into());
    }
    match v.turn {
        Rotate::Off => {}
        Rotate::Right => vf.push("transpose=clock".into()),
        Rotate::Half => vf.extend(["hflip".into(), "vflip".into()]),
        Rotate::Left => vf.push("transpose=cclock".into()),
        Rotate::FlipH => vf.push("hflip".into()),
        Rotate::FlipV => vf.push("vflip".into()),
    }
    let unmark = || v.unmark.then(|| "setparams=field_mode=prog".to_string());
    // field by field is only possible with whole 4:2:0 fields, and after a quarter turn the fields are no longer lines
    let fields = v.interlaced && (v.height & !1) % 4 == 0 && !matches!(v.turn, Rotate::Right | Rotate::Left);
    vf.extend(unmark().filter(|_| !fields));
    let mut scale: Vec<&str> = Vec::new();
    if v.color.rgb {
        scale.push("out_color_matrix=bt709");
    }
    if v.color.rgb || v.color.full_range {
        scale.push("out_range=tv");
    }
    if fields {
        // pictures marked interlaced: each field's colour is reduced to 4:2:0 by itself
        scale.push("interl=-1");
    }
    if !scale.is_empty() {
        vf.push(format!("scale={}", scale.join(":")));
    }
    vf.extend(unmark().filter(|_| fields));
    vf
}

/// A video track as the encoder will get it.
pub struct Source<'a> {
    pub path: &'a Path,
    pub index: u32,
    pub info: &'a VideoInfo,
    pub ten_bit: bool,
    pub fps: (u32, u32),
    /// The kept part; seek times then count from its first picture.
    pub range: Option<Range>,
    /// Seconds the track starts after its container, where ffmpeg would not keep that; else 0.
    pub delay: f64,
}

impl Source<'_> {
    fn input(&self, seek: Option<f64>) -> Vec<OsString> {
        let Some(r) = self.range else { return self.opened(seek, false) };
        match seek {
            None if !r.seeks => self.opened(None, true),
            t => {
                let at = r.seek(self.fps, t.unwrap_or(0.0)).0;
                self.opened((at > 1e-9).then_some(at), false)
            }
        }
    }

    fn opened(&self, seek: Option<f64>, copyts: bool) -> Vec<OsString> {
        let mut a: Vec<OsString> = Vec::new();
        push(&mut a, &["-hide_banner", "-loglevel", "error", "-nostdin", "-progress", "pipe:2", "-nostats"]);
        if let Some(t) = seek {
            push(&mut a, &["-ss", &format!("{t:.6}")]);
        }
        if copyts {
            push(&mut a, &["-copyts"]);
        }
        push(&mut a, &["-i"]);
        a.push(self.path.as_os_str().to_owned());
        delay_input(&mut a, self.delay);
        a
    }

    /// The filters that make the range's first picture the one at time 0; `seek` as for `input`.
    fn cut_filters(&self, seek: Option<f64>) -> Vec<String> {
        let Some(r) = self.range else { return Vec::new() };
        let t = seek.unwrap_or(0.0);
        let (at, offset) = r.seek(self.fps, t);
        // a picture held over the start is the one at time 0
        let zero = |x: f64| if t == 0.0 && r.held > 0.0 { format!("setpts=max(PTS-{x:.6}/TB\\,0)") } else { format!("setpts=PTS-{x:.6}/TB") };
        if seek.is_none() && !r.seeks {
            vec![format!("trim=start={:.6}", r.origin + at), zero(r.origin + r.start)]
        } else {
            vec![zero(offset)]
        }
    }

    fn picture_filters(&self, seek: Option<f64>) -> Vec<String> {
        let mut vf = self.cut_filters(seek);
        vf.extend(filters(self.info));
        vf
    }

    /// How many pictures the range has; None: no limit.
    pub fn limit(&self) -> Option<u64> {
        self.range.and_then(|r| r.frames(self.fps))
    }

    /// `frames`, but no more than the range has from `seek` on.
    fn inside(&self, seek: f64, frames: u64) -> u64 {
        let skipped = (seek * self.fps.0 as f64 / self.fps.1 as f64).round() as u64;
        self.limit().map_or(frames, |n| frames.min(n.saturating_sub(skipped).max(1)))
    }

    /// The seek for the picture `first`, as a scan with `phase` counted it.
    pub fn seek_of(&self, first: u64, phase: f64) -> Option<f64> {
        let fps = self.fps.0 as f64 / self.fps.1 as f64;
        match self.range {
            Some(_) => (first > 0).then(|| first as f64 / fps),
            None => chunk::seek_to(first, phase, fps),
        }
    }

    /// The whole track, or its range, to stdout.
    pub fn decode_args(&self) -> Vec<OsString> {
        let mut a = self.input(None);
        self.output(&mut a, &self.picture_filters(None), self.limit(), Y4M);
        a
    }

    fn output(&self, a: &mut Vec<OsString>, vf: &[String], frames: Option<u64>, to: &[&str]) {
        push(a, &["-map", &format!("0:{}", self.index), "-an", "-sn", "-dn"]);
        if !vf.is_empty() {
            push(a, &["-vf", &vf.join(",")]);
        }
        let pix = if self.ten_bit { "yuv420p10le" } else { "yuv420p" };
        push(a, &["-pix_fmt", pix, "-fps_mode", "cfr", "-r", &format!("{}/{}", self.fps.0, self.fps.1)]);
        if let Some(n) = frames {
            push(a, &["-frames:v", &n.to_string()]);
        }
        push(a, to);
    }

    /// `frames` pictures from `seek` on (None: from the start) to stdout.
    pub fn sample_args(&self, seek: Option<f64>, frames: u64) -> Vec<OsString> {
        let mut a = self.input(seek);
        let frames = self.inside(seek.unwrap_or(0.0), frames);
        self.output(&mut a, &self.picture_filters(seek), Some(frames), Y4M);
        a
    }

    /// A chunk's filters. `seek` is `chunk::LEAD` of a frame before its first picture: that is taken off again.
    fn chunk_filters(&self, seek: Option<f64>) -> Vec<String> {
        let mut vf = self.picture_filters(seek);
        if seek.is_some() && self.range.is_none() {
            vf.push(format!("setpts=PTS-{}*{}/{}/TB", chunk::LEAD, self.fps.1, self.fps.0));
        }
        vf
    }

    /// The same for a chunk, with one checksum per picture in the file `crc`.
    pub fn chunk_args(&self, seek: Option<f64>, frames: u64, crc: &str) -> Vec<OsString> {
        let vf = self.chunk_filters(seek);
        let mut a = self.input(seek);
        self.output(&mut a, &vf, Some(frames), Y4M);
        self.output(&mut a, &vf, Some(frames), &["-c:v", "rawvideo", "-f", "framecrc", crc]);
        a
    }

    /// Only the checksums of a chunk's first `frames` pictures.
    pub fn probe_args(&self, seek: Option<f64>, frames: u64, crc: &str) -> Vec<OsString> {
        let mut a = self.input(seek);
        self.output(&mut a, &self.chunk_filters(seek), Some(frames), &["-c:v", "rawvideo", "-f", "framecrc", crc]);
        a
    }

    /// The whole track: one checksum per picture in `crc`, and the time and scene change of each source
    /// picture in `cuts`, from a small copy that leaves the checksummed pictures alone.
    pub fn scan_args(&self, crc: &str, cuts: &str) -> Vec<OsString> {
        let mut a = self.input(None);
        self.output(&mut a, &self.picture_filters(None), self.limit(), &["-c:v", "rawvideo", "-f", "framecrc", crc]);
        push(&mut a, &["-map", &format!("0:{}", self.index), "-an", "-sn", "-dn", "-vf"]);
        let mut vf = self.cut_filters(None);
        vf.push(format!("scale=640:-2,scdet,metadata=mode=print:file={cuts}"));
        push(&mut a, &[&vf.join(","), "-fps_mode", "passthrough"]);
        if let Some(n) = self.limit() {
            push(&mut a, &["-frames:v", &n.to_string()]);
        }
        push(&mut a, &["-f", "null", "-"]);
        a
    }

    /// The black borders of 24 pictures from `seek` on, as metadata in the file `to`.
    pub fn crop_args(&self, seek: f64, to: &str) -> Vec<OsString> {
        let mut a = self.input(Some(seek));
        let mut vf = self.picture_filters(Some(seek));
        vf.push(format!("cropdetect=limit=0.094:round=2:reset=0,metadata=mode=print:file={to}"));
        push(&mut a, &["-map", &format!("0:{}", self.index), "-an", "-sn", "-dn", "-vf", &vf.join(","), "-frames:v", &self.inside(seek, 24).to_string(), "-f", "null", "-"]);
        a
    }

    /// The time and size of each of the track's packets in the file `to`; nothing is decoded.
    pub fn packet_args(&self, to: &str) -> Vec<OsString> {
        let mut a = self.opened(None, self.range.is_some());
        push(&mut a, &["-map", &format!("0:{}", self.index), "-c", "copy", "-f", "framecrc", to]);
        a
    }
}

/// Gives the first input of ffmpeg's `args` back the `seconds` it starts late.
pub fn delay_input(args: &mut Vec<OsString>, seconds: f64) {
    if let Some(at) = args.iter().position(|x| x == "-i").filter(|_| seconds > 0.0) {
        args.splice(at..at, ["-itsoffset".into(), format!("{seconds:.6}").into()]);
    }
}

const Y4M: &[&str] = &["-f", "yuv4mpegpipe", "-strict", "-1", "pipe:1"];

/// Stores the pictures arriving on stdin losslessly in `out`.
pub fn ffv1_args(out: &str) -> Vec<OsString> {
    let mut a = Vec::new();
    push(&mut a, &["-hide_banner", "-loglevel", "error", "-nostdin", "-f", "yuv4mpegpipe", "-i", "pipe:0"]);
    push(&mut a, &["-c:v", "ffv1", "-level", "3", "-g", "1", out]);
    a
}

/// The subtitles drawn onto the pictures. The names are relative to the temporary folder, where the process runs.
#[derive(Clone, Default)]
pub struct Burn {
    pub file: String,
    /// The folder `fonts` holds the files' own fonts.
    pub fonts: bool,
    /// What the encode's time 0 is in the subtitle file's own clock, in seconds.
    pub zero: f64,
    /// None: text.
    pub pictures: Option<Pictures>,
    /// The picture before the crop and where the output is in it: width, height, x, y. None: the output itself.
    pub full: Option<(u32, u32, u32, u32)>,
    /// Styled text: burn.signs.ass is drawn on the full picture, before `file`.
    pub signs: bool,
    /// Styled text: `file` has no lines left.
    pub only_signs: bool,
    /// The video's transfer, when it is PQ or HLG.
    pub hdr: Option<u8>,
    /// Picture subtitles whose halves move apart: overlay's x and y for the upper, then the lower one.
    pub moves: Option<[String; 4]>,
    /// `tone_filters` that the video goes through first.
    pub tone: Option<String>,
}

/// Subtitles that are pictures themselves. Times are in the subtitle file's own clock.
#[derive(Clone)]
pub struct Pictures {
    /// The size they were made for, when known.
    pub canvas: Option<(u32, u32)>,
    /// A DVD's that says no size, for a video of NTSC's height.
    pub ntsc: bool,
    /// The time of the file's first packet.
    pub first: f64,
    /// When the reading may begin, sorted; empty: always from the beginning.
    pub starts: Vec<f64>,
}

/// What is added to a picture's time before picture subtitles are looked up: Matroska rounds a line's start to 1 ms,
/// up to 0.5 ms after the picture it starts on.
const PICTURE_SHIFT: f64 = 0.0006;

/// The size pictures made for `canvas` are drawn in on a video of `width`x`height`, and where.
fn placed(canvas: Option<(u32, u32)>, width: u32, height: u32, dar: Option<(u32, u32)>) -> (u32, u32, i32, i32) {
    // SD subtitles have the pixels' shape of their own video
    let Some((cw, ch)) = canvas.filter(|c| c.1 > 576) else { return (width, height, 0, 0) };
    // in square pixels: covering the picture, centred
    let shown = dar.map_or(width as f64, |(n, d)| height as f64 * n as f64 / d as f64);
    let scale = (shown / cw as f64).max(height as f64 / ch as f64);
    let size = |v: f64, full: u32| {
        let v = (v / 2.0).round() as u32 * 2;
        if v.abs_diff(full) <= 2 { full } else { v }
    };
    let (w, h) = (size(cw as f64 * scale * width as f64 / shown, width), size(ch as f64 * scale, height));
    let at = |full: u32, v: u32| ((full as i32 - v as i32) / 4 * 2).min(0);
    (w, h, at(width, w), at(height, h))
}

impl Burn {
    /// The size picture subtitles made for `canvas` are drawn in on the output, and where.
    pub fn drawn(&self, canvas: Option<(u32, u32)>, width: u32, height: u32, dar: Option<(u32, u32)>) -> (u32, u32, i32, i32) {
        let Some((fw, fh, left, top)) = self.full else { return placed(canvas, width, height, dar) };
        let (w, h, x, y) = placed(canvas, fw, fh, burned::full_dar(dar, (width, height), (fw, fh)));
        (w, h, x - left as i32, y - top as i32)
    }

    /// Draws on the pictures from stdin to stdout; `first`: the number of the first one in the encode. The times come
    /// from the pictures' numbers, so that a chunk or a sample gets what the whole encode gets.
    pub fn burn_args(&self, first: u64, fps: (u32, u32), color: &Color, width: u32, height: u32, dar: Option<(u32, u32)>, ten_bit: bool) -> Vec<OsString> {
        let (num, den) = fps;
        let shift = if self.pictures.is_some() { PICTURE_SHIFT } else { 0.0002 };
        let mut vf = format!("settb=1/90000,setpts=((N+{first})*{den}/{num}+{shift}+{:.6})/TB", self.zero);
        if let Some(tone) = &self.tone {
            // before the times are changed: libplacebo fails on large ones
            vf = format!("{tone},{vf}");
        }
        let mut a = Vec::new();
        // only at this level does libass say which font it used
        push(&mut a, &["-hide_banner", "-loglevel", "info", "-nostdin", "-progress", "pipe:2", "-nostats", "-f", "yuv4mpegpipe", "-i", "pipe:0"]);
        if let Some(p) = &self.pictures {
            // ffmpeg adds the file's start time, when it has one, to -ss: without `first` taken off, it would seek too far
            let t0 = first as f64 * den as f64 / num as f64 + self.zero;
            if let Some(at) = p.starts.iter().rfind(|&&s| s <= t0 + PICTURE_SHIFT).map(|s| s - 0.1 - p.first).filter(|&x| x > 0.0) {
                push(&mut a, &["-ss", &format!("{at:.6}")]);
            }
            if p.ntsc {
                push(&mut a, &["-canvas_size", "720x480"]);
            }
            // the same matrix is said of both, so that the video's colours are not converted
            let same = color.matrix.and_then(matrix_name).unwrap_or("unknown");
            let into = match color.matrix {
                Some(1 | 4..=7 | 9) => same,
                Some(10..=14) => "bt2020nc",
                _ if height > 576 => "bt709",
                _ => "smpte170m",
            };
            let (pix, out) = if ten_bit { ("yuva420p10le", "yuv420p10") } else { ("yuva420p", "yuv420") };
            let (w, h, x, y) = self.drawn(p.canvas, width, height, dar);
            let hdr = self.hdr.map(burned::hdr_filters).unwrap_or_default();
            let over = match &self.moves {
                None => format!("[v][s]overlay={x}:{y}:eof_action=pass:format={out}"),
                Some([ux, uy, lx, ly]) => {
                    let half = h / 4 * 2;
                    format!(
                        "[s]split[a][b];[a]crop=iw:{half}:0:0[u];[b]crop=iw:{}:0:{half}[l];\
                         [v][u]overlay={ux}:{uy}:eof_action=pass:format={out}[w];[w][l]overlay={lx}:{ly}:eof_action=pass:format={out}",
                        h - half
                    )
                }
            };
            let graph = format!(
                "[0:v]{vf},setparams=colorspace={same}[v];[1:s]{hdr}scale={w}:{h}:out_color_matrix={into}:out_range=tv,format={pix},setparams=colorspace={same}[s];\
                 {over},setpts=N*{den}/{num}/TB[o]"
            );
            push(&mut a, &["-copyts", "-i", &self.file, "-filter_complex", &graph, "-map", "[o]"]);
        } else {
            // y4m does not carry the matrix
            if let Some(m) = color.matrix.and_then(matrix_name) {
                vf += &format!(",setparams=colorspace={m}");
            }
            let fonts = if self.fonts { ":fontsdir=fonts" } else { "" };
            // text without styles is in Matroska, which keeps its milliseconds; `ass` reads only scripts
            if self.file.ends_with(".mkv") {
                vf += &format!(",subtitles={}", self.file);
                // the letters are not to be stretched with pixels that are not square
                if let Some((n, d)) = dar {
                    vf += &format!(":original_size={}x{height}", (height as f64 * n as f64 / d as f64).round());
                }
                vf += fonts;
                if let Some(t) = self.hdr {
                    vf += &format!(":force_style='PrimaryColour=&H00{:06X}'", burned::hdr_bgr(0xff_ffff, t));
                }
            } else {
                // signs stay on what they label: drawn on the picture as it was before the crop
                if let Some((fw, fh, x, y)) = self.full.filter(|_| self.signs) {
                    vf += &format!(",pad={fw}:{fh}:{x}:{y},ass=burn.signs.ass{fonts},crop={width}:{height}:{x}:{y}");
                }
                if !self.only_signs {
                    vf += &format!(",ass={}{fonts}", self.file);
                }
            }
            vf += &format!(",setpts=N*{den}/{num}/TB");
            push(&mut a, &["-vf", &vf]);
        }
        // the graph's own guess at the rate is wrong at 119.88: pictures would be repeated
        push(&mut a, &["-r", &format!("{num}/{den}")]);
        push(&mut a, Y4M);
        a
    }
}

/// The file extension the encoder's output has.
pub fn video_ext(c: VideoCodec) -> &'static str {
    match c {
        VideoCodec::X264 | VideoCodec::NvencH264 | VideoCodec::AmfH264 | VideoCodec::QsvH264 | VideoCodec::VtH264 => "264",
        VideoCodec::X265 | VideoCodec::NvencHevc | VideoCodec::AmfHevc | VideoCodec::QsvHevc | VideoCodec::VtHevc => "265",
        VideoCodec::SvtAv1 | VideoCodec::NvencAv1 | VideoCodec::AmfAv1 | VideoCodec::QsvAv1 => "ivf",
        VideoCodec::Copy => "",
    }
}

fn prim_name(n: u8) -> Option<&'static str> {
    Some(match n {
        1 => "bt709",
        4 => "bt470m",
        5 => "bt470bg",
        6 => "smpte170m",
        7 => "smpte240m",
        8 => "film",
        9 => "bt2020",
        10 => "smpte428",
        11 => "smpte431",
        12 => "smpte432",
        _ => return None,
    })
}

fn transfer_name(n: u8) -> Option<&'static str> {
    Some(match n {
        1 => "bt709",
        4 => "bt470m",
        5 => "bt470bg",
        6 => "smpte170m",
        7 => "smpte240m",
        8 => "linear",
        9 => "log100",
        10 => "log316",
        11 => "iec61966-2-4",
        12 => "bt1361e",
        13 => "iec61966-2-1",
        14 => "bt2020-10",
        15 => "bt2020-12",
        16 => "smpte2084",
        17 => "smpte428",
        18 => "arib-std-b67",
        _ => return None,
    })
}

fn matrix_name(n: u8) -> Option<&'static str> {
    Some(match n {
        0 => "gbr",
        1 => "bt709",
        4 => "fcc",
        5 => "bt470bg",
        6 => "smpte170m",
        7 => "smpte240m",
        8 => "ycgco",
        9 => "bt2020nc",
        10 => "bt2020c",
        11 => "smpte2085",
        12 => "chroma-derived-nc",
        13 => "chroma-derived-c",
        14 => "ictcp",
        _ => return None,
    })
}

/// "G(x,y)B(x,y)R(x,y)WP(x,y)L(max,min)" with chromaticities in steps of 0.00002 and luminance in 0.0001 cd/m2
/// (x264, x265, NVEncC).
fn mastering_int(m: &Mastering) -> String {
    let c = |v: f64| (v * 50000.0).round() as i64;
    let l = |v: f64| (v * 10000.0).round() as i64;
    format!(
        "G({},{})B({},{})R({},{})WP({},{})L({},{})",
        c(m.g.0),
        c(m.g.1),
        c(m.b.0),
        c(m.b.1),
        c(m.r.0),
        c(m.r.1),
        c(m.white.0),
        c(m.white.1),
        l(m.max),
        l(m.min)
    )
}

/// The same with plain numbers (SVT-AV1).
fn mastering_float(m: &Mastering) -> String {
    format!(
        "G({},{})B({},{})R({},{})WP({},{})L({},{})",
        m.g.0, m.g.1, m.b.0, m.b.1, m.r.0, m.r.1, m.white.0, m.white.1, m.max, m.min
    )
}

fn push(a: &mut Vec<OsString>, items: &[&str]) {
    a.extend(items.iter().map(|s| os(s)));
}

fn colour_named(a: &mut Vec<OsString>, c: &Color, prim: &str, trc: &str, mat: &str) {
    if let Some(n) = c.primaries.and_then(prim_name) {
        push(a, &[prim, n]);
    }
    if let Some(n) = c.transfer.and_then(transfer_name) {
        push(a, &[trc, n]);
    }
    if let Some(n) = c.matrix.and_then(matrix_name) {
        push(a, &[mat, n]);
    }
}

/// The user's extra arguments have a --tune of x264 or x265. Both apply it before every other option, so ours
/// would undo it.
fn own_tune(codec: VideoCodec, extra: &str) -> bool {
    match codec {
        VideoCodec::X264 => chunk::uses(extra, &["--tune"], &[]),
        VideoCodec::X265 => chunk::uses(extra, &["--tune"], &["-t"]),
        _ => false,
    }
}

/// 10 s of pictures: the longest run without a key frame.
fn max_keyint(fps: (u32, u32)) -> String {
    ((fps.0 as f64 / fps.1.max(1) as f64 * 10.0).round() as u32).max(1).to_string()
}

/// The encoder's fine tuning for a kind of content; only what does not undo a --tune when the user gave one (`tune`).
fn profile_args(codec: VideoCodec, content: Content, fps: (u32, u32), tune: bool) -> Vec<OsString> {
    let rate = fps.0 as f64 / fps.1.max(1) as f64;
    let (max, min) = (max_keyint(fps), (rate.round() as u32).max(1).to_string());
    let mut a = Vec::new();
    match codec {
        VideoCodec::X264 if tune => push(&mut a, &["--rc-lookahead", "60", "--keyint", &max, "--min-keyint", &min]),
        VideoCodec::X265 if tune => {
            push(&mut a, &["--no-sao", "--rd", "4", "--no-strong-intra-smoothing"]);
            push(&mut a, &["--rc-lookahead", "60", "--keyint", &max, "--min-keyint", &min]);
        }
        VideoCodec::X264 => {
            push(&mut a, &["--aq-mode", "3", "--rc-lookahead", "60", "--keyint", &max, "--min-keyint", &min]);
            push(&mut a, match content {
                Content::Anime => &["--no-mbtree", "--qcomp", "0.65", "--aq-strength", "0.7", "--bframes", "8", "--deblock", "-1:-1"],
                Content::Film => &["--aq-strength", "0.8", "--qcomp", "0.7", "--deblock", "-2:-2"],
                Content::Grain => &[
                    "--no-mbtree", "--qcomp", "0.7", "--aq-strength", "0.6", "--deblock", "-2:-2", "--no-dct-decimate", "--ipratio", "1.3",
                    "--pbratio", "1.2",
                ],
            });
        }
        VideoCodec::X265 => {
            push(&mut a, &["--no-sao", "--aq-mode", "3", "--qcomp", "0.7", "--rd", "4", "--no-strong-intra-smoothing"]);
            push(&mut a, &["--rc-lookahead", "60", "--keyint", &max, "--min-keyint", &min]);
            push(&mut a, match content {
                Content::Anime => &["--no-cutree", "--aq-strength", "0.7", "--deblock", "-1:-1"],
                Content::Film => &["--aq-strength", "0.8", "--deblock", "-2:-2"],
                Content::Grain => {
                    &["--no-cutree", "--aq-strength", "0.6", "--deblock", "-2:-2", "--rskip", "0", "--ipratio", "1.2", "--pbratio", "1.1"]
                }
            });
            push(&mut a, &["--psy-rd", "2.0", "--psy-rdoq", "1.5", "--bframes", "8", "--cbqpoffs", "-2", "--crqpoffs", "-2"]);
        }
        VideoCodec::SvtAv1 => {
            let (line, texture) = match content {
                Content::Anime => ("5", "4"),
                Content::Film => ("4", "5"),
                Content::Grain => ("3", "7"),
            };
            push(&mut a, &["--lineart-psy-bias", line, "--texture-psy-bias", texture]);
        }
        VideoCodec::NvencAv1 | VideoCodec::NvencHevc | VideoCodec::NvencH264 => {
            let h264 = codec == VideoCodec::NvencH264; // it has no UHQ tune and no temporal filter
            push(&mut a, &["--tune", if h264 { "hq" } else { "uhq" }, "--multipass", "2pass-full", "--lookahead", "32"]);
            push(&mut a, &["--lookahead-level", "3", "--aq", "--aq-temporal"]);
            if content == Content::Grain && !h264 {
                push(&mut a, &["--tf-level", "0"]); // the temporal filter removes grain
            }
        }
        VideoCodec::Copy
        | VideoCodec::AmfAv1
        | VideoCodec::AmfHevc
        | VideoCodec::AmfH264
        | VideoCodec::QsvAv1
        | VideoCodec::QsvHevc
        | VideoCodec::QsvH264
        | VideoCodec::VtH264
        | VideoCodec::VtHevc => {}
    }
    a
}

/// What runs an AMD or Intel encode: ffmpeg, or VCEEncC / QSVEncC. The other codecs have one program only.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Program {
    Ffmpeg,
    Rigaya,
}

/// The encoder's command line (without the program). The picture arrives on stdin as YUV4MPEG; the result goes
/// to `out`, a name relative to the encoder's working folder. `share`: what limits it when several run at once,
/// or NVENC's bitrate ceiling and average cap.
pub fn encoder_args(
    codec: VideoCodec,
    program: Program,
    vo: &VideoOptions,
    content: Content,
    color: &Color,
    fps: (u32, u32),
    share: &[String],
    out: &str,
) -> Vec<OsString> {
    let preset = codec.presets().get(vo.preset).copied().unwrap_or("medium");
    let ten_bit = vo.ten_bit && codec.ten_bit_ok();
    let depth = if ten_bit { "10" } else { "8" };
    let q = vo.quality.to_string();
    let extra = split_args(&vo.extra);
    let mut tuned = profile_args(codec, content, fps, own_tune(codec, &vo.extra));
    tuned.extend(share.iter().map(|s| os(s)));
    let mut a: Vec<OsString> = Vec::new();
    match codec {
        VideoCodec::X264 => {
            push(&mut a, &["--demuxer", "y4m", "--crf", &q, "--preset", preset, "--output-depth", depth, "--no-progress"]);
            colour_named(&mut a, color, "--colorprim", "--transfer", "--colormatrix");
            if let Some(m) = &color.mastering {
                push(&mut a, &["--mastering-display", &mastering_int(m)]);
            }
            if let Some((c, f)) = color.cll {
                push(&mut a, &["--cll", &format!("{c},{f}")]);
            }
            a.extend(tuned);
            a.extend(extra.iter().map(|s| os(s)));
            push(&mut a, &["-o", out, "-"]);
        }
        VideoCodec::X265 => {
            push(&mut a, &["--y4m", "--input", "-", "--crf", &q, "--preset", preset, "--output-depth", depth, "--no-progress"]);
            colour_named(&mut a, color, "--colorprim", "--transfer", "--colormatrix");
            if let Some(m) = &color.mastering {
                push(&mut a, &["--master-display", &mastering_int(m)]);
            }
            if let Some((c, f)) = color.cll {
                push(&mut a, &["--max-cll", &format!("{c},{f}")]);
            }
            if (color.mastering.is_some() || color.cll.is_some()) && vo.ten_bit {
                push(&mut a, &["--hdr10", "--hdr10-opt"]);
            }
            a.extend(tuned);
            a.extend(extra.iter().map(|s| os(s)));
            push(&mut a, &["-o", out]);
        }
        VideoCodec::SvtAv1 => {
            push(&mut a, &["-i", "stdin", "--crf", &q, "--preset", preset, "--input-depth", depth, "--progress", "0"]);
            for (flag, v) in [
                ("--color-primaries", color.primaries),
                ("--transfer-characteristics", color.transfer),
                ("--matrix-coefficients", color.matrix),
            ] {
                if let Some(n) = v {
                    push(&mut a, &[flag, &n.to_string()]);
                }
            }
            if let Some(m) = &color.mastering {
                push(&mut a, &["--mastering-display", &mastering_float(m)]);
            }
            if let Some((c, f)) = color.cll {
                push(&mut a, &["--content-light", &format!("{c},{f}")]);
            }
            a.extend(tuned);
            a.extend(extra.iter().map(|s| os(s)));
            push(&mut a, &["-b", out]);
        }
        VideoCodec::NvencAv1 | VideoCodec::NvencHevc | VideoCodec::NvencH264 => {
            let name = match codec {
                VideoCodec::NvencHevc => "hevc",
                VideoCodec::NvencH264 => "h264",
                _ => "av1",
            };
            let hdr = codec != VideoCodec::NvencH264;
            push(&mut a, &["--y4m", "-i", "-", "--codec", name, "--qvbr", &q, "--preset", preset, "--output-depth", depth, "--log-level", "warn"]);
            rigaya_colour(&mut a, color, hdr);
            a.extend(tuned);
            a.extend(extra.iter().map(|s| os(s)));
            push(&mut a, &["-o", out]);
        }
        VideoCodec::AmfAv1 | VideoCodec::AmfHevc | VideoCodec::AmfH264 | VideoCodec::QsvAv1 | VideoCodec::QsvHevc | VideoCodec::QsvH264 if program == Program::Rigaya => {
            let name = match codec {
                VideoCodec::AmfAv1 | VideoCodec::QsvAv1 => "av1",
                VideoCodec::AmfHevc | VideoCodec::QsvHevc => "hevc",
                _ => "h264",
            };
            // the programs refuse "--interlace none", which their documentation lists
            push(&mut a, &["--y4m", "-i", "-", "--interlace", "progressive", "--codec", name, "--output-depth", depth, "--log-level", "warn"]);
            let rate = quality::rigaya_rate(&vo.extra);
            if matches!(codec, VideoCodec::AmfAv1 | VideoCodec::AmfHevc | VideoCodec::AmfH264) {
                // AV1's QP goes from 0 to 255
                let qp = if codec == VideoCodec::AmfAv1 { vo.quality * 4 } else { vo.quality };
                if !rate {
                    push(&mut a, &["--cqp", &format!("{qp}:{qp}:{qp}")]);
                }
                let preset = match preset {
                    "speed" => "fast",
                    "quality" => "slow",
                    "high_quality" => "slower",
                    _ => "balanced",
                };
                push(&mut a, &["--preset", preset]);
            } else {
                if !rate {
                    push(&mut a, &["--icq", &q]);
                }
                let preset = match preset {
                    "veryfast" => "fastest",
                    "faster" => "faster",
                    "fast" => "fast",
                    "slow" => "high",
                    "slower" => "higher",
                    "veryslow" => "best",
                    _ => "balanced",
                };
                push(&mut a, &["--quality", preset]);
            }
            rigaya_colour(&mut a, color, name != "h264");
            a.extend(tuned);
            a.extend(extra.iter().map(|s| os(s)));
            push(&mut a, &["-o", out]);
        }
        VideoCodec::AmfAv1
        | VideoCodec::AmfHevc
        | VideoCodec::AmfH264
        | VideoCodec::QsvAv1
        | VideoCodec::QsvHevc
        | VideoCodec::QsvH264
        | VideoCodec::VtH264
        | VideoCodec::VtHevc => {
            push(&mut a, &["-hide_banner", "-loglevel", "warning", "-nostdin", "-y", "-f", "yuv4mpegpipe", "-i", "-", "-map", "0:v"]);
            // HDR's static metadata is not in y4m: mkvmerge is told it
            let mut tags: Vec<String> = [
                ("color_primaries", color.primaries.and_then(prim_name)),
                ("color_trc", color.transfer.and_then(transfer_name)),
                ("colorspace", color.matrix.and_then(matrix_name)),
            ]
            .iter()
            .filter_map(|(k, v)| v.map(|v| format!("{k}={v}")))
            .collect();
            // these encoders take whole pictures: a source's field flags would only confuse them
            tags.push("field_mode=prog".into());
            push(&mut a, &["-vf", &format!("setparams={},format={}", tags.join(":"), if ten_bit { "p010le" } else { "nv12" })]);
            let name = codec.ffmpeg_name().unwrap_or_default();
            push(&mut a, &["-c:v", name]);
            // a constant quality would win over the user's own bitrate
            let bitrate = quality::uses_ffmpeg(&vo.extra, &["-b"]);
            if codec.apple() {
                // left alone it would put a key frame every 12 pictures and use no B-frames
                let prio = if preset == "speed" { "1" } else { "0" };
                push(&mut a, &["-prio_speed", prio, "-g", &max_keyint(fps), "-bf", "2"]);
                // with our -q:v a -global_quality of the user's would be read on another scale
                if !bitrate && !quality::uses_ffmpeg(&vo.extra, &["-global_quality"]) {
                    // Apple's number goes from 1 to 100, higher is better
                    push(&mut a, &["-q:v", &(102 - 2 * vo.quality).max(1).to_string()]);
                }
                // without one it is Baseline
                if codec == VideoCodec::VtH264 {
                    push(&mut a, &["-profile:v", "high"]);
                }
            } else if matches!(codec, VideoCodec::AmfAv1 | VideoCodec::AmfHevc | VideoCodec::AmfH264) {
                // AV1's QP goes from 0 to 255
                let qp = if codec == VideoCodec::AmfAv1 { (vo.quality * 4).to_string() } else { q.clone() };
                push(&mut a, &["-usage", "transcoding", "-quality", preset]);
                if !bitrate {
                    push(&mut a, &["-rc", "cqp", "-qp_i", &qp, "-qp_p", &qp]);
                    if codec != VideoCodec::AmfHevc {
                        push(&mut a, &["-qp_b", &qp]);
                    }
                }
            } else {
                push(&mut a, &["-preset", preset]);
                if !bitrate {
                    push(&mut a, &["-global_quality", &q]);
                }
            }
            if ten_bit && matches!(codec, VideoCodec::AmfHevc | VideoCodec::QsvHevc | VideoCodec::VtHevc) {
                push(&mut a, &["-profile:v", "main10"]);
            }
            a.extend(tuned);
            a.extend(extra.iter().map(|s| os(s)));
            push(&mut a, &[out]);
        }
        VideoCodec::Copy => {}
    }
    a
}

/// The colour as NVEncC, VCEEncC and QSVEncC take it.
fn rigaya_colour(a: &mut Vec<OsString>, color: &Color, hdr: bool) {
    if let Some(n) = color.primaries.and_then(nv_prim) {
        push(a, &["--colorprim", n]);
    }
    if let Some(n) = color.transfer.and_then(transfer_name) {
        push(a, &["--transfer", n]);
    }
    if let Some(n) = color.matrix.and_then(nv_matrix) {
        push(a, &["--colormatrix", n]);
    }
    if let Some(m) = color.mastering.as_ref().filter(|_| hdr) {
        push(a, &["--master-display", &mastering_int(m)]);
    }
    if let Some((c, f)) = color.cll.filter(|_| hdr) {
        push(a, &["--max-cll", &format!("{c},{f}")]);
    }
}

fn nv_prim(n: u8) -> Option<&'static str> {
    Some(match n {
        10 => "st428",
        11 => "st431-2",
        12 => "st432-1",
        22 => "ebu3213-e",
        _ => return prim_name(n),
    })
}

fn nv_matrix(n: u8) -> Option<&'static str> {
    Some(match n {
        0 => "GBR",
        8 => "YCgCo",
        12 => "derived-ncl",
        13 => "derived-cl",
        11 | 14 => return None,
        _ => return matrix_name(n),
    })
}

// ---------- the encoder's name and settings, as track tags ----------

/// x264 and x265 write their own into the video.
pub fn tagged(codec: VideoCodec) -> bool {
    codec == VideoCodec::SvtAv1 || codec.hardware()
}

/// Whether an argument names an option: a negative number and a lone "-" are values.
fn is_option(a: &str) -> bool {
    a.strip_prefix('-').is_some_and(|r| r.starts_with(|c: char| c != '.' && !c.is_ascii_digit()))
}

/// Whether a text is, or holds, a path or a file name. 24000/1001 and 2.5M are numbers.
fn names_a_file(v: &str) -> bool {
    let number = |s: &str| s.strip_suffix(|c: char| c.is_ascii_alphabetic()).unwrap_or(s).parse::<f64>().is_ok();
    v.contains('\\')
        || v.split(|c: char| "=,:;'\"()[]|".contains(c)).any(|p| {
            let extension = p.rsplit_once('.').is_some_and(|(_, e)| e.contains(char::is_alphabetic));
            (p.contains('/') && !p.split('/').all(number)) || (extension && !number(p))
        })
}

/// The options that shape the picture, each with its value.
fn settings(codec: VideoCodec, program: Program, args: &[OsString]) -> Vec<String> {
    let ffmpeg = codec.ffmpeg_hw() && program == Program::Ffmpeg;
    // ffmpeg's output is the last argument
    let args = if ffmpeg { &args[..args.len().saturating_sub(1)] } else { args };
    let mut args = args.iter().map(|a| a.to_string_lossy()).peekable();
    let mut out = Vec::new();
    while let Some(a) = args.next() {
        if !is_option(&a) {
            continue;
        }
        let (name, value) = match a.split_once('=') {
            Some((n, v)) => (n.to_string(), Some(v.to_string())),
            None => {
                let alone = matches!(&*a, "--y4m" | "-hide_banner" | "-nostdin" | "-y");
                (a.to_string(), args.next_if(|v| !alone && !is_option(v)).map(|v| v.into_owned()))
            }
        };
        let name = name.trim_start_matches('-');
        let dropped = matches!(name, "i" | "input" | "y4m" | "f" | "map" | "o" | "output" | "progress" | "log-level" | "log" | "loglevel" | "hide_banner" | "nostdin" | "y")
            || (codec == VideoCodec::SvtAv1 && matches!(name, "b" | "lp"));
        // metadata is free text
        if dropped || name.contains("metadata") || names_a_file(name) || value.as_deref().is_some_and(names_a_file) {
            continue;
        }
        out.push(match value {
            Some(v) => format!("{name}={v}"),
            None => name.to_string(),
        });
    }
    out
}

/// `name=value / name=value` of the encoder's command line, without anything about files or how it was run.
pub fn settings_text(codec: VideoCodec, program: Program, args: &[OsString]) -> String {
    settings(codec, program, args).join(" / ")
}

/// The same for a track encoded in pieces: what every piece was given.
pub fn common_settings(codec: VideoCodec, program: Program, pieces: &[Vec<OsString>]) -> String {
    let mut all = pieces.iter().map(|p| settings(codec, program, p));
    let mut common = all.next().unwrap_or_default();
    for other in all {
        common.retain(|o| other.contains(o));
    }
    common.join(" / ")
}

/// The encoder's name and version, from what it says about itself (`banner`). What cannot be read is left out.
pub fn encoder_text(codec: VideoCodec, program: Program, banner: &str, ten_bit: bool) -> String {
    let depth = if ten_bit { "10bit" } else { "8bit" };
    let line = |start: &str| banner.lines().map(str::trim).find(|l| l.starts_with(start));
    if codec == VideoCodec::SvtAv1 {
        // SVT-AV1 [5fish] v2.3.261212 (release)
        let words: Vec<&str> = line("SVT-AV1 ").map_or(Vec::new(), |l| l.split_whitespace().collect());
        let Some(at) = words.iter().position(|w| w.strip_prefix('v').is_some_and(|v| v.starts_with(|c: char| c.is_ascii_digit()))) else {
            return "SVT-AV1".into();
        };
        // Svt[info]: SVT [build]  : Clang 22.1.8 / 261213
        let built = banner.lines().find_map(|l| l.split_once("SVT [build]")?.1.split_once(':')?.1.split('/').next().map(str::trim));
        let built = built.filter(|b| !b.is_empty()).map_or(String::new(), |b| format!("[{b}]"));
        return format!("{}:[Windows]{built}[64 bit] {depth}", words[..=at].join(" "));
    }
    if codec.ffmpeg_hw() && program == Program::Ffmpeg {
        let name = codec.ffmpeg_name().unwrap_or_default();
        let (system, processor) = if codec.apple() { ("macOS", "arm64") } else { ("Windows", "64 bit") };
        return match line("ffmpeg version ").and_then(|l| l.split_whitespace().nth(2)) {
            Some(v) => format!("{name}, FFmpeg {v}:[{system}][{processor}] {depth}"),
            None => name.into(),
        };
    }
    // NVEncC (x64) 9.44 (r4350) by rigaya, Dec 13 2026 05:07:48 (VC 1944/Win)
    let name = match codec {
        VideoCodec::AmfAv1 | VideoCodec::AmfHevc | VideoCodec::AmfH264 => "VCEEncC",
        VideoCodec::QsvAv1 | VideoCodec::QsvHevc | VideoCodec::QsvH264 => "QSVEncC",
        _ => "NVEncC",
    };
    let Some(l) = line(name) else { return name.into() };
    let words: Vec<&str> = l.split_whitespace().collect();
    let Some(at) = words.iter().position(|w| w.starts_with(|c: char| c.is_ascii_digit())) else { return name.into() };
    let revision = words.get(at + 1).filter(|w| w.starts_with("(r")).map_or(String::new(), |w| format!(" {w}"));
    let built = l.rsplit_once('(').and_then(|(_, b)| b.strip_suffix("/Win)")).map_or(String::new(), |b| format!("[{b}]"));
    let bits = match words.get(1) {
        Some(&"(x64)") => "[64 bit]",
        Some(&"(x86)") => "[32 bit]",
        _ => "",
    };
    format!("{name} {}{revision}:[Windows]{built}{bits} {depth}", words[at])
}

/// mkvmerge's XML for the two tags of a track; MediaInfo shows them as "Writing library" and "Encoding settings".
pub fn tags_xml(encoder: &str, settings: &str) -> String {
    let text = |s: &str| {
        let s: String = s.chars().filter(|c| !c.is_control() && !matches!(c, '\u{fffe}' | '\u{ffff}')).collect();
        s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
    };
    let simple = |n: &str, v: &str| format!("<Simple><Name>{n}</Name><String>{}</String></Simple>\n", text(v));
    format!("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<Tags>\n<Tag>\n{}{}</Tag>\n</Tags>\n", simple("ENCODER", encoder), simple("ENCODER_SETTINGS", settings))
}

// ---------- audio ----------

/// ffmpeg's standard layout for a channel count; None above 8.
pub fn layout_for(channels: u32) -> Option<&'static str> {
    Some(match channels {
        0 | 2 => "stereo",
        1 => "mono",
        3 => "3.0",
        4 => "quad",
        5 => "5.0",
        6 => "5.1",
        7 => "6.1",
        8 => "7.1",
        _ => return None,
    })
}

/// kb/s for a layout, from the stereo choice; capped at what the encoder takes.
pub fn audio_bitrate(stereo: u32, channels: u32, codec: AudioCodec) -> u32 {
    let f = match channels {
        0 | 2 => 1.0,
        1 => 0.6,
        3 | 4 => 1.75,
        5 | 6 => 2.5,
        _ => 3.25,
    };
    let ch = channels.max(1);
    let cap = match codec {
        AudioCodec::Opus => 256 * ch,
        _ => 160 * ch.max(2),
    };
    ((stereo as f64 * f).round() as u32).clamp(8, cap)
}

/// The channels a re-encoded track comes out with.
pub fn out_channels(channels: u32, stereo: bool) -> u32 {
    if stereo && channels > 2 {
        2
    } else {
        channels
    }
}

/// The layouts an MP4 keeps with FLAC; it would take any other for one of these.
const MP4_FLAC_LAYOUTS: &str = "mono|stereo|3.0|quad|quad(side)|5.0|5.0(side)|5.1|5.1(side)|6.1|7.1";

/// The filters between the source and the encoder.
pub fn audio_chain(codec: AudioCodec, channels: u32, stereo: bool, mp4: bool, volume_db: Option<f64>, limit: bool) -> String {
    // first_pts=0 pads the start with silence when the audio starts late, which keeps it in sync
    let mut af = "aresample=async=1:first_pts=0".to_string();
    if stereo && channels > 2 {
        // without rematrix_maxval a loud 5.1 peaks above full scale and clips
        af.push_str(":ochl=stereo:rematrix_maxval=1");
    } else if codec == AudioCodec::Flac {
        // an MKV keeps every layout by itself
        if mp4 {
            af.push_str(&format!(",aformat=channel_layouts={MP4_FLAC_LAYOUTS}"));
        }
    } else {
        af.push_str(&format!(",aformat=channel_layouts={}", layout_for(channels).unwrap_or("stereo")));
    }
    if let Some(db) = volume_db {
        af.push_str(&format!(",volume={db}dB"));
        if limit {
            // caps at -1 dB and adds no delay
            af.push_str(",alimiter=level=0:limit=0.891:latency=1");
        }
    }
    af
}

/// ffmpeg reading one audio track through `af`; the output's arguments follow.
///
/// The track is decoded to plain samples first and filtered from there. When it changes its channels or its rate
/// midway, ffmpeg starts the filters of the first step over: with `af` there, first_pts would pad the start again.
/// setts only keeps the null output from complaining about sources whose times overlap.
fn audio_input_args(src: &Path, index: u32, level: &str, af: &str, cut: Option<Cut>) -> Vec<OsString> {
    let mut a: Vec<OsString> = ["-hide_banner", "-loglevel", level, "-nostdin", "-progress", "pipe:2", "-nostats"]
        .iter()
        .map(|s| os(s))
        .collect();
    if cut.is_some_and(|c| c.origin.is_some()) {
        push(&mut a, &["-copyts"]);
    }
    push(&mut a, &["-i"]);
    let af = cut.map_or_else(|| af.to_string(), |c| c.filters(af));
    a.push(src.as_os_str().to_owned());
    push(&mut a, &["-map", &format!("0:{index}"), "-c:a", "pcm_f32le", "-bsf:a", "setts=ts=N", "-f", "null", "-"]);
    push(&mut a, &["-dec", "0:0", "-filter_complex", &format!("[dec:0]{af}[a]"), "-map", "[a]"]);
    a
}

pub fn audio_decoder_args(src: &Path, index: u32, af: &str, cut: Option<Cut>) -> Vec<OsString> {
    let mut a = audio_input_args(src, index, "error", af, cut);
    push(&mut a, &["-c:a", "pcm_f32le", "-f", "wav", "pipe:1"]);
    a
}

/// `exact16`: the samples come out of `af` as the 16 bits they are in the source. `bits` is one of FLAC_BITS; the
/// source's are 16 where `exact16`, else 24.
pub fn flac_args(src: &Path, index: u32, af: &str, level: u32, exact16: bool, bits: u32, out: &str, cut: Option<Cut>) -> Vec<OsString> {
    // cutting samples to 16 bits without dither distorts quiet sound
    let dither = if bits == 16 && !exact16 { ",aresample=out_sample_fmt=s16:dither_method=triangular" } else { "" };
    let mut a = audio_input_args(src, index, "error", &format!("{af}{dither}"), cut);
    push(&mut a, &["-map_metadata", "-1", "-map_chapters", "-1", "-c:a", "flac", "-compression_level", &level.to_string()]);
    if bits == 16 || (exact16 && bits == 0) {
        push(&mut a, &["-sample_fmt", "s16"]);
    } else {
        push(&mut a, &["-sample_fmt", "s32", "-bits_per_raw_sample", "24"]);
    }
    push(&mut a, &[out]);
    a
}

/// Measures the peak of what comes out of `af`, for Normalize.
pub fn peak_args(src: &Path, index: u32, af: &str, cut: Option<Cut>) -> Vec<OsString> {
    let af = format!("{af},aformat=sample_fmts=flt,astats=measure_overall=Peak_level:measure_perchannel=none");
    let mut a = audio_input_args(src, index, "info", &af, cut);
    push(&mut a, &["-f", "null", "-"]);
    a
}

/// The level in a "Peak level dB" line of astats; -inf for silence.
pub fn parse_peak(line: &str) -> Option<f64> {
    let v: f64 = line.rsplit_once("Peak level dB:")?.1.trim().parse().ok()?;
    (!v.is_nan() && v != f64::INFINITY).then_some(v)
}

/// The dB that bring a peak to -1 dB; None when there is nothing to change. A peak under -60 dB is a silent
/// track, whose noise is not raised.
pub fn normalize_gain(peak: f64) -> Option<f64> {
    let gain = -1.0 - peak;
    (peak >= -60.0 && gain.abs() >= 0.1).then_some(gain)
}

/// The user's arguments go after ours and before the output.
pub fn opus_args(rate: RateMode, kbps: u32, extra: &str, out: &str) -> Vec<OsString> {
    let mut a: Vec<OsString> = ["--quiet", "--ignorelength", "--bitrate", &kbps.to_string()].iter().map(|s| os(s)).collect();
    match rate {
        RateMode::Cvbr => push(&mut a, &["--cvbr"]),
        RateMode::Cbr => push(&mut a, &["--hard-cbr"]),
        // VBR is opusenc's own default; it has no ABR
        RateMode::Vbr | RateMode::Abr => {}
    }
    a.extend(split_args(extra).iter().map(|s| os(s)));
    push(&mut a, &["-", out]);
    a
}

/// qaac refuses two rate modes: does `arg` set one?
fn qaac_mode(arg: &str) -> bool {
    if let Some(long) = arg.strip_prefix("--") {
        return matches!(long.split('=').next(), Some("cvbr" | "tvbr" | "cbr" | "abr"));
    }
    // short ones may have their number joined: -V91
    let Some(short) = arg.strip_prefix('-') else { return false };
    let mut chars = short.chars();
    chars.next().is_some_and(|c| "vVca".contains(c)) && chars.all(|c| c.is_ascii_digit())
}

/// `number`: a -V level in VBR, else kb/s.
pub fn qaac_args(rate: RateMode, number: u32, extra: &str, out: &str) -> Vec<OsString> {
    let mut a: Vec<OsString> = ["--silent", "--ignorelength", "--no-delay"].iter().map(|s| os(s)).collect();
    let extra = split_args(extra);
    if !extra.iter().any(|x| qaac_mode(x)) {
        let flag = match rate {
            RateMode::Vbr => "-V",
            RateMode::Cvbr => "-v",
            RateMode::Abr => "-a",
            RateMode::Cbr => "-c",
        };
        push(&mut a, &[flag, &number.to_string()]);
    }
    a.extend(extra.iter().map(|s| os(s)));
    push(&mut a, &["-o", out, "-"]);
    a
}

/// Already in the codec asked for.
pub fn audio_is_target(track_codec: &str, want: AudioCodec) -> bool {
    matches!((want, track_codec), (AudioCodec::Copy, _) | (AudioCodec::Opus, "opus") | (AudioCodec::Aac, "aac") | (AudioCodec::Flac, "flac"))
}

/// Whether a track is encoded rather than copied: another codec, or options that change its sound.
pub fn audio_reencodes(track_codec: &str, channels: u32, want: AudioCodec, stereo: bool, volume: Volume) -> bool {
    want != AudioCodec::Copy
        && (!audio_is_target(track_codec, want) || volume != Volume::Original || out_channels(channels, stereo) != channels)
}

pub fn audio_ext(c: AudioCodec) -> &'static str {
    match c {
        AudioCodec::Opus => "opus",
        AudioCodec::Aac => "m4a",
        AudioCodec::Flac => "flac",
        AudioCodec::Copy => "",
    }
}

// ---------- muxing ----------

/// What mkvmerge is told about a video the encoder made.
#[derive(Clone, Debug, PartialEq)]
pub struct EncodedVideo {
    pub fps: (u32, u32),
    pub dar: Option<(u32, u32)>,
    pub color: Color,
}

#[derive(Clone, Debug, PartialEq)]
pub struct MuxTrack {
    pub kind: Kind,
    pub tid: u32,
    pub lang: String,
    pub title: String,
    pub default: bool,
    pub forced: bool,
    pub video: Option<EncodedVideo>,
    /// The XML file with the track's tags.
    pub tags: Option<String>,
    /// Shift in ms (copied tracks of a source whose container starts late).
    pub sync_ms: Option<i64>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct MuxInput {
    pub file: String,
    /// The source: its chapters and attachments may go along.
    pub primary: bool,
    pub chapters: bool,
    pub attachments: bool,
    pub chapter_sync_ms: Option<i64>,
    pub tracks: Vec<MuxTrack>,
}

fn ids(tr: &[&MuxTrack]) -> String {
    tr.iter().map(|t| t.tid.to_string()).collect::<Vec<_>>().join(",")
}

fn yn(b: bool) -> &'static str {
    if b {
        "1"
    } else {
        "0"
    }
}

/// The mkvmerge options, one string per argument (they go into a JSON @file). `order`: (input, tid) in output order.
pub fn mux_args(out: &str, inputs: &[MuxInput], order: &[(usize, u32)], timestamp_scale: Option<u32>) -> Vec<String> {
    let mut a: Vec<String> = ["--gui-mode", "--ui-language", tools::ENGLISH, "-o", out].iter().map(|s| s.to_string()).collect();
    if let Some(s) = timestamp_scale {
        a.push("--timestamp-scale".into());
        a.push(s.to_string());
    }
    for inp in inputs {
        for (kind, sel, off) in [
            (Kind::Video, "--video-tracks", "-D"),
            (Kind::Audio, "--audio-tracks", "-A"),
            (Kind::Subtitle, "--subtitle-tracks", "-S"),
        ] {
            let tr: Vec<&MuxTrack> = inp.tracks.iter().filter(|t| t.kind == kind).collect();
            if tr.is_empty() {
                a.push(off.into());
            } else {
                a.push(sel.into());
                a.push(ids(&tr));
            }
        }
        for t in &inp.tracks {
            let id = t.tid;
            let mut kv = |k: &str, v: String| {
                a.push(k.to_string());
                a.push(format!("{id}:{v}"));
            };
            kv("--language", t.lang.clone());
            kv("--track-name", t.title.clone());
            kv("--default-track-flag", yn(t.default).into());
            kv("--forced-display-flag", yn(t.forced).into());
            if let Some(ms) = t.sync_ms.filter(|m| *m != 0) {
                kv("--sync", ms.to_string());
            }
            if let Some(f) = &t.tags {
                kv("--tags", f.clone());
            }
            if let Some(v) = &t.video {
                kv("--default-duration", format!("{}/{}p", v.fps.0, v.fps.1));
                if let Some(d) = v.dar {
                    kv("--aspect-ratio", format!("{}/{}", d.0, d.1));
                }
                let c = &v.color;
                if c.primaries.is_some() || c.transfer.is_some() || c.matrix.is_some() || c.mastering.is_some() || c.cll.is_some() {
                    kv("--color-range", "1".into());
                }
                if let Some(n) = c.matrix {
                    kv("--color-matrix-coefficients", n.to_string());
                }
                if let Some(n) = c.transfer {
                    kv("--color-transfer-characteristics", n.to_string());
                }
                if let Some(n) = c.primaries {
                    kv("--color-primaries", n.to_string());
                }
                if let Some((cl, fl)) = c.cll {
                    kv("--max-content-light", cl.to_string());
                    kv("--max-frame-light", fl.to_string());
                }
                if let Some(m) = &c.mastering {
                    kv("--chromaticity-coordinates", format!("{},{},{},{},{},{}", m.r.0, m.r.1, m.g.0, m.g.1, m.b.0, m.b.1));
                    kv("--white-color-coordinates", format!("{},{}", m.white.0, m.white.1));
                    kv("--max-luminance", m.max.to_string());
                    kv("--min-luminance", m.min.to_string());
                }
            }
        }
        if inp.primary && inp.chapters {
            if let Some(ms) = inp.chapter_sync_ms.filter(|m| *m != 0) {
                a.push("--chapter-sync".into());
                a.push(ms.to_string());
            }
        } else {
            a.push("--no-chapters".into());
        }
        if !(inp.primary && inp.attachments) {
            a.push("--no-attachments".into());
        }
        a.push(format!("={}", inp.file));
    }
    if !order.is_empty() {
        a.push("--track-order".into());
        a.push(order.iter().map(|(f, t)| format!("{f}:{t}")).collect::<Vec<_>>().join(","));
    }
    a
}

/// How many times as long everything lasts with Change speed, as a fraction; None: nothing changes.
/// `fps`: the first kept video track's rate.
pub fn stretch(o: &Options, fps: (u32, u32)) -> Option<(u32, u32)> {
    if o.mode != Mode::Convert || o.rate != Rate::Speed {
        return None;
    }
    let ivtc = o.video != VideoCodec::Copy && o.filters.deint == Deint::Ivtc && filter::telecined(fps);
    let (n, d) = if ivtc { (4, 5) } else { (1, 1) };
    let r = filter::reduced(fps.0 as u64 * n * o.rate_to.1 as u64, fps.1 as u64 * d * o.rate_to.0 as u64);
    (r.0 != r.1).then_some(r)
}

/// The rate of a track of `fps` once it lasts `r` times as long.
pub fn retimed(fps: (u32, u32), r: (u32, u32)) -> (u32, u32) {
    filter::reduced(fps.0 as u64 * r.1 as u64, fps.1 as u64 * r.0 as u64)
}

/// The end of an encoded track's chain with Change speed; `hz`: the track's sample rate.
pub fn speed_filter(r: (u32, u32), hz: u32, keeps_pitch: bool) -> String {
    let (n, d) = (r.0 as f64, r.1 as f64);
    let hz = if hz == 0 { 48000 } else { hz };
    if keeps_pitch {
        // one atempo takes no less than 0.5
        let tempo = d / n;
        let mut k = 1;
        while !(0.5..=2.0).contains(&tempo.powf(1.0 / k as f64)) {
            k += 1;
        }
        // atempo starts half its window (a power of two, at least 1/24 s) early: silence of that length first
        let half = (hz / 24).next_power_of_two() / 2;
        return vec![format!("adelay={half}S:all=1,atempo={}", tempo.powf(1.0 / k as f64)); k].join(",");
    }
    // a rate that holds r exactly; a rounded asetrate drifts by tens of milliseconds over hours
    let k = (hz as u64).div_ceil(r.0.min(r.1) as u64);
    let (from, to) = if r.0.max(r.1) as u64 * k <= 384000 {
        (r.0 as u64 * k, r.1 as u64 * k)
    } else {
        (hz as u64, (hz as f64 * d / n).round() as u64)
    };
    format!("aresample={from},asetrate={to},aresample={hz}")
}

/// What Change speed has mkvmerge do to one track of the muxed file.
#[derive(Clone, Copy)]
pub enum Retime {
    /// An encoded video track: its new rate.
    Rate((u32, u32)),
    /// Copied packets and subtitles: new times.
    Times,
    /// Encoded sound, stretched already.
    Kept,
}

/// The mkvmerge options of the pass that changes the speed of `src`, whose track ids are `tracks`' positions.
pub fn speed_args(out: &str, src: &str, tracks: &[Retime], ordered: bool, chapters: bool, r: (u32, u32), timestamp_scale: Option<u32>) -> Vec<String> {
    let mut a: Vec<String> = ["--gui-mode", "--ui-language", tools::ENGLISH, "-o", out].iter().map(|s| s.to_string()).collect();
    if let Some(s) = timestamp_scale {
        a.push("--timestamp-scale".into());
        a.push(s.to_string());
    }
    let times = format!("0,{}/{}", r.0, r.1);
    for (id, t) in tracks.iter().enumerate() {
        let (option, value) = match t {
            Retime::Rate(f) => ("--default-duration", format!("{}/{}p", f.0, f.1)),
            Retime::Times => ("--sync", times.clone()),
            Retime::Kept => continue,
        };
        a.push(option.into());
        a.push(format!("{id}:{value}"));
    }
    // without chapters mkvmerge warns about the option
    if chapters {
        a.push("--chapter-sync".into());
        a.push(times);
    }
    a.push(src.into());
    // an order of the user's: left alone, mkvmerge would put the kinds back in its own
    if ordered {
        a.push("--track-order".into());
        a.push((0..tracks.len()).map(|id| format!("0:{id}")).collect::<Vec<_>>().join(","));
    }
    a
}

/// Has a decode's pictures made `fps` by ffmpeg's filter as well: -r alone writes a picture or two past the end.
pub fn end_exactly(args: &mut Vec<OsString>, fps: (u32, u32)) {
    let rate = format!("fps={}/{}", fps.0, fps.1);
    match args.iter().position(|a| a == "-vf") {
        Some(i) => {
            args[i + 1].push(",");
            args[i + 1].push(rate);
        }
        None => {
            let i = args.iter().position(|a| a == "-pix_fmt").unwrap_or(0);
            args.splice(i..i, [os("-vf"), os(&rate)]);
        }
    }
}

/// Codecs a track may keep when the container is MP4 (copied, not re-encoded).
pub fn mp4_can_carry(kind: Kind, codec: &str) -> bool {
    match kind {
        Kind::Video => matches!(codec, "h264" | "hevc" | "av1" | "vp9" | "mpeg4" | "mpeg2video"),
        Kind::Audio => matches!(codec, "aac" | "ac3" | "eac3" | "mp3" | "mp2" | "opus" | "flac" | "alac" | "dts"),
        Kind::Subtitle => mp4_text_sub(codec),
    }
}

/// Subtitles ffmpeg turns into mov_text.
pub fn mp4_text_sub(codec: &str) -> bool {
    matches!(codec, "subrip" | "srt" | "ass" | "ssa" | "webvtt" | "mov_text" | "text")
}

/// ffmpeg: the MKV built first becomes the MP4. `maps`: stream indexes of the MKV to keep, `hevc`: output video
/// positions that are HEVC.
pub fn mp4_args(src: &str, out: &str, maps: &[u32], hevc: &[usize], timescale: Option<u32>) -> Vec<OsString> {
    let mut a: Vec<OsString> = Vec::new();
    push(&mut a, &["-hide_banner", "-loglevel", "error", "-nostdin", "-progress", "pipe:2", "-nostats", "-i", src]);
    for m in maps {
        push(&mut a, &["-map", &format!("0:{m}")]);
    }
    push(&mut a, &["-map_chapters", "0", "-c", "copy", "-c:s", "mov_text", "-strict", "-2", "-movflags", "+faststart"]);
    for k in hevc {
        push(&mut a, &[&format!("-tag:v:{k}"), "hvc1"]);
    }
    if let Some(ts) = timescale {
        push(&mut a, &["-video_track_timescale", &ts.to_string()]);
    }
    push(&mut a, &["-f", "mp4", out]);
    a
}

/// A video timescale that holds every frame duration exactly: a multiple of the rate's numerator.
pub fn mp4_timescale(fps: (u32, u32)) -> u32 {
    let mut t = fps.0;
    while t < 10000 {
        t += fps.0;
    }
    t
}

// ---------- extraction ----------

/// The extension a track gets when written to its own file.
pub fn extract_ext(codec: &str) -> &'static str {
    match codec {
        "h264" => "264",
        "hevc" => "265",
        "av1" => "ivf",
        "aac" => "aac",
        "ac3" => "ac3",
        "eac3" => "eac3",
        "dts" => "dts",
        "truehd" | "mlp" => "thd",
        "flac" => "flac",
        "opus" => "opus",
        "vorbis" => "ogg",
        "mp3" => "mp3",
        "subrip" | "srt" | "mov_text" => "srt", // mov_text goes through an srt remux first
        "ass" | "ssa" => "ass",
        "hdmv_pgs_subtitle" => "sup",
        "dvd_subtitle" => "idx",
        "webvtt" => "vtt",
        c if c.starts_with("pcm_") => "wav",
        _ => "bin",
    }
}

/// "stem.track3.eng.srt" from clean parts.
pub fn extract_name(stem: &str, t: &Track) -> String {
    let lang: String = t.lang.chars().filter(|c| c.is_ascii_alphanumeric() || *c == '-').collect();
    let lang = if lang.is_empty() { "und".to_string() } else { lang };
    format!("{}.track{}.{}.{}", stem, t.index, lang, extract_ext(&t.codec))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_speed_change_is_built_from_the_first_video_s_rate() {
        let mut o = Options { rate: Rate::Speed, ..Options::default() };
        let r = stretch(&o, (25, 1)).unwrap();
        assert_eq!((r, retimed((25, 1), r)), ((1001, 960), (24000, 1001)));
        assert_eq!(stretch(&o, (24000, 1001)), None);
        (o.video, o.filters.deint) = (VideoCodec::X264, Deint::Ivtc);
        assert_eq!(stretch(&o, (30000, 1001)), None, "film once telecine is inverted");
        assert_eq!(speed_filter(r, 44100, false), "aresample=46046,asetrate=44160,aresample=44100");
        assert_eq!(44160 * r.0 as u64, 46046 * r.1 as u64, "exactly 1/r");
        assert_eq!(speed_filter((10, 1), 44100, false), "aresample=44100,asetrate=4410,aresample=44100", "too high a rate: rounded");
        assert_eq!(speed_filter((2, 1), 0, true), "adelay=1024S:all=1,atempo=0.5");
        assert_eq!(speed_filter((5, 2), 0, true).matches("atempo=0.632").count(), 2);
        let args = speed_args("fast.mkv", "out.mkv", &[Retime::Rate((24000, 1001)), Retime::Kept, Retime::Times], false, true, r, Some(10000));
        let want = "--gui-mode --ui-language EN -o fast.mkv --timestamp-scale 10000 --default-duration 0:24000/1001p \
                    --sync 2:0,1001/960 --chapter-sync 0,1001/960 out.mkv";
        assert_eq!(args.join(" "), want.replace("EN", tools::ENGLISH));
    }

    fn decode(path: &Path, index: u32, info: &VideoInfo, ten_bit: bool, fps: (u32, u32)) -> Vec<OsString> {
        Source { path, index, info, ten_bit, fps, range: None, delay: 0.0 }.decode_args()
    }
    use crate::media::model::{Options, VideoCodec as VC, VideoInfo};
    use std::path::PathBuf;

    fn strs(a: &[OsString]) -> Vec<String> {
        a.iter().map(|s| s.to_string_lossy().into_owned()).collect()
    }

    fn hdr() -> Color {
        Color {
            primaries: Some(9),
            transfer: Some(16),
            matrix: Some(9),
            mastering: Some(Mastering {
                r: (0.68, 0.32),
                g: (0.265, 0.69),
                b: (0.15, 0.06),
                white: (0.3127, 0.329),
                min: 0.0001,
                max: 1000.0,
            }),
            cll: Some((1000, 400)),
            ..Default::default()
        }
    }

    #[test]
    fn splitting() {
        assert_eq!(split_args(r#"--a 1 --b "x y" 'p q' c\d\e "" z"#), ["--a", "1", "--b", "x y", "p q", r"c\d\e", "", "z"]);
        assert_eq!(split_args(r#"--p "C:\my dir\f.txt" "#), ["--p", r"C:\my dir\f.txt"]);
        assert_eq!(split_args("  "), Vec::<String>::new());
        assert_eq!(split_args(r#"a"b c"d"#), ["ab cd"]);
        assert_eq!(split_args(r#"open "unterminated x"#), ["open", "unterminated x"]);
    }

    #[test]
    fn decoder_filters() {
        let v = VideoInfo { width: 1919, height: 1080, bwdif: true, color: Color { full_range: true, ..Default::default() }, ..Default::default() };
        let a = strs(&decode(Path::new("a b.mkv"), 2, &v, true, (24000, 1001)));
        let s = a.join(" ");
        assert!(s.contains("-i a b.mkv -map 0:2 -an -sn -dn -vf bwdif=mode=send_frame:deint=all,crop=trunc(iw/2)*2:trunc(ih/2)*2,scale=out_range=tv "));
        assert!(s.ends_with("-pix_fmt yuv420p10le -fps_mode cfr -r 24000/1001 -f yuv4mpegpipe -strict -1 pipe:1"));
        let v = VideoInfo { width: 640, height: 480, color: Color { rgb: true, ..Default::default() }, ..Default::default() };
        let s = strs(&decode(Path::new("a.mkv"), 0, &v, false, (25, 1))).join(" ");
        assert!(s.contains("-vf scale=out_color_matrix=bt709:out_range=tv -pix_fmt yuv420p "));
        let v = VideoInfo { width: 640, height: 480, ..Default::default() };
        assert!(!strs(&decode(Path::new("a.mkv"), 0, &v, false, (25, 1))).contains(&"-vf".to_string()));
    }

    #[test]
    fn interlaced_pictures_keep_their_fields_where_they_can() {
        let chain = |height: u32, turn: Rotate, unmark: bool| {
            filters(&VideoInfo { width: 720, height, interlaced: true, turn, unmark, ..Default::default() }).join(",")
        };
        assert_eq!(chain(480, Rotate::Off, false), "scale=interl=-1");
        assert_eq!(chain(486, Rotate::Off, true), "setparams=field_mode=prog");
        assert_eq!(chain(486, Rotate::Off, false), "");
        assert_eq!(chain(480, Rotate::FlipV, true), "vflip,scale=interl=-1,setparams=field_mode=prog");
        assert_eq!(chain(480, Rotate::Right, true), "transpose=clock,setparams=field_mode=prog");
    }

    #[test]
    fn a_turn_comes_after_the_even_crop() {
        let mut v = VideoInfo { width: 1919, height: 1080, bwdif: true, color: Color { full_range: true, ..Default::default() }, ..Default::default() };
        for (turn, expected) in [
            (Rotate::Right, "transpose=clock"),
            (Rotate::Half, "hflip,vflip"),
            (Rotate::Left, "transpose=cclock"),
            (Rotate::FlipH, "hflip"),
            (Rotate::FlipV, "vflip"),
        ] {
            v.turn = turn;
            let s = strs(&decode(Path::new("a.mkv"), 0, &v, false, (25, 1))).join(" ");
            let chain = format!("-vf bwdif=mode=send_frame:deint=all,crop=trunc(iw/2)*2:trunc(ih/2)*2,{expected},scale=out_range=tv ");
            assert!(s.contains(&chain), "{s}");
        }
    }

    #[test]
    fn rgb_is_tagged_bt709() {
        let v = VideoInfo { color: Color { rgb: true, full_range: true, ..Default::default() }, ..Default::default() };
        let c = effective_color(&v);
        assert_eq!((c.matrix, c.primaries, c.transfer, c.full_range, c.rgb), (Some(1), Some(1), Some(1), false, false));
        assert_eq!(effective_color(&VideoInfo::default()), Color::default());
    }

    const FPS: (u32, u32) = (24000, 1001);

    fn line(codec: VC, vo: &VideoOptions, color: &Color, out: &str) -> String {
        strs(&encoder_args(codec, Program::Ffmpeg, vo, Content::Anime, color, FPS, &[], out)).join(" ")
    }

    #[test]
    fn x264_line() {
        let mut vo = VC::X264.defaults();
        vo.extra = "--tune \"film grain\"".into();
        let s = line(VC::X264, &vo, &hdr(), "v.264");
        assert_eq!(
            s,
            "--demuxer y4m --crf 15 --preset veryslow --output-depth 8 --no-progress --colorprim bt2020 --transfer smpte2084 --colormatrix bt2020nc \
             --mastering-display G(13250,34500)B(7500,3000)R(34000,16000)WP(15635,16450)L(10000000,1) --cll 1000,400 \
             --rc-lookahead 60 --keyint 240 --min-keyint 24 \
             --tune film grain -o v.264 -"
        );
    }

    #[test]
    fn x265_line() {
        let vo = VC::X265.defaults();
        let s = line(VC::X265, &vo, &hdr(), "v.265");
        assert!(s.starts_with("--y4m --input - --crf 13 --preset slower --output-depth 10 --no-progress --colorprim bt2020"));
        assert!(s.contains("--master-display G(13250,34500)B(7500,3000)R(34000,16000)WP(15635,16450)L(10000000,1) --max-cll 1000,400 --hdr10 --hdr10-opt"));
        assert!(s.ends_with("-o v.265"));
        let plain = line(VC::X265, &vo, &Color::default(), "v.265");
        assert!(!plain.contains("--colorprim") && !plain.contains("--hdr10"));
    }

    #[test]
    fn svt_line() {
        let vo = VC::SvtAv1.defaults();
        let s = line(VC::SvtAv1, &vo, &hdr(), "v.ivf");
        assert!(s.starts_with("-i stdin --crf 18 --preset 2 --input-depth 10 --progress 0 --color-primaries 9 --transfer-characteristics 16 --matrix-coefficients 9"));
        assert!(s.contains("--mastering-display G(0.265,0.69)B(0.15,0.06)R(0.68,0.32)WP(0.3127,0.329)L(1000,0.0001) --content-light 1000,400"));
        assert!(s.ends_with("-b v.ivf"));
    }

    #[test]
    fn nvenc_line() {
        let vo = VC::NvencAv1.defaults();
        let s = line(VC::NvencAv1, &vo, &hdr(), "v.ivf");
        assert!(s.starts_with("--y4m -i - --codec av1 --qvbr 24 --preset P7 --output-depth 10"));
        assert!(s.contains("--colormatrix bt2020nc") && s.contains("--max-cll 1000,400"));
        assert!(s.ends_with("-o v.ivf"));
    }

    #[test]
    fn nvenc_hevc_and_h264_lines() {
        let s = line(VC::NvencHevc, &VC::NvencHevc.defaults(), &hdr(), "v.265");
        assert!(s.starts_with("--y4m -i - --codec hevc --qvbr 24 --preset P7 --output-depth 10"), "{s}");
        assert!(s.contains("--master-display G(13250,34500)") && s.contains("--max-cll 1000,400") && s.contains("--tune uhq"), "{s}");
        let mut vo = VC::NvencH264.defaults();
        vo.ten_bit = true; // not taken
        let s = line(VC::NvencH264, &vo, &hdr(), "v.264");
        assert!(s.starts_with("--y4m -i - --codec h264 --qvbr 24 --preset P7 --output-depth 8"), "{s}");
        assert!(s.contains("--colormatrix bt2020nc") && s.contains("--tune hq") && s.ends_with("-o v.264"), "{s}");
        assert!(!s.contains("--master-display") && !s.contains("--max-cll"), "{s}");
        assert_eq!((video_ext(VC::NvencHevc), video_ext(VC::NvencH264)), ("265", "264"));
    }

    #[test]
    fn amf_and_qsv_lines() {
        let head = "-hide_banner -loglevel warning -nostdin -y -f yuv4mpegpipe -i - -map 0:v -vf";
        let tags = "setparams=color_primaries=bt2020:color_trc=smpte2084:colorspace=bt2020nc:field_mode=prog";
        for (codec, out, want) in [
            (
                VC::AmfAv1,
                "v.ivf",
                format!("{tags},format=p010le -c:v av1_amf -usage transcoding -quality high_quality -rc cqp -qp_i 88 -qp_p 88 -qp_b 88"),
            ),
            (
                VC::AmfHevc,
                "v.265",
                format!("{tags},format=p010le -c:v hevc_amf -usage transcoding -quality quality -rc cqp -qp_i 22 -qp_p 22 -profile:v main10"),
            ),
            (
                VC::AmfH264,
                "v.264",
                format!("{tags},format=nv12 -c:v h264_amf -usage transcoding -quality quality -rc cqp -qp_i 22 -qp_p 22 -qp_b 22"),
            ),
            (VC::QsvAv1, "v.ivf", format!("{tags},format=p010le -c:v av1_qsv -preset veryslow -global_quality 22")),
            (VC::QsvHevc, "v.265", format!("{tags},format=p010le -c:v hevc_qsv -preset veryslow -global_quality 22 -profile:v main10")),
            (VC::QsvH264, "v.264", format!("{tags},format=nv12 -c:v h264_qsv -preset veryslow -global_quality 22")),
        ] {
            assert_eq!(video_ext(codec), &out[2..]);
            let mut vo = codec.defaults();
            vo.extra = "-g 48".into();
            assert_eq!(line(codec, &vo, &hdr(), out), format!("{head} {want} -g 48 {out}"));
        }
        let mut vo = VC::QsvHevc.defaults();
        vo.ten_bit = false;
        let s = line(VC::QsvHevc, &vo, &Color::default(), "v.265");
        assert!(s.starts_with(&format!("{head} setparams=field_mode=prog,format=nv12 -c:v hevc_qsv")) && !s.contains("main10"), "{s}");
        for codec in [VC::AmfAv1, VC::AmfHevc, VC::AmfH264, VC::QsvAv1, VC::QsvHevc, VC::QsvH264] {
            let mut vo = codec.defaults();
            vo.extra = "-b:v 5M".into();
            let s = line(codec, &vo, &Color::default(), "v");
            assert!(s.contains("-b:v 5M") && !s.contains("-rc") && !s.contains("-qp_") && !s.contains("-global_quality"), "{s}");
        }
    }

    #[test]
    fn apple_lines() {
        let head = "-hide_banner -loglevel warning -nostdin -y -f yuv4mpegpipe -i - -map 0:v -vf";
        let tags = "setparams=color_primaries=bt2020:color_trc=smpte2084:colorspace=bt2020nc:field_mode=prog";
        for (codec, out, want) in [
            (VC::VtH264, "v.264", format!("{tags},format=nv12 -c:v h264_videotoolbox -prio_speed 0 -g 240 -bf 2 -q:v 58 -profile:v high")),
            (VC::VtHevc, "v.265", format!("{tags},format=p010le -c:v hevc_videotoolbox -prio_speed 0 -g 240 -bf 2 -q:v 58 -profile:v main10")),
        ] {
            assert_eq!(video_ext(codec), &out[2..]);
            let mut vo = codec.defaults();
            vo.extra = "-g 48".into();
            assert_eq!(line(codec, &vo, &hdr(), out), format!("{head} {want} -g 48 {out}"));
            for extra in ["-b:v 5M", "-global_quality 60"] {
                vo.extra = extra.into();
                let s = line(codec, &vo, &Color::default(), "v");
                assert!(s.contains(extra) && !s.contains("-q:v"), "{s}");
            }
            vo.extra.clear();
            vo.preset = 0;
            for (quality, q) in [(1, "-q:v 100 "), (51, "-q:v 1 ")] {
                vo.quality = quality;
                let s = line(codec, &vo, &Color::default(), "v");
                assert!(s.contains("-prio_speed 1 ") && s.contains(q), "{s}");
            }
        }
        let mut vo = VC::VtHevc.defaults();
        vo.ten_bit = false;
        let s = line(VC::VtHevc, &vo, &Color::default(), "v.265");
        assert!(s.starts_with(&format!("{head} setparams=field_mode=prog,format=nv12 -c:v hevc_videotoolbox")) && !s.contains("main10"), "{s}");
    }

    #[test]
    fn vceencc_and_qsvencc_lines() {
        let rigaya = |codec: VC, vo: &VideoOptions, color: &Color| strs(&encoder_args(codec, Program::Rigaya, vo, Content::Anime, color, FPS, &[], "v")).join(" ");
        let head = "--y4m -i - --interlace progressive --codec";
        let colour = "--colorprim bt2020 --transfer smpte2084 --colormatrix bt2020nc";
        let meta = " --master-display G(13250,34500)B(7500,3000)R(34000,16000)WP(15635,16450)L(10000000,1) --max-cll 1000,400";
        for (codec, name, depth, rate, meta) in [
            (VC::AmfAv1, "av1", 10, "--cqp 88:88:88 --preset slower", meta),
            (VC::AmfHevc, "hevc", 10, "--cqp 22:22:22 --preset slow", meta),
            (VC::AmfH264, "h264", 8, "--cqp 22:22:22 --preset slow", ""),
            (VC::QsvAv1, "av1", 10, "--icq 22 --quality best", meta),
            (VC::QsvHevc, "hevc", 10, "--icq 22 --quality best", meta),
            (VC::QsvH264, "h264", 8, "--icq 22 --quality best", ""),
        ] {
            let want = format!("{head} {name} --output-depth {depth} --log-level warn {rate} {colour}{meta} -o v");
            assert_eq!(rigaya(codec, &codec.defaults(), &hdr()), want);
            for extra in ["--vbr 5000", "--cbr=5000", "--la-icq 20"] {
                let mut vo = codec.defaults();
                vo.extra = extra.into();
                let s = rigaya(codec, &vo, &Color::default());
                assert!(s.contains(extra) && !s.contains("--cqp ") && !s.contains("--icq "), "{s}");
            }
        }
    }

    #[test]
    fn nvenc_cap_overrides_qvbr() {
        let vo = VC::NvencAv1.defaults();
        let mut share = crate::convert::scenes::max_bitrate_args(40_000);
        share.extend(crate::convert::scenes::cap_args(3900, 24));
        let s = strs(&encoder_args(VC::NvencAv1, Program::Ffmpeg, &vo, Content::Anime, &hdr(), FPS, &share, "v.ivf")).join(" ");
        let at = |p: &str| s.find(p).unwrap_or_else(|| panic!("{p} in {s}"));
        assert!(at("--qvbr 24") < at("--vbr 3900") && at("--vbr 3900") < at("--vbr-quality 24"), "{s}");
    }

    #[test]
    fn profiles_per_codec_and_content() {
        let x264 = "--aq-mode 3 --rc-lookahead 60 --keyint 240 --min-keyint 24";
        let x265 = "--no-sao --aq-mode 3 --qcomp 0.7 --rd 4 --no-strong-intra-smoothing --rc-lookahead 60 --keyint 240 --min-keyint 24";
        let psy = "--psy-rd 2.0 --psy-rdoq 1.5 --bframes 8 --cbqpoffs -2 --crqpoffs -2";
        let nv = "--tune uhq --multipass 2pass-full --lookahead 32 --lookahead-level 3 --aq --aq-temporal";
        for (codec, content, want) in [
            (VC::X264, Content::Anime, format!("{x264} --no-mbtree --qcomp 0.65 --aq-strength 0.7 --bframes 8 --deblock -1:-1")),
            (VC::X264, Content::Film, format!("{x264} --aq-strength 0.8 --qcomp 0.7 --deblock -2:-2")),
            (
                VC::X264,
                Content::Grain,
                format!("{x264} --no-mbtree --qcomp 0.7 --aq-strength 0.6 --deblock -2:-2 --no-dct-decimate --ipratio 1.3 --pbratio 1.2"),
            ),
            (VC::X265, Content::Anime, format!("{x265} --no-cutree --aq-strength 0.7 --deblock -1:-1 {psy}")),
            (VC::X265, Content::Film, format!("{x265} --aq-strength 0.8 --deblock -2:-2 {psy}")),
            (
                VC::X265,
                Content::Grain,
                format!("{x265} --no-cutree --aq-strength 0.6 --deblock -2:-2 --rskip 0 --ipratio 1.2 --pbratio 1.1 {psy}"),
            ),
            (VC::SvtAv1, Content::Anime, "--lineart-psy-bias 5 --texture-psy-bias 4".into()),
            (VC::SvtAv1, Content::Film, "--lineart-psy-bias 4 --texture-psy-bias 5".into()),
            (VC::SvtAv1, Content::Grain, "--lineart-psy-bias 3 --texture-psy-bias 7".into()),
            (VC::NvencAv1, Content::Anime, nv.to_string()),
            (VC::NvencAv1, Content::Film, nv.to_string()),
            (VC::NvencAv1, Content::Grain, format!("{nv} --tf-level 0")),
        ] {
            assert_eq!(strs(&profile_args(codec, content, FPS, false)).join(" "), want, "{codec:?} {content:?}");
            let mut vo = codec.defaults();
            vo.extra = "--mine 1".into();
            let s = strs(&encoder_args(codec, Program::Ffmpeg, &vo, content, &hdr(), FPS, &["--share".into(), "8".into()], "out")).join(" ");
            let end = if codec == VC::SvtAv1 { "-b out" } else if codec == VC::X264 { "-o out -" } else { "-o out" };
            assert!(s.ends_with(&format!(" {want} --share 8 --mine 1 {end}")), "{s}");
        }
    }

    #[test]
    fn a_tune_of_the_user_is_not_undone() {
        for (codec, extra, own) in [
            (VC::X264, "--tune animation", true),
            (VC::X264, "--tune=psnr", true),
            (VC::X264, "-t 2", false), // trellis
            (VC::X265, "--tune grain", true),
            (VC::X265, "-t grain", true),
            (VC::X265, "--aq-mode 1", false),
        ] {
            let mut vo = codec.defaults();
            vo.extra = extra.into();
            let s = strs(&encoder_args(codec, Program::Ffmpeg, &vo, Content::Grain, &Color::default(), FPS, &[], "out")).join(" ");
            assert!(s.contains("--rc-lookahead 60 --keyint 240 --min-keyint 24"), "{s}");
            for part in ["--aq-mode 3", "--aq-strength", "--qcomp", "--deblock", "--ipratio"] {
                assert_eq!(s.contains(part), !own, "{extra}: {part} in {s}");
            }
        }
        assert!(!own_tune(VC::NvencAv1, "--tune hq") && !own_tune(VC::SvtAv1, "--tune 0"));
    }

    #[test]
    fn clip_lines() {
        let v = VideoInfo { width: 1920, height: 1080, color: Color { full_range: true, ..Default::default() }, ..Default::default() };
        let s = Source { path: Path::new("a.mkv"), index: 1, info: &v, ten_bit: true, fps: FPS, range: None, delay: 0.0 };
        let pic = "-pix_fmt yuv420p10le -fps_mode cfr -r 24000/1001";
        let t = strs(&s.sample_args(Some(12.5), 72)).join(" ");
        assert!(t.ends_with(&format!("-ss 12.500000 -i a.mkv -map 0:1 -an -sn -dn -vf scale=out_range=tv {pic} -frames:v 72 -f yuv4mpegpipe -strict -1 pipe:1")));
        let t = strs(&s.chunk_args(Some(20.0), 480, "c.crc")).join(" ");
        let out = format!("-map 0:1 -an -sn -dn -vf scale=out_range=tv,setpts=PTS-0.4*1001/24000/TB {pic} -frames:v 480");
        assert!(t.ends_with(&format!("-ss 20.000000 -i a.mkv {out} -f yuv4mpegpipe -strict -1 pipe:1 {out} -c:v rawvideo -f framecrc c.crc")), "{t}");
        let t = strs(&s.probe_args(Some(20.0), 8, "p.crc")).join(" ");
        assert!(t.ends_with(&format!("-ss 20.000000 -i a.mkv {} -c:v rawvideo -f framecrc p.crc", out.replace("480", "8"))), "{t}");
        let t = strs(&s.chunk_args(None, 480, "c.crc")).join(" ");
        assert!(!t.contains("-ss") && !t.contains("setpts"));
        let t = strs(&s.scan_args("s.crc", "s.txt")).join(" ");
        assert!(t.contains(&format!("-vf scale=out_range=tv {pic} -c:v rawvideo -f framecrc s.crc -map 0:1")));
        assert!(t.ends_with("-vf scale=640:-2,scdet,metadata=mode=print:file=s.txt -fps_mode passthrough -f null -"));
        let t = strs(&s.packet_args("p.crc")).join(" ");
        assert!(t.ends_with("-i a.mkv -map 0:1 -c copy -f framecrc p.crc"));
    }

    #[test]
    fn audio_rates() {
        assert_eq!(audio_bitrate(160, 2, AudioCodec::Opus), 160);
        assert_eq!(audio_bitrate(160, 1, AudioCodec::Opus), 96);
        assert_eq!(audio_bitrate(160, 6, AudioCodec::Opus), 400);
        assert_eq!(audio_bitrate(160, 8, AudioCodec::Aac), 520);
        assert_eq!(audio_bitrate(320, 4, AudioCodec::Opus), 560);
        assert_eq!(audio_bitrate(320, 1, AudioCodec::Opus), 192);
        assert_eq!(layout_for(6), Some("5.1"));
        assert_eq!(layout_for(9), None);
        assert!(audio_is_target("opus", AudioCodec::Opus) && !audio_is_target("aac", AudioCodec::Opus) && audio_is_target("aac", AudioCodec::Aac));
    }

    #[test]
    fn audio_lines() {
        // with the options at their defaults, the lines of Opus and AAC
        for codec in [AudioCodec::Opus, AudioCodec::Aac] {
            let af = audio_chain(codec, 6, false, true, None, false);
            assert_eq!(
                strs(&audio_decoder_args(Path::new("s.mkv"), 1, &af, None)).join(" "),
                "-hide_banner -loglevel error -nostdin -progress pipe:2 -nostats -i s.mkv -map 0:1 -c:a pcm_f32le \
                 -bsf:a setts=ts=N -f null - -dec 0:0 \
                 -filter_complex [dec:0]aresample=async=1:first_pts=0,aformat=channel_layouts=5.1[a] -map [a] -c:a pcm_f32le -f wav pipe:1"
            );
        }
        let s = strs(&flac_args(Path::new("s.mkv"), 1, "x", 8, true, 0, "a.flac", None)).join(" ");
        assert!(s.ends_with("[dec:0]x[a] -map [a] -map_metadata -1 -map_chapters -1 -c:a flac -compression_level 8 -sample_fmt s16 a.flac"), "{s}");
        let s = strs(&flac_args(Path::new("s.mkv"), 1, "x", 10, true, 24, "a.flac", None)).join(" ");
        assert!(s.contains("[dec:0]x[a]") && s.ends_with("-compression_level 10 -sample_fmt s32 -bits_per_raw_sample 24 a.flac"), "{s}");
        let s = strs(&flac_args(Path::new("s.mkv"), 1, "x", 5, false, 16, "a.flac", None)).join(" ");
        assert!(s.contains("[dec:0]x,aresample=out_sample_fmt=s16:dither_method=triangular[a]") && s.ends_with("-compression_level 5 -sample_fmt s16 a.flac"), "{s}");
        let s = strs(&peak_args(Path::new("s.mkv"), 1, "x", None)).join(" ");
        assert!(s.contains("-loglevel info") && s.ends_with("[dec:0]x,aformat=sample_fmts=flt,astats=measure_overall=Peak_level:measure_perchannel=none[a] -map [a] -f null -"), "{s}");
    }

    #[test]
    fn audio_rate_modes() {
        assert_eq!((Options::default().opus_rate, Options::default().aac_rate), (RateMode::Vbr, RateMode::Vbr));
        let o = Options::default();
        let opus = |rate, extra| strs(&opus_args(rate, 160, extra, "a.opus")).join(" ");
        assert_eq!(opus(o.opus_rate, ""), "--quiet --ignorelength --bitrate 160 - a.opus");
        assert_eq!(opus(RateMode::Cvbr, ""), "--quiet --ignorelength --bitrate 160 --cvbr - a.opus");
        assert_eq!(opus(RateMode::Cbr, "--framesize 40"), "--quiet --ignorelength --bitrate 160 --hard-cbr --framesize 40 - a.opus");
        let qaac = |rate, n| strs(&qaac_args(rate, n, "", "a.m4a")).join(" ");
        assert_eq!(qaac(RateMode::Cvbr, 160), "--silent --ignorelength --no-delay -v 160 -o a.m4a -");
        assert_eq!(qaac(RateMode::Vbr, 109), "--silent --ignorelength --no-delay -V 109 -o a.m4a -");
        assert_eq!(qaac(RateMode::Abr, 160), "--silent --ignorelength --no-delay -a 160 -o a.m4a -");
        assert_eq!(qaac(RateMode::Cbr, 160), "--silent --ignorelength --no-delay -c 160 -o a.m4a -");
    }

    #[test]
    fn a_rate_mode_of_the_user_replaces_ours_for_qaac() {
        for extra in ["-v 96", "-V91", "-c256", "-a 128", "--cvbr 96", "--tvbr=91", "--cbr 128", "--abr=128"] {
            let s = strs(&qaac_args(RateMode::Cvbr, 160, extra, "a.m4a")).join(" ");
            assert_eq!(s, format!("--silent --ignorelength --no-delay {extra} -o a.m4a -"));
        }
        for extra in ["--he", "-q 2", "--artist=x", "-r 44100"] {
            let s = strs(&qaac_args(RateMode::Cvbr, 160, extra, "a.m4a")).join(" ");
            assert_eq!(s, format!("--silent --ignorelength --no-delay -v 160 {extra} -o a.m4a -"));
        }
    }

    #[test]
    fn audio_filter_chains() {
        let base = "aresample=async=1:first_pts=0";
        let down = "aresample=async=1:first_pts=0:ochl=stereo:rematrix_maxval=1";
        for codec in [AudioCodec::Opus, AudioCodec::Aac] {
            assert_eq!(audio_chain(codec, 2, true, false, None, false), format!("{base},aformat=channel_layouts=stereo"));
            assert_eq!(audio_chain(codec, 6, true, false, None, false), down);
        }
        assert_eq!(audio_chain(AudioCodec::Flac, 6, false, false, None, false), base);
        assert_eq!(audio_chain(AudioCodec::Flac, 6, false, true, None, false), format!("{base},aformat=channel_layouts={MP4_FLAC_LAYOUTS}"));
        assert_eq!(audio_chain(AudioCodec::Flac, 1, true, false, None, false), base);
        assert_eq!(audio_chain(AudioCodec::Flac, 6, true, true, Some(-3.0), false), format!("{down},volume=-3dB"));
        assert_eq!(audio_chain(AudioCodec::Flac, 2, false, false, Some(12.0), true), format!("{base},volume=12dB,alimiter=level=0:limit=0.891:latency=1"));
        assert_eq!((out_channels(6, true), out_channels(6, false), out_channels(1, true)), (2, 6, 1));
        assert_eq!(audio_bitrate(160, out_channels(6, true), AudioCodec::Opus), 160);
    }

    #[test]
    fn peaks() {
        assert_eq!(parse_peak("[Parsed_astats_2 @ 0] Peak level dB: -20.5"), Some(-20.5));
        assert_eq!(parse_peak("Peak level dB: -inf"), Some(f64::NEG_INFINITY));
        for bad in ["", "Peak level dB: loud", "Peak level dB: nan", "RMS level dB: -3"] {
            assert_eq!(parse_peak(bad), None, "{bad}");
        }
        assert_eq!(normalize_gain(-21.0), Some(20.0));
        assert_eq!(normalize_gain(0.0), Some(-1.0));
        assert_eq!(normalize_gain(-1.05), None);
        assert_eq!(normalize_gain(-90.3), None);
        assert_eq!(normalize_gain(f64::NEG_INFINITY), None);
    }

    #[test]
    fn a_track_in_the_target_codec_is_encoded_only_when_its_sound_changes() {
        let re = audio_reencodes;
        assert!(!re("aac", 2, AudioCodec::Aac, false, Volume::Original));
        assert!(!re("flac", 2, AudioCodec::Flac, true, Volume::Original));
        assert!(re("flac", 6, AudioCodec::Flac, true, Volume::Original));
        assert!(re("opus", 2, AudioCodec::Opus, false, Volume::Gain(3)));
        assert!(re("aac", 2, AudioCodec::Aac, false, Volume::Normalize));
        assert!(re("ac3", 2, AudioCodec::Flac, false, Volume::Original));
        assert!(!re("ac3", 6, AudioCodec::Copy, true, Volume::Gain(3)));
    }

    fn track(kind: Kind, tid: u32) -> MuxTrack {
        MuxTrack { kind, tid, lang: "eng".into(), title: "T".into(), default: true, forced: false, video: None, tags: None, sync_ms: None }
    }

    #[test]
    fn mux_line() {
        let mut v = track(Kind::Video, 0);
        v.video = Some(EncodedVideo { fps: (24000, 1001), dar: Some((64, 27)), color: hdr() });
        let mut au = track(Kind::Audio, 1);
        au.sync_ms = Some(-500);
        let inputs = vec![
            MuxInput { file: "v.265".into(), primary: false, chapters: false, attachments: false, chapter_sync_ms: None, tracks: vec![v] },
            MuxInput {
                file: "D:\\a & b\\s.mkv".into(),
                primary: true,
                chapters: true,
                attachments: false,
                chapter_sync_ms: Some(-500),
                tracks: vec![au, track(Kind::Subtitle, 2)],
            },
        ];
        let a = mux_args("o.mkv.part", &inputs, &[(0, 0), (1, 1), (1, 2)], Some(10000));
        let s = a.join(" ").replace(tools::ENGLISH, "en");
        assert!(s.starts_with("--gui-mode --ui-language en -o o.mkv.part --timestamp-scale 10000 --video-tracks 0 -A -S --language 0:eng --track-name 0:T"));
        assert!(s.contains("--default-duration 0:24000/1001p --aspect-ratio 0:64/27 --color-range 0:1 --color-matrix-coefficients 0:9"));
        assert!(s.contains("--max-content-light 0:1000 --max-frame-light 0:400 --chromaticity-coordinates 0:0.68,0.32,0.265,0.69,0.15,0.06"));
        assert!(s.contains("--no-chapters --no-attachments =v.265 -D --audio-tracks 1 --subtitle-tracks 2"));
        assert!(s.contains("--sync 1:-500"));
        assert!(s.contains("--chapter-sync -500 --no-attachments =D:\\a & b\\s.mkv --track-order 0:0,1:1,1:2"));
        assert!(!s.contains("--sync 2:"));
        assert!(!s.contains("--tags"));
        let mut tagged = track(Kind::Video, 0);
        tagged.tags = Some("enctags0.xml".into());
        let inputs = [MuxInput { file: "v.ivf".into(), primary: false, chapters: false, attachments: false, chapter_sync_ms: None, tracks: vec![tagged] }];
        assert!(mux_args("o.mkv", &inputs, &[(0, 0)], None).join(" ").contains("--tags 0:enctags0.xml --no-chapters --no-attachments =v.ivf"));
    }

    fn settings_of(codec: VC, program: Program, extra: &str) -> String {
        let mut o = Options { video: codec, ..Default::default() };
        let vo = o.vo_mut();
        vo.extra = extra.into();
        let args = encoder_args(codec, program, vo, Content::Film, &hdr(), FPS, &[], "v0.out");
        settings_text(codec, program, &args)
    }

    #[test]
    fn settings_for_each_encoder_name_no_file() {
        for (codec, program, has) in [
            (VC::SvtAv1, Program::Ffmpeg, "crf="),
            (VC::NvencAv1, Program::Ffmpeg, "codec=av1 / qvbr="),
            (VC::AmfHevc, Program::Ffmpeg, "c:v=hevc_amf / usage=transcoding"),
            (VC::QsvAv1, Program::Ffmpeg, "c:v=av1_qsv / preset="),
            (VC::VtHevc, Program::Ffmpeg, "c:v=hevc_videotoolbox / prio_speed=0"),
            (VC::AmfAv1, Program::Rigaya, "codec=av1"),
            (VC::QsvHevc, Program::Rigaya, "codec=hevc"),
        ] {
            let s = settings_of(codec, program, "");
            assert!(s.contains(has), "{s}");
            for no in ["stdin", "v0.out", "yuv4mpegpipe", "y4m", "progress", "log", "banner", "nostdin", "map=", "i=", " - ", "\\"] {
                assert!(!s.split(" / ").any(|o| o == no || o.starts_with(&format!("{no}="))) && !s.contains("v0.out"), "{no}: {s}");
            }
        }
    }

    #[test]
    fn settings_keep_values_and_drop_paths() {
        let extra = r#"--film-grain 8 --sharpness=-2 --qp-scale -3 --fgs-table "C:\Users\me\g.tbl" --rpu=D:/x/r.bin --stats /tmp/s --qpfile frames.txt --flag --lp 4 --rate 24000/1001 --tune 0 --tune 1"#;
        let s = settings_of(VC::SvtAv1, Program::Ffmpeg, extra);
        assert!(s.ends_with("film-grain=8 / sharpness=-2 / qp-scale=-3 / flag / rate=24000/1001 / tune=0 / tune=1"), "{s}");
        // -b is NVEncC's B-frames, SVT-AV1's output
        assert!(settings_of(VC::NvencAv1, Program::Ffmpeg, "-b 4").ends_with("/ b=4"));
        let s = settings_of(VC::AmfAv1, Program::Ffmpeg, "-b:v 5M -vf movie=/a/b -x y/z=C:/q");
        assert!(s.ends_with("/ b:v=5M"), "{s}");
        let kept = "-b:v 2.5M -level 5.1 -profile high@5.1 -vf scale=-2:-2,setparams=range=tv";
        let s = settings_of(VC::AmfAv1, Program::Ffmpeg, kept);
        assert!(s.ends_with("/ b:v=2.5M / level=5.1 / profile=high@5.1 / vf=scale=-2:-2,setparams=range=tv"), "{s}");
        for leak in [
            r#"--vpp-subburn "filename=John Smith.srt,charcode=utf-8""#,
            "--vpp-subburn filename=John.srt,scale=1.5",
            r#"-vf "subtitles='John Smith.srt'""#,
            "--vpp-libplacebo-shader shader=John.glsl,x=1",
            r#"--fgs-table "subs/John Smith/grain""#,
            r#"-metadata:s:v title="John Smith""#,
            r#"--video-metadata "artist=John Smith""#,
        ] {
            let s = settings_of(VC::NvencAv1, Program::Ffmpeg, leak);
            assert!(!s.contains("John") && !s.contains("Smith"), "{leak}: {s}");
        }
    }

    #[test]
    fn settings_of_pieces_keep_what_is_the_same() {
        let piece = |a: &str| split_args(a).iter().map(|s| os(s)).collect::<Vec<_>>();
        let pieces = [piece("--crf 30 --zone 1 --preset 4 -b c0.ivf"), piece("--crf 30 --zone 2 --preset 4 -b c1.ivf")];
        assert_eq!(common_settings(VC::SvtAv1, Program::Ffmpeg, &pieces), "crf=30 / preset=4");
    }

    #[test]
    fn encoder_name_and_version() {
        let text = |c, p, b: &str| encoder_text(c, p, b, true);
        let nv = "NVEncC (x64) 9.44 (r4350) by rigaya, Dec 13 2026 05:07:48 (VC 1944/Win)\n  [NVENC API v13.1, CUDA 11.8]";
        assert_eq!(text(VC::NvencHevc, Program::Ffmpeg, nv), "NVEncC 9.44 (r4350):[Windows][VC 1944][64 bit] 10bit");
        let vce = nv.replace("NVEncC", "VCEEncC");
        assert_eq!(text(VC::AmfAv1, Program::Rigaya, &vce), "VCEEncC 9.44 (r4350):[Windows][VC 1944][64 bit] 10bit");
        let svt = "SVT-AV1 [5fish] v2.3.261212 (release)\n";
        assert_eq!(text(VC::SvtAv1, Program::Ffmpeg, svt), "SVT-AV1 [5fish] v2.3.261212:[Windows][64 bit] 10bit");
        let built = format!("{svt}Svt[info]: SVT [build]  : Clang 22.1.8 / 261213");
        assert_eq!(text(VC::SvtAv1, Program::Ffmpeg, &built), "SVT-AV1 [5fish] v2.3.261212:[Windows][Clang 22.1.8][64 bit] 10bit");
        let ff = "ffmpeg version N-1-gabc Copyright (c) 2000-2026 the FFmpeg developers";
        assert_eq!(encoder_text(VC::QsvH264, Program::Ffmpeg, ff, false), "h264_qsv, FFmpeg N-1-gabc:[Windows][64 bit] 8bit");
        assert_eq!(encoder_text(VC::VtHevc, Program::Ffmpeg, ff, true), "hevc_videotoolbox, FFmpeg N-1-gabc:[macOS][arm64] 10bit");
        for (c, p, name) in [(VC::SvtAv1, Program::Ffmpeg, "SVT-AV1"), (VC::NvencAv1, Program::Ffmpeg, "NVEncC"), (VC::QsvAv1, Program::Rigaya, "QSVEncC"), (VC::AmfH264, Program::Ffmpeg, "h264_amf")] {
            assert_eq!(text(c, p, "something else"), name);
        }
    }

    #[test]
    fn tags_are_escaped_and_only_for_encoders_that_write_nothing() {
        let x = tags_xml("a<b>", "p=1&2 / q=\u{1}\n3");
        assert!(x.contains("<Name>ENCODER</Name><String>a&lt;b&gt;</String>"), "{x}");
        assert!(x.contains("<Name>ENCODER_SETTINGS</Name><String>p=1&amp;2 / q=3</String>"), "{x}");
        assert!(!tagged(VC::X264) && !tagged(VC::X265) && !tagged(VC::Copy));
        assert!(tagged(VC::SvtAv1) && tagged(VC::NvencH264) && tagged(VC::AmfAv1) && tagged(VC::QsvHevc));
    }

    #[test]
    fn mp4_line() {
        let s = strs(&mp4_args("t.mkv", "o.mp4", &[0, 1, 3], &[0], Some(mp4_timescale((24000, 1001))))).join(" ");
        assert_eq!(
            s,
            "-hide_banner -loglevel error -nostdin -progress pipe:2 -nostats -i t.mkv -map 0:0 -map 0:1 -map 0:3 -map_chapters 0 -c copy -c:s mov_text \
             -strict -2 -movflags +faststart -tag:v:0 hvc1 -video_track_timescale 24000 -f mp4 o.mp4"
        );
        assert_eq!(mp4_timescale((25, 1)), 10000);
        assert_eq!(mp4_timescale((30000, 1001)), 30000);
        assert!(mp4_can_carry(Kind::Subtitle, "subrip") && !mp4_can_carry(Kind::Subtitle, "hdmv_pgs_subtitle"));
        assert!(!mp4_can_carry(Kind::Video, "vp8") && !mp4_can_carry(Kind::Audio, "wmav2"));
    }

    #[test]
    fn subtitles_are_timed_by_the_pictures_numbers() {
        let color = Color { matrix: Some(1), ..Color::default() };
        let mut b = Burn { file: "burn.ass".into(), ..Default::default() };
        let graph = |b: &Burn, first, color: &Color| {
            let a = b.burn_args(first, (24000, 1001), color, 720, 576, Some((16, 9)), false);
            let at = a.iter().position(|x| x == "-vf").unwrap();
            a[at + 1].to_string_lossy().into_owned()
        };
        assert_eq!(graph(&b, 0, &color), "settb=1/90000,setpts=((N+0)*1001/24000+0.0002+0.000000)/TB,setparams=colorspace=bt709,ass=burn.ass,setpts=N*1001/24000/TB");
        (b.fonts, b.zero) = (true, 1.4);
        assert_eq!(graph(&b, 960, &Color::default()), "settb=1/90000,setpts=((N+960)*1001/24000+0.0002+1.400000)/TB,ass=burn.ass:fontsdir=fonts,setpts=N*1001/24000/TB");
        let a = b.burn_args(0, (25, 1), &color, 320, 180, None, false);
        assert!(a.windows(2).any(|w| w[0] == "-loglevel" && w[1] == "info") && a.ends_with(&["pipe:1".into()]));
        assert!(a.windows(2).any(|w| w[0] == "-r" && w[1] == "25/1"));
        let text = Burn { file: "burn.text.mkv".into(), ..Default::default() };
        for (dar, drawn) in [(None, "subtitles=burn.text.mkv"), (Some((16, 9)), "subtitles=burn.text.mkv:original_size=1024x576")] {
            let a = text.burn_args(0, (25, 1), &Color::default(), 720, 576, dar, false);
            let at = a.iter().position(|x| x == "-vf").unwrap();
            assert_eq!(a[at + 1].to_string_lossy(), format!("settb=1/90000,setpts=((N+0)*1/25+0.0002+0.000000)/TB,{drawn},setpts=N*1/25/TB"));
        }
    }

    #[test]
    fn picture_subtitles_are_placed_on_the_picture() {
        assert_eq!(placed(None, 1920, 800, None), (1920, 800, 0, 0));
        assert_eq!(placed(Some((720, 576)), 1920, 1080, None), (1920, 1080, 0, 0));
        let hd = Some((1920, 1080));
        assert_eq!(placed(hd, 1920, 800, None), (1920, 1080, 0, -140));
        assert_eq!(placed(hd, 1440, 1080, None), (1920, 1080, -240, 0));
        assert_eq!(placed(hd, 720, 576, Some((16, 9))), (720, 576, 0, 0));
        assert_eq!(placed(hd, 1280, 720, None), (1280, 720, 0, 0));
    }

    #[test]
    fn picture_subtitles_are_laid_over_the_video() {
        let color = Color { matrix: Some(1), ..Color::default() };
        let pictures = Pictures { canvas: None, ntsc: false, first: 0.0, starts: vec![0.0, 10.0] };
        let mut b = Burn { file: "burn.pic.mkv".into(), pictures: Some(pictures), ..Default::default() };
        let line = |b: &Burn, first, color: &Color, ten_bit| b.burn_args(first, (25, 1), color, 320, 180, None, ten_bit).iter().map(|x| x.to_string_lossy().into_owned()).collect::<Vec<_>>().join(" ");
        assert_eq!(
            line(&b, 0, &color, false),
            "-hide_banner -loglevel info -nostdin -progress pipe:2 -nostats -f yuv4mpegpipe -i pipe:0 -copyts -i burn.pic.mkv -filter_complex \
             [0:v]settb=1/90000,setpts=((N+0)*1/25+0.0006+0.000000)/TB,setparams=colorspace=bt709[v];[1:s]scale=320:180:out_color_matrix=bt709:out_range=tv,format=yuva420p,setparams=colorspace=bt709[s];\
             [v][s]overlay=0:0:eof_action=pass:format=yuv420,setpts=N*1/25/TB[o] -map [o] -r 25/1 -f yuv4mpegpipe -strict -1 pipe:1"
        );
        let ten = line(&b, 300, &Color::default(), true);
        assert!(ten.contains("-ss 9.900000 -copyts -i burn.pic.mkv"), "{ten}");
        assert!(ten.contains("setparams=colorspace=unknown[v];[1:s]scale=320:180:out_color_matrix=smpte170m:out_range=tv,format=yuva420p10le,setparams=colorspace=unknown[s];[v][s]overlay=0:0:eof_action=pass:format=yuv420p10,"), "{ten}");
        b.pictures.as_mut().unwrap().first = 1.5;
        assert!(line(&b, 300, &color, false).contains("-ss 8.400000 -copyts"));
        assert!(!line(&b, 0, &color, false).contains("-ss"));
        // a line rounded up to after the picture it starts on is that picture's
        b.pictures = Some(Pictures { canvas: None, ntsc: false, first: 0.0, starts: vec![0.0, 10.0005, 14.0007] });
        assert!(line(&b, 250, &color, false).contains("-ss 9.900500 -copyts"));
        assert!(line(&b, 350, &color, false).contains("-ss 9.900500 -copyts"));
    }

    #[test]
    fn subtitles_on_a_cropped_or_hdr_picture() {
        let line = |b: &Burn| b.burn_args(0, (25, 1), &Color::default(), 320, 140, None, false).iter().map(|x| x.to_string_lossy().into_owned()).collect::<Vec<_>>().join(" ");
        let full = Some((320, 180, 0, 20));
        let mut b = Burn { file: "burn.ass".into(), fonts: true, full, signs: true, ..Default::default() };
        assert!(line(&b).contains("TB,pad=320:180:0:20,ass=burn.signs.ass:fontsdir=fonts,crop=320:140:0:20,ass=burn.ass:fontsdir=fonts,setpts="), "{}", line(&b));
        b.only_signs = true;
        assert!(line(&b).contains("crop=320:140:0:20,setpts="), "{}", line(&b));
        (b.signs, b.only_signs, b.fonts) = (false, false, false);
        assert!(line(&b).contains("TB,ass=burn.ass,setpts="), "{}", line(&b));
        let text = Burn { file: "burn.text.mkv".into(), full, hdr: Some(16), ..Default::default() };
        assert!(line(&text).contains(",subtitles=burn.text.mkv:force_style='PrimaryColour=&H00949494',setpts="), "{}", line(&text));
        // made for 1280x720: drawn on the full picture, then the crop's offset is taken off
        let pictures = Pictures { canvas: Some((1280, 720)), ntsc: false, first: 0.0, starts: Vec::new() };
        let mut b = Burn { file: "burn.pic.mkv".into(), pictures: Some(pictures), full, ..Default::default() };
        assert!(line(&b).contains("[1:s]scale=320:180:") && line(&b).contains("[v][s]overlay=0:-20:eof_action=pass"), "{}", line(&b));
        b.hdr = Some(18);
        b.moves = Some(["x=0".into(), "/y=burn.uy".into(), "x=0".into(), "y=60".into()]);
        let got = line(&b);
        assert!(got.contains(r"[1:s]format=gbrap16,lutrgb=r='65535*if(lte(val/65535\,.04045)\,") && got.contains(",scale=320:180:"), "{got}");
        assert!(
            got.contains(
                "[s];[s]split[a][b];[a]crop=iw:90:0:0[u];[b]crop=iw:90:0:90[l];[v][u]overlay=x=0:/y=burn.uy:eof_action=pass:format=yuv420[w];\
                 [w][l]overlay=x=0:y=60:eof_action=pass:format=yuv420,setpts=N*1/25/TB[o]"
            ),
            "{got}"
        );
    }

    #[test]
    fn hdr_is_made_sdr_before_the_subtitles() {
        let hdr = |transfer| Color { primaries: Some(9), transfer: Some(transfer), matrix: Some(9), ..Color::default() };
        let card = "setparams=colorspace=bt2020nc:color_primaries=bt2020:color_trc=smpte2084:range=tv,\
                    libplacebo=colorspace=bt709:color_primaries=bt709:color_trc=bt709:range=tv:format=yuv420p10:tonemapping=mobius";
        assert_eq!(tone_filters(true, &hdr(16), true), card);
        assert_eq!(tone_filters(true, &Color { transfer: Some(16), ..Color::default() }, true), card);
        assert_eq!(
            tone_filters(false, &hdr(18), false),
            "setparams=colorspace=bt2020nc:color_primaries=bt2020:color_trc=arib-std-b67:range=tv,\
             zscale=t=linear:npl=203,format=gbrpf32le,zscale=p=bt709,tonemap=mobius:desat=0:peak=4.93,zscale=t=bt709:m=bt709:r=tv:d=error_diffusion,format=yuv420p"
        );
        let matrix = |card, n| tone_filters(card, &Color { matrix: Some(n), ..hdr(16) }, true).split(':').next().unwrap().to_string();
        for n in [0, 11, 12] {
            assert_eq!([matrix(true, n), matrix(false, n)], ["setparams=colorspace=bt2020nc"; 2], "{n}");
        }
        assert_eq!([matrix(true, 10), matrix(false, 10)], ["setparams=colorspace=bt2020c", "setparams=colorspace=bt2020nc"]);
        assert_eq!(
            strs(&tone_args("x", (24000, 1001))).join(" "),
            "-hide_banner -loglevel error -nostdin -progress pipe:2 -nostats -f yuv4mpegpipe -i pipe:0 -vf x -r 24000/1001 -f yuv4mpegpipe -strict -1 pipe:1"
        );
        let line = |b: Burn| strs(&b.burn_args(0, (25, 1), &sdr_color(), 320, 180, None, false)).join(" ");
        let text = Burn { file: "burn.ass".into(), tone: Some("x".into()), ..Default::default() };
        assert!(line(text).contains("-vf x,settb=1/90000,setpts=((N+0)*1/25+0.0002+0.000000)/TB,setparams=colorspace=bt709,ass=burn.ass,"));
        let pictures = Some(Pictures { canvas: None, ntsc: false, first: 0.0, starts: Vec::new() });
        let pictures = Burn { file: "burn.pic.mkv".into(), pictures, tone: Some("x".into()), ..Default::default() };
        assert!(line(pictures).contains("[0:v]x,settb=1/90000,setpts=((N+0)*1/25+0.0006+0.000000)/TB,setparams=colorspace=bt709[v];"));
    }

    #[test]
    fn extraction_names() {
        let t = Track {
            kind: Kind::Subtitle,
            index: 3,
            mkv_id: Some(3),
            file: None::<PathBuf>,
            codec: "subrip".into(),
            lang: "pt-BR".into(),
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
        };
        assert_eq!(extract_name("ep1", &t), "ep1.track3.pt-BR.srt");
        assert_eq!(extract_ext("pcm_s16le"), "wav");
        assert_eq!(extract_ext("whatever"), "bin");
    }
}
