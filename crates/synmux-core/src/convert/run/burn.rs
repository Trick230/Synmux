// Subtitles burned into the picture: the file the drawing step reads, and what is noted about it.
use super::*;
use crate::convert::{burned, retime};
use std::collections::VecDeque;

/// In the copy of the source's own picture tracks the container's start is here: room for a packet before it, none
/// negative (Matroska would shift them all) and none so late that a .sup's times wrap.
const OWN_ZERO: f64 = 10.0;

/// What the preview reads of the source's own tracks before its picture and after it, in seconds.
const BEFORE: f64 = 60.0;
const AFTER: f64 = 10.0;

/// Whether subtitles of `codec` are pictures that can be drawn.
pub(super) fn of_pictures(codec: &str) -> bool {
    matches!(codec, "hdmv_pgs_subtitle" | "dvd_subtitle" | "dvb_subtitle")
}

/// Whether the drawing step failed by itself: not when it says the encoder left first, or that nothing came in.
pub(super) fn failed_by_itself(ok: bool, tail: &VecDeque<String>) -> bool {
    const OTHERS: [&str; 4] = ["Error muxing a packet", "Error writing trailer", "Could not write header", "Error opening input"];
    !ok && !tail.iter().any(|l| OTHERS.iter().any(|m| l.contains(m)))
}

