// Subtitles burned into the picture: the file the drawing step reads, and what is noted about it.
use super::*;
use crate::convert::retime;
use std::collections::VecDeque;

/// In the copy of the source's own picture tracks the container's start is here: room for a packet before it, none
/// negative (Matroska would shift them all) and none so late that a .sup's times wrap.
const OWN_ZERO: f64 = 10.0;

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
        self.burn.as_ref().map(|b| b.burn_args(first, fps, &encode::effective_color(info), info.width, info.height, info.dar, ten_bit))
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
    /// and its fonts into `fonts`. None: it has no lines.
    pub(super) fn prepare_burn(&mut self, i: usize) -> R<Option<encode::Burn>> {
        let made = if of_pictures(&self.job.media.tracks[i].codec) { self.burn_pictures(i) } else { self.burn_file(i) };
        let made = made.map_err(|e| match e {
            Fail::Msg(why) => Fail::msg(format!("Track {} cannot be burned in: {why}", i + 1)),
            e => e,
        });
        for name in ["burn.mkv", "burn.vtt", "burn.sup", "burn.pic.crc"] {
            let _ = std::fs::remove_file(self.tmp.join(name));
        }
        made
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

    fn burn_pictures(&mut self, i: usize) -> R<Option<encode::Burn>> {
        let media = &self.job.media;
        let t = &media.tracks[i];
        let src = self.track_src(t);
        self.begin_hold("Muxing");
        // the source's own tracks keep the container's start, which the copy moves to OWN_ZERO
        let (zero, offset) = if t.file.is_none() { (OWN_ZERO, Some(format!("{:.6}", OWN_ZERO - media.start))) } else { (0.0, None) };
        let map = format!("0:{}", t.index);
        let mut output = vec!["-map", &map, "-c", "copy"];
        // a DVD's line without a stop command has no duration and would not be drawn: it lasts until the next one
        if t.codec == "dvd_subtitle" {
            output.extend(["-bsf:s", r"setts=duration=if(gt(DURATION\,0)\,DURATION\,if(gt(NEXT_PTS\,PTS)\,NEXT_PTS-PTS\,5/TB))"]);
        }
        if let Some(by) = &offset {
            output.extend(["-output_ts_offset", by]);
        }
        let mut args: Vec<OsString> = ["-hide_banner", "-loglevel", "error", "-nostdin", "-y", "-progress", "pipe:2", "-nostats", "-copyts", "-i"].iter().map(|s| os(s)).collect();
        args.push(src.into_os_string());
        args.extend(output.iter().chain(&["burn.pic.mkv"]).map(|s| os(s)));
        // the same packets listed: a file with none cannot be opened
        args.extend(output.iter().chain(&["-f", "framecrc", "burn.pic.crc"]).map(|s| os(s)));
        let ff = self.tools.ffmpeg.clone();
        let p = self.run_tool("ffmpeg", &ff, &args, Flavor::Ffmpeg, media.duration)?;
        if !p.ok() {
            return Err(Fail::msg(p.error_line()));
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
        Ok(Some(encode::Burn { file: "burn.pic.mkv".into(), fonts: false, zero, pictures: Some(pictures) }))
    }

    fn burn_file(&mut self, i: usize) -> R<Option<encode::Burn>> {
        let job = self.job;
        let media = &job.media;
        let t = &media.tracks[i];
        let src = self.track_src(t);
        let styled = matches!(t.codec.as_str(), "ass" | "ssa");
        self.begin_hold("Muxing");
        let external = t.file.as_ref().and_then(|_| probe::mkv_info(&self.tools, &src));
        let matroska = if t.file.is_some() { external.as_ref().is_some_and(|m| m.matroska) } else { media.matroska };
        let (input, index) = if self.mkv_webvtt(t) {
            let id = t.mkv_id.unwrap_or(0);
            self.extracted(&src, "tracks", &format!("{id}:burn.vtt"), "burn.vtt")?;
            (a(&self.tmp.join("burn.vtt")), 0)
        } else if t.file.is_some() && !matroska && matches!(t.codec.as_str(), "subrip" | "srt" | "ass" | "ssa" | "text") {
            // mkvmerge turns other charsets into UTF-8, as for a copied track
            (self.pass("burn.mkv", &src, &[])?, 0)
        } else {
            (src.clone(), t.index)
        };
        let mut args: Vec<OsString> = ["-hide_banner", "-loglevel", "error", "-nostdin", "-y", "-progress", "pipe:2", "-nostats", "-copyts", "-i"].iter().map(|s| os(s)).collect();
        args.push(input.into_os_string());
        args.extend(["-map", &format!("0:{index}"), "-c:s", if styled { "copy" } else { "ass" }, "burn.ass"].iter().map(|s| os(s)));
        // burn.ass is then only read here: it rounds the times to 1/100 s
        if !styled {
            args.extend(["-map", &format!("0:{index}"), "-c:s", "ass", "burn.text.mkv"].iter().map(|s| os(s)));
        }
        let ff = self.tools.ffmpeg.clone();
        let p = self.run_tool("ffmpeg", &ff, &args, Flavor::Ffmpeg, media.duration)?;
        if !p.ok() {
            return Err(Fail::msg(p.error_line()));
        }
        if let Some(l) = lock(&p.tail).iter().find(|l| l.contains("Invalid UTF-8")) {
            return Err(Fail::msg(l.clone()));
        }
        let text = std::fs::read(self.tmp.join("burn.ass")).map_err(|e| Fail::msg(format!("Cannot read the subtitles: {e}")))?;
        let text = String::from_utf8(text).map_err(|_| Fail::msg("its text is not UTF-8"))?;
        // the source's own tracks keep the container's start
        let zero = if t.file.is_none() { media.start } else { 0.0 };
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
                for x in info.attachments {
                    // the attachment's own name is the file's data: not used
                    let name = x.name.to_lowercase();
                    let Some(ext) = ["ttf", "otf", "ttc"].into_iter().find(|e| name.ends_with(&format!(".{e}"))) else { continue };
                    std::fs::create_dir_all(self.tmp.join("fonts")).map_err(|e| Fail::msg(format!("Cannot write the fonts: {e}")))?;
                    let to = format!("fonts/{fonts}.{ext}");
                    self.extracted(&file, "attachments", &format!("{}:{to}", x.id), &to)?;
                    fonts += 1;
                }
            }
        }
        if !styled {
            let _ = std::fs::remove_file(self.tmp.join("burn.ass"));
        }
        let file = if styled { "burn.ass" } else { "burn.text.mkv" };
        Ok(Some(encode::Burn { file: file.into(), fonts: fonts > 0, zero, pictures: None }))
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