impl Runner<'_> {
    /// The drawing step's arguments; None: nothing is drawn. `first`: the number of its first picture in the encode.
    pub(super) fn drawing(&self, first: u64, fps: (u32, u32), info: &VideoInfo, ten_bit: bool) -> Option<Vec<OsString>> {
        let (info, ten_bit) = (&self.toned(info), self.depth(ten_bit));
        match &self.burn {
            Some(b) => Some(b.burn_args(first, fps, &encode::effective_color(info), info.width, info.height, info.dar, ten_bit)),
            None => self.tone.as_ref().map(|t| encode::tone_args(&t.filters, fps)),
        }
    }

    /// Notes the fonts the drawing step `p` did not find.
    pub(super) fn note_fonts(&mut self, p: &Proc) {
        let fonts = lock(&p.prog).fonts.clone();
        for (asked, _) in fonts.iter().filter(|f| process::missing_font(&f.0, &f.1)) {
            self.note(format!("Font {asked} not found, Arial used"));
        }
    }

    /// Whether `t` is WebVTT as mkvmerge stores it in Matroska, which ffmpeg cannot read.
    pub(super) fn mkv_webvtt(&self, t: &Track) -> bool {
        t.codec == "none" && probe::mkv_info(&self.tools, &self.track_src(t)).is_some_and(|m| m.matroska && m.tracks.iter().any(|x| Some(x.id) == t.mkv_id && x.codec == "WebVTT"))
    }

    /// Writes track `i` as burn.ass (styled), burn.text.mkv or burn.pic.mkv (pictures), with the source's own times,
    /// and its fonts into `fonts`. None: it has no lines. `near`: only the lines around this time of the encode are
    /// wanted (the preview).
    pub(super) fn prepare_burn(&mut self, i: usize, near: Option<f64>) -> R<Option<encode::Burn>> {
        let made = if of_pictures(&self.job.media.tracks[i].codec) { self.burn_pictures(i, near) } else { self.burn_file(i, near) };
        let made = made.map_err(|e| match e {
            Fail::Msg(why) => Fail::msg(format!("Track {} cannot be burned in: {why}", i + 1)),
            e => e,
        });
        for name in ["burn.mkv", "burn.vtt", "burn.sup", "burn.pic.crc", "burn.list"] {
            let _ = std::fs::remove_file(self.tmp.join(name));
        }
        made
    }

    /// What the drawing step needs of a crop and of HDR, once it is known what the encoder gets: `out`, made of
    /// `source` by `plan`.
    pub(super) fn finish_burn(&mut self, plan: Option<&filter::Plan>, source: &VideoInfo, out: &VideoInfo) -> R<()> {
        let Some(mut b) = self.burn.take() else { return Ok(()) };
        let size = (out.width, out.height);
        if let Some(p) = plan {
            let t = filter::turned(source, self.o.filters.rotate);
            let shape = |(w, h): (u32, u32), dar: Option<(u32, u32)>| dar.map_or(w as f64 / h as f64, |(n, d)| n as f64 / d as f64);
            // the input's pixels are the source's
            let before = shape(p.input, None) * shape((t.width & !1, t.height & !1), t.dar) / shape((t.width & !1, t.height & !1), None);
            if self.o.filters.script.is_some() && (shape(size, out.dar) / before - 1.0).abs() > 0.01 {
                self.note("The script changed the picture's shape: the burned-in subtitles are fitted to the new one".into());
            } else {
                let full = burned::full_picture(p.input, p.kept, size);
                b.full = Some(full).filter(|&f| f != (size.0, size.1, 0, 0));
            }
        }
        let transfer = encode::effective_color(out).transfer;
        b.hdr = transfer.filter(|_| burned::is_hdr(transfer));
        b.tone = self.tone.as_ref().map(|t| t.filters.clone());
        if b.pictures.is_some() {
            self.fit_pictures(&mut b, out)?;
        } else if b.file.ends_with(".mkv") {
            if let Some(t) = b.hdr {
                self.colour_text(&b.file, t)?;
            }
        } else if b.full.is_some() || b.hdr.is_some() {
            let mut text = self.burn_text(&b.file)?;
            if let Some(t) = b.hdr {
                text = burned::ass_colours(&text, t);
            }
            if let Some(full) = b.full {
                let (signs, lines) = burned::split_ass(&text, full, size);
                (b.signs, b.only_signs) = (signs.is_some(), lines.is_none());
                if let Some(signs) = signs {
                    self.burn_write("burn.signs.ass", &signs)?;
                }
                text = lines.unwrap_or_default();
            }
            self.burn_write(&b.file, &text)?;
        }
        self.burn = Some(b);
        Ok(())
    }

    /// The input arguments that read the source `src` only around `near`; its times then count from the file's start.
    fn burn_window(&self, src: &Path, near: f64) -> R<Vec<OsString>> {
        // `-ss` alone does not stop the reading; the concat demuxer does, at `outpoint` (in the file's own clock)
        let path = src.to_string_lossy().replace('\'', r"'\''");
        let to = self.job.media.start + near + AFTER;
        self.burn_write("burn.list", &format!("ffconcat version 1.0\nfile '{path}'\nduration 1000000\noutpoint {to:.6}\n"))?;
        // even `-ss 0` seeks to the first key picture and drops the lines before it
        let from = format!("{:.6}", near - BEFORE);
        let seek = (near > BEFORE).then_some(["-ss", &from]).into_iter().flatten();
        Ok(seek.chain(["-f", "concat", "-safe", "0", "-i", "burn.list"]).map(os).collect())
    }

    fn burn_text(&self, name: &str) -> R<String> {
        std::fs::read_to_string(self.tmp.join(name)).map_err(|e| Fail::msg(format!("Cannot read the subtitles: {e}")))
    }

    fn burn_write(&self, name: &str, text: &str) -> R<()> {
        std::fs::write(self.tmp.join(name), text).map_err(|e| Fail::msg(format!("Cannot write the subtitles: {e}")))
    }

    fn burn_ffmpeg(&mut self, args: &[&str]) -> R<()> {
        let args: Vec<OsString> = ["-hide_banner", "-loglevel", "error", "-nostdin", "-y", "-progress", "pipe:2", "-nostats"].iter().chain(args).map(|s| os(s)).collect();
        let ff = self.tools.ffmpeg.clone();
        let p = self.run_tool("ffmpeg", &ff, &args, Flavor::Ffmpeg, self.job.media.duration)?;
        if !p.ok() {
            return Err(self.failed(&p));
        }
        Ok(())
    }

    /// Moves what picture subtitles would draw outside the picture into it.
    fn fit_pictures(&mut self, b: &mut encode::Burn, out: &VideoInfo) -> R<()> {
        let Some(p) = &b.pictures else { return Ok(()) };
        let (w, h, x, y) = b.drawn(p.canvas, out.width, out.height, out.dar);
        if (w, h, x, y) == (out.width, out.height, 0, 0) {
            return Ok(());
        }
        self.begin_hold("Muxing");
        let half = h / 4 * 2;
        let part = |from: &str, rows: u32, top: u32, to: &str, pad: &str| format!("[{from}]crop=iw:{rows}:0:{top},bbox=min_val=1,metadata=print:file={to}[{pad}]");
        // taking the alpha first is much faster, but fails if the decoder changes the size on the way (DVB: unknown at first)
        let alpha = if p.canvas.is_some() { format!("alphaextract,scale={w}:{h}") } else { format!("scale={w}:{h},format=yuva420p,alphaextract") };
        let graph = format!("[0:s]{alpha},split[a][b];{};{}", part("a", half, 0, "burn.up.txt", "x"), part("b", h - half, half, "burn.low.txt", "y"));
        let mut args = vec!["-copyts"];
        if p.ntsc {
            args.extend(["-canvas_size", "720x480"]);
        }
        args.extend(["-i", &b.file, "-filter_complex", &graph, "-map", "[x]", "-f", "null", "-", "-map", "[y]", "-f", "null", "-"]);
        self.burn_ffmpeg(&args)?;
        let upper = burned::parse_boxes(&self.burn_text("burn.up.txt")?);
        let lower = burned::parse_boxes(&self.burn_text("burn.low.txt")?);
        for name in ["burn.up.txt", "burn.low.txt"] {
            let _ = std::fs::remove_file(self.tmp.join(name));
        }
        let Some(steps) = burned::moves(&upper, &lower, half as i32, (x, y), (out.width, out.height)) else { return Ok(()) };
        let mut said: [String; 4] = Default::default();
        for (n, (option, base)) in [("x", x), ("y", y), ("x", x), ("y", y + half as i32)].into_iter().enumerate() {
            let value = burned::step(base, &steps[n]);
            said[n] = if value.contains("gte") {
                // too long for a command line
                let file = format!("burn.{}{option}", if n < 2 { 'u' } else { 'l' });
                self.burn_write(&file, &value)?;
                format!("/{option}={file}")
            } else {
                format!("{option}={value}")
            };
        }
        b.moves = Some(said);
        Ok(())
    }

    /// Rewrites the text without styles with its colours changed for HDR.
    fn colour_text(&mut self, file: &str, transfer: u8) -> R<()> {
        self.begin_hold("Muxing");
        self.burn_ffmpeg(&["-copyts", "-i", file, "burn.srt", "-c:s", "copy", "burn.ass"])?;
        let (text, cues) = burned::srt_colours(&self.burn_text("burn.srt")?, &self.burn_text("burn.ass")?, transfer);
        self.burn_write("burn.srt", &text)?;
        let output = ["-map", "0:s", "-c:s", "ass"];
        let mut args = vec!["-copyts", "-i", "burn.srt"];
        args.extend(output.iter().chain(&["burn.hdr.mkv"]));
        args.extend(output.iter().chain(&["-f", "framecrc", "burn.crc"]));
        self.burn_ffmpeg(&args)?;
        let written = self.burn_text("burn.crc")?.lines().filter(|l| !l.starts_with('#')).count();
        if written < cues {
            self.note(format!("{} subtitle lines were lost changing their colour for HDR", cues - written));
        }
        std::fs::rename(self.tmp.join("burn.hdr.mkv"), self.tmp.join(file)).map_err(|e| Fail::msg(format!("Cannot write the subtitles: {e}")))?;
        for name in ["burn.srt", "burn.ass", "burn.crc"] {
            let _ = std::fs::remove_file(self.tmp.join(name));
        }
        Ok(())
    }

    /// The encode's time 0 and the range that is kept, in a subtitle file's clock in which the encode starts at `zero`.
    fn burn_span(&self, zero: f64) -> (f64, Option<f64>) {
        let from = zero + self.range.map_or(0.0, |r| r.start);
        (from, self.range.filter(|r| !r.to_end).map(|r| zero + r.end))
    }

    fn no_lines(&mut self, i: usize) {
        let place = if self.range.is_some() { " in the range" } else { "" };
        self.note(format!("Track {} not burned in: it has no lines{place}", i + 1));
    }

    fn burn_pictures(&mut self, i: usize, near: Option<f64>) -> R<Option<encode::Burn>> {
        let media = &self.job.media;
        let t = &media.tracks[i];
        let src = self.track_src(t);
        self.begin_hold("Muxing");
        // the source's own tracks keep the container's start, which the copy moves to OWN_ZERO
        let near = near.filter(|_| t.file.is_none());
        let start = if near.is_some() { 0.0 } else { media.start };
        let (zero, offset) = if t.file.is_none() { (OWN_ZERO, Some(format!("{:.6}", OWN_ZERO - start))) } else { (-self.outside, None) };
        let map = format!("0:{}", t.index);
        // the preview reads only a part: a line that waits for the next one lasts at least as long as that
        let last = near.map_or(5.0, |_| BEFORE + AFTER);
        let setts = format!(r"setts=duration=if(gt(DURATION\,0)\,DURATION\,if(gt(NEXT_PTS\,PTS)\,NEXT_PTS-PTS\,{last}/TB))");
        let mut output = vec!["-map", &map, "-c", "copy"];
        // a DVD's line without a stop command has no duration and would not be drawn: it lasts until the next one
        if t.codec == "dvd_subtitle" {
            output.extend(["-bsf:s", &setts]);
        }
        if let Some(by) = &offset {
            output.extend(["-output_ts_offset", by]);
        }
        let mut args: Vec<OsString> = ["-hide_banner", "-loglevel", "error", "-nostdin", "-y", "-progress", "pipe:2", "-nostats", "-copyts"].iter().map(|s| os(s)).collect();
        match near {
            Some(near) => args.extend(self.burn_window(&src, near)?),
            None => args.extend([os("-i"), src.into_os_string()]),
        }
        args.extend(output.iter().chain(&["burn.pic.mkv"]).map(|s| os(s)));
        // the same packets listed: a file with none cannot be opened
        args.extend(output.iter().chain(&["-f", "framecrc", "burn.pic.crc"]).map(|s| os(s)));
        let ff = self.tools.ffmpeg.clone();
        let p = self.run_tool("ffmpeg", &ff, &args, Flavor::Ffmpeg, media.duration)?;
        if !p.ok() {
            return Err(self.failed(&p));
        }
        let list = std::fs::File::open(self.tmp.join("burn.pic.crc")).map_err(|e| Fail::msg(format!("Cannot read the subtitles: {e}")))?;
        let packets = trim::parse_packets(BufReader::new(list));
        if packets.is_empty() {
            self.no_lines(i);
            return Ok(None);
        }
        let file = self.tmp.join("burn.pic.mkv");
        let canvas = probe::ffmpeg_info(&self.tools, &file).map_err(Fail::msg)?.streams.first().and_then(|s| s.canvas);
        let video = media.tracks.iter().find(|x| x.kind == Kind::Video && x.file.is_none()).and_then(|x| x.video.as_ref());
        // ffmpeg takes a DVD's of no size to be PAL's; a video at PAL's rates is one, however low
        let ntsc = t.codec == "dvd_subtitle" && canvas.is_none() && video.is_some_and(|v| v.height <= 480 && v.fps.is_none_or(|(n, d)| n != 25 * d && n != 50 * d));
        let (lines, first, starts): (Vec<(f64, f64)>, f64, Vec<f64>) = if t.codec == "hdmv_pgs_subtitle" {
            let sup = self.extracted(&file, "tracks", "0:burn.sup", "burn.sup")?;
            let (first, starts) = retime::pgs_starts(&sup);
            (retime::pgs(&sup), first, starts)
        } else {
            let times: Vec<f64> = packets.iter().map(|p| p.time).collect();
            let lines = packets.iter().enumerate().filter(|(_, p)| !p.discard).map(|(n, p)| {
                let end = if p.duration > 0.0 { times[n] + p.duration } else { times.get(n + 1).copied().unwrap_or(f64::INFINITY) };
                (times[n], end)
            });
            let lines = lines.collect();
            // DVB's pages may lean on earlier ones
            let first = times.first().copied().unwrap_or(0.0);
            (lines, first, if t.codec == "dvd_subtitle" { times } else { Vec::new() })
        };
        let (from, to) = self.burn_span(zero);
        if !lines.iter().any(|&(a, b)| b > from && to.is_none_or(|to| a < to)) {
            self.no_lines(i);
            return Ok(None);
        }
        let pictures = encode::Pictures { canvas, ntsc, first, starts };
        Ok(Some(encode::Burn { file: "burn.pic.mkv".into(), zero, pictures: Some(pictures), ..Default::default() }))
    }

    fn burn_file(&mut self, i: usize, near: Option<f64>) -> R<Option<encode::Burn>> {
        let job = self.job;
        let media = &job.media;
        let t = &media.tracks[i];
        let src = self.track_src(t);
        let styled = matches!(t.codec.as_str(), "ass" | "ssa");
        self.begin_hold("Muxing");
        let external = t.file.as_ref().and_then(|_| probe::mkv_info(&self.tools, &src));
        let matroska = if t.file.is_some() { external.as_ref().is_some_and(|m| m.matroska) } else { media.matroska };
        let webvtt = self.mkv_webvtt(t);
        let near = near.filter(|_| t.file.is_none() && !webvtt);
        let (input, index) = if webvtt {
            let id = t.mkv_id.unwrap_or(0);
            self.extracted(&src, "tracks", &format!("{id}:burn.vtt"), "burn.vtt")?;
            (a(&self.tmp.join("burn.vtt")), 0)
        } else if t.file.is_some() && !matroska && matches!(t.codec.as_str(), "subrip" | "srt" | "ass" | "ssa" | "text") {
            // mkvmerge turns other charsets into UTF-8, as for a copied track
            (self.pass("burn.mkv", &src, &[])?, 0)
        } else {
            (src.clone(), t.index)
        };
        let mut args: Vec<OsString> = ["-hide_banner", "-loglevel", "error", "-nostdin", "-y", "-progress", "pipe:2", "-nostats", "-copyts"].iter().map(|s| os(s)).collect();
        match near {
            Some(near) => args.extend(self.burn_window(&input, near)?),
            None => args.extend([os("-i"), input.into_os_string()]),
        }
        args.extend(["-map", &format!("0:{index}"), "-c:s", if styled { "copy" } else { "ass" }, "burn.ass"].iter().map(|s| os(s)));
        // burn.ass is then only read here: it rounds the times to 1/100 s
        if !styled {
            args.extend(["-map", &format!("0:{index}"), "-c:s", "ass", "burn.text.mkv"].iter().map(|s| os(s)));
        }
        let ff = self.tools.ffmpeg.clone();
        let p = self.run_tool("ffmpeg", &ff, &args, Flavor::Ffmpeg, media.duration)?;
        if !p.ok() {
            return Err(self.failed(&p));
        }
        if let Some(l) = lock(&p.tail).iter().find(|l| l.contains("Invalid UTF-8")) {
            return Err(Fail::msg(l.clone()));
        }
        let text = std::fs::read(self.tmp.join("burn.ass")).map_err(|e| Fail::msg(format!("Cannot read the subtitles: {e}")))?;
        let text = String::from_utf8(text).map_err(|_| Fail::msg("its text is not UTF-8"))?;
        // the source's own tracks keep the container's start
        let zero = match t.file {
            Some(_) => -self.outside,
            None if near.is_none() => media.start,
            None => 0.0,
        };
        let (from, to) = self.burn_span(zero);
        if retime::ass(&text, from, to).1 == 0 {
            self.no_lines(i);
            return Ok(None);
        }
        let mut fonts = 0;
        if styled {
            let own = if media.matroska { probe::mkv_info(&self.tools, &a(&media.path)).map(|m| (a(&media.path), m)) } else { None };
            let other = external.filter(|m| m.matroska).map(|m| (src.clone(), m));
            for (file, info) in own.into_iter().chain(other) {
                // one call for all the file's fonts
                let mut wanted = Vec::new();
                for x in info.attachments {
                    // the attachment's own name is the file's data: not used
                    let name = x.name.to_lowercase();
                    let Some(ext) = ["ttf", "otf", "ttc"].into_iter().find(|e| name.ends_with(&format!(".{e}"))) else { continue };
                    std::fs::create_dir_all(self.tmp.join("fonts")).map_err(|e| Fail::msg(format!("Cannot write the fonts: {e}")))?;
                    let to = format!("fonts/{fonts}.{ext}");
                    wanted.push(os(&format!("{}:{to}", x.id)));
                    fonts += 1;
                }
                if !wanted.is_empty() {
                    self.mkvextract(&file, "attachments", &wanted)?;
                }
            }
            // and the fonts the job attaches
            for (k, font) in job.edits.attach.iter().enumerate() {
                let name = font.to_string_lossy().to_lowercase();
                let Some(ext) = ["ttf", "otf", "ttc"].into_iter().find(|e| name.ends_with(&format!(".{e}"))) else { continue };
                let failed = |e| Fail::msg(format!("Cannot write the fonts: {e}"));
                std::fs::create_dir_all(self.tmp.join("fonts")).map_err(failed)?;
                // a job has its copy; the preview reads the file itself
                let copy = self.tmp.join(edits::staged(k, font));
                let data = std::fs::read(if copy.is_file() { copy } else { a(font) }).map_err(failed)?;
                std::fs::write(self.tmp.join(format!("fonts/{fonts}.{ext}")), data).map_err(failed)?;
                fonts += 1;
            }
        }
        if !styled {
            let _ = std::fs::remove_file(self.tmp.join("burn.ass"));
        }
        let file = if styled { "burn.ass" } else { "burn.text.mkv" };
        Ok(Some(encode::Burn { file: file.into(), fonts: fonts > 0, zero, ..Default::default() }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_drawing_step_is_blamed_only_for_its_own_failure() {
        let failed = |ok, lines: &[&str]| failed_by_itself(ok, &lines.iter().map(|l| l.to_string()).collect());
        assert!(failed(false, &["[Parsed_ass_0] ass_read_file(burn.ass): fopen failed", "Error opening output files: Invalid argument"]));
        assert!(failed(false, &[]));
        assert!(!failed(true, &[]));
        for others in ["[out#0] Error muxing a packet", "[out#0] Error writing trailer: Invalid argument", "Could not write header", "Error opening input files: Invalid argument"] {
            assert!(!failed(false, &[others, "Conversion failed!"]), "{others}");
        }
    }
}
