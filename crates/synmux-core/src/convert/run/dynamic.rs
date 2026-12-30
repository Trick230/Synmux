// HDR10+ and Dolby Vision data of an HEVC source: what a re-encode keeps, how it is read and how it is put back.
use super::*;

/// What one encoded track keeps of its source's dynamic HDR data.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(super) struct Keep {
    /// Dolby Vision, with the compatibility id written: 1 (PQ) or 4 (HLG).
    pub(super) dv: Option<u8>,
    /// Profile 7, made 8.1 as it is read.
    convert: bool,
    pub(super) plus: bool,
    /// hdr10plus_tool made up HDR10+ for pictures without it.
    filled: bool,
}

/// What the choice is made from.
pub(super) struct Case<'a> {
    pub(super) codec: VideoCodec,
    pub(super) ten_bit: bool,
    pub(super) source_codec: &'a str,
    pub(super) video: &'a VideoInfo,
    pub(super) sdr: bool,
    pub(super) script: bool,
    pub(super) extra: &'a str,
    pub(super) rate_changes: bool,
    pub(super) dovi_tool: bool,
    pub(super) hdr10plus_tool: bool,
}

fn av1(c: VideoCodec) -> bool {
    matches!(c, VideoCodec::SvtAv1 | VideoCodec::NvencAv1 | VideoCodec::AmfAv1 | VideoCodec::QsvAv1)
}

pub(super) fn hevc(c: VideoCodec) -> bool {
    matches!(c, VideoCodec::X265 | VideoCodec::NvencHevc | VideoCodec::AmfHevc | VideoCodec::QsvHevc | VideoCodec::VtHevc)
}

/// The user's extra arguments change the size, the crop or the colours, or give this data themselves.
fn changes(codec: VideoCodec, extra: &str) -> bool {
    const LONG: &[&str] = &[
        "--output-res", "--crop", "--vf", "--video-filter", "--width", "--height", "--colorprim", "--transfer", "--colormatrix",
        "--color-primaries", "--transfer-characteristics", "--matrix-coefficients", "--colorrange", "--color-range", "--range",
        "--fullrange", "--master-display", "--mastering-display", "--max-cll", "--cll", "--content-light", "--enable-hdr",
        "--output-depth", "--input-depth", "--dhdr10-info", "--dhdr10-gen", "--hdr10plus-json", "--dolby-vision-rpu", "--dolby-vision-profile",
    ];
    let short: &[&str] = match codec {
        VideoCodec::SvtAv1 => &["-w", "-h"],
        VideoCodec::X265 => &["-D"],
        _ => &[],
    };
    let ffmpeg = ["-vf", "-filter", "-s", "-color_primaries", "-color_trc", "-colorspace", "-color_range", "-pix_fmt"];
    chunk::uses(extra, LONG, short)
        || encode::split_args(extra).iter().any(|a| a.starts_with("--vpp-"))
        || (codec.apple() && quality::uses_ffmpeg(extra, &ffmpeg))
}

/// What is kept, and a note for each kind of data that is not.
pub(super) fn choose(c: &Case) -> (Keep, Vec<String>) {
    let v = c.video;
    let (mut keep, mut notes) = (Keep::default(), Vec::new());
    let why = if c.sdr {
        Some("converted to SDR")
    } else if !av1(c.codec) && !hevc(c.codec) {
        Some("the output is not HEVC or AV1")
    } else if !c.ten_bit {
        Some("the output is 8-bit")
    } else if c.source_codec != "hevc" {
        Some("the source is not HEVC")
    } else if c.script {
        Some("a script is in use")
    } else if changes(c.codec, c.extra) {
        Some("the extra arguments change the picture or this data")
    } else if matches!(c.codec, VideoCodec::AmfAv1 | VideoCodec::QsvAv1) {
        Some("AMD and Intel encoders cannot keep it in AV1")
    } else if c.rate_changes {
        Some("the frame rate changes")
    } else {
        None
    };
    let transfer = encode::effective_color(v).transfer;
    if let Some(profile) = v.dovi_profile {
        let written = match (profile, v.dovi_compat) {
            (7, _) => Some(1),
            (8, Some(n @ (1 | 4))) => Some(n),
            _ => None,
        };
        let found = match (why, written.filter(|_| v.dovi_usable)) {
            (Some(why), _) => Err(why.to_string()),
            (None, None) => Err(format!("profile {profile}.{} is not supported", v.dovi_compat.unwrap_or(0))),
            (None, Some(4)) if transfer != Some(18) => Err("the output is not HLG".into()),
            (None, Some(1)) if transfer != Some(16) => Err("the output is not PQ".into()),
            (None, Some(_)) if !c.dovi_tool => Err("dovi_tool is not installed (Settings)".into()),
            (None, Some(n)) => Ok(n),
        };
        match found {
            Ok(n) => (keep.dv, keep.convert) = (Some(n), profile == 7),
            Err(why) => notes.push(format!("Dolby Vision dropped: {why}")),
        }
    }
    if v.hdr10plus {
        let why = why
            .or((transfer != Some(16)).then_some("the output is not PQ"))
            .or((!c.hdr10plus_tool).then_some("hdr10plus_tool is not installed (Settings)"));
        match why {
            Some(why) => notes.push(format!("HDR10+ dropped: {why}")),
            None => keep.plus = true,
        }
    }
    (keep, notes)
}

/// The pictures an RPU file has data for: each unit starts with 00 00 00 01.
pub(crate) fn count_rpus(mut r: impl Read) -> std::io::Result<u64> {
    let (mut buf, mut zeros, mut n) = ([0u8; 65536], 0u32, 0);
    loop {
        let got = r.read(&mut buf)?;
        if got == 0 {
            return Ok(n);
        }
        for &b in &buf[..got] {
            n += u64::from(b == 1 && zeros >= 3);
            zeros = if b == 0 { zeros + 1 } else { 0 };
        }
    }
}

/// The entries of an HDR10+ JSON's SceneInfo, one per picture, without keeping the file in memory.
pub(crate) fn count_scenes(mut r: impl Read) -> std::io::Result<u64> {
    let (mut buf, mut n) = ([0u8; 65536], 0);
    let (mut depth, mut inside, mut string, mut escaped) = (0u32, false, false, false);
    // the last string, to know the key an array belongs to
    let mut word = Vec::new();
    loop {
        let got = r.read(&mut buf)?;
        if got == 0 {
            return Ok(n);
        }
        for &b in &buf[..got] {
            if string {
                match b {
                    _ if escaped => escaped = false,
                    b'\\' => escaped = true,
                    b'"' => string = false,
                    _ if word.len() < 16 => word.push(b),
                    _ => {}
                }
                continue;
            }
            match b {
                b'"' => {
                    string = true;
                    word.clear();
                }
                b'{' | b'[' => {
                    n += u64::from(inside && depth == 2 && b == b'{');
                    inside |= depth == 1 && b == b'[' && word == b"SceneInfo";
                    depth += 1;
                }
                b'}' | b']' => {
                    depth = depth.saturating_sub(1);
                    inside &= depth >= 2;
                }
                _ => {}
            }
        }
    }
}

fn rpu_file(n: usize) -> String {
    format!("dv{n}.rpu")
}

fn json_file(n: usize) -> String {
    format!("plus{n}.json")
}

/// The times of the packets a trimmed job's data was read from.
const LIST: &str = "hdr.crc";

impl Keep {
    pub(super) fn any(&self) -> bool {
        self.dv.is_some() || self.plus
    }

    /// What an AV1 encoder is given of video `n`'s data; HEVC gets it after the encode.
    pub(super) fn encoder_args(&self, codec: VideoCodec, n: usize) -> Vec<String> {
        let mut a = Vec::new();
        let nvenc = codec == VideoCodec::NvencAv1;
        if !nvenc && codec != VideoCodec::SvtAv1 {
            return a;
        }
        if let Some(compat) = self.dv {
            if nvenc {
                a.extend(["--dolby-vision-profile".to_string(), format!("10.{compat}")]);
            }
            a.extend(["--dolby-vision-rpu".to_string(), rpu_file(n)]);
        }
        if self.plus {
            a.extend([if nvenc { "--dhdr10-info" } else { "--hdr10plus-json" }.to_string(), json_file(n)]);
        }
        a
    }
}

impl Runner<'_> {
    pub(super) fn note(&mut self, n: String) {
        if !self.notes.contains(&n) {
            self.notes.push(n);
        }
    }

    /// Reads what `keep` names from the source into the temporary folder, for video `n`; what cannot be used is
    /// taken out of `keep`, with a note. `zero`: the borders Dolby Vision describes are no longer there.
    /// Returns the source's pictures the data is for: all, or with `cut` (a trimmed job's range and rate) the kept ones.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn read_dynamic(&mut self, src: &Path, index: u32, dur: f64, keep: &mut Keep, zero: bool, n: usize, cut: Option<(trim::Range, (u32, u32))>) -> R<u64> {
        let mut pictures = 0;
        // a trimmed job: (the first kept picture, how many)
        let mut part = None;
        let both = keep.dv.is_some() && keep.plus;
        for (k, dv) in [true, false].into_iter().enumerate() {
            if !(if dv { keep.dv.is_some() } else { keep.plus }) {
                continue;
            }
            let (what, tool, exe, out) = if dv {
                ("Dolby Vision", "dovi_tool", self.tools.dovi_tool.clone(), rpu_file(n))
            } else {
                ("HDR10+", "hdr10plus_tool", self.tools.hdr10plus_tool.clone(), json_file(n))
            };
            let mut args: Vec<OsString> = Vec::new();
            if dv {
                if keep.convert {
                    args.extend(["-m".into(), "2".into()]);
                }
                if zero {
                    args.push("-c".into());
                }
            }
            args.extend([if dv { "extract-rpu" } else { "extract" }.into(), "-o".into(), out.clone().into(), "-".into()]);
            if both {
                self.span = (k as f32 * 0.5, 0.5);
            }
            let list = cut.is_some() && part.is_none();
            let read = self.extract_data(src, index, dur, (tool, &exe, &args), &out, dv, list);
            self.span = (0.0, 1.0);
            let why = match read {
                Ok((0, ..)) => Some("the pictures carry none".to_string()),
                Ok((found, all, _)) if found != all => Some(format!("the source has it on {found} of {all} pictures")),
                Ok((_, all, filled)) => match self.cut_data(cut, &mut part, all, (tool, &exe), &out, dv) {
                    Ok(kept) => {
                        keep.filled |= filled;
                        pictures = kept;
                        None
                    }
                    Err(Fail::Cancelled) => return Err(Fail::Cancelled),
                    Err(Fail::Msg(m) | Fail::Memory(m)) => Some(m),
                },
                Err(Fail::Cancelled) => return Err(Fail::Cancelled),
                Err(Fail::Msg(m) | Fail::Memory(m)) => Some(format!("it could not be read ({m})")),
            };
            if let Some(why) = why {
                self.check()?;
                self.note(format!("{what} dropped: {why}"));
                if dv {
                    keep.dv = None;
                } else {
                    keep.plus = false;
                }
            }
        }
        Ok(pictures)
    }

    /// Cuts the data in `out`, which is for `all` pictures in display order, to the kept ones; returns how many.
    fn cut_data(&mut self, cut: Option<(trim::Range, (u32, u32))>, part: &mut Option<(u64, u64)>, all: u64, (tool, exe): (&str, &Path), out: &str, dv: bool) -> R<u64> {
        let Some((r, fps)) = cut else { return Ok(all) };
        let (first, count) = match *part {
            Some(x) => x,
            None => {
                let list = std::fs::File::open(self.tmp.join(LIST)).map(|f| trim::parse_packets(BufReader::new(f))).unwrap_or_default();
                if list.len() as u64 != all || list.iter().any(|p| p.untimed) {
                    return Err(Fail::msg("the pictures' times cannot be read"));
                }
                let before = r.start - r.held - 0.0005;
                let first = list.iter().filter(|p| p.time - self.job.media.start < before).count() as u64;
                let count = r.frames(fps).unwrap_or(u64::MAX).min(all - first);
                *part.insert((first, count))
            }
        };
        if count == 0 {
            return Err(Fail::msg("no picture is kept"));
        }
        if count == all {
            return Ok(all);
        }
        // the end first: hdr10plus_tool numbers each range after the ones before it
        let mut remove = Vec::new();
        if first + count < all {
            remove.push(format!("\"{}-{}\"", first + count, all - 1));
        }
        if first > 0 {
            remove.push(format!("\"0-{}\"", first - 1));
        }
        // the kept part starts a scene; dovi_tool numbers it as before the removal
        let scene = if dv && first > 0 { format!(",\"scene_cuts\":{{\"{first}-{first}\":true}}") } else { String::new() };
        const EDIT: &str = "edit.json";
        std::fs::write(self.tmp.join(EDIT), format!("{{\"remove\":[{}]{scene}}}", remove.join(","))).map_err(|e| Fail::msg(e.to_string()))?;
        let new = format!("cut-{out}");
        let args: [OsString; 7] = ["editor".into(), "-i".into(), out.into(), "-j".into(), EDIT.into(), "-o".into(), new.clone().into()];
        let p = self.run_tool(tool, exe, &args, Flavor::Plain, 0.0)?;
        if !p.ok() {
            return Err(Fail::msg(format!("{tool} failed: {}", p.error_line())));
        }
        let new = self.tmp.join(new);
        let file = std::fs::File::open(&new).map_err(|e| Fail::msg(e.to_string()))?;
        let found = if dv { count_rpus(file) } else { count_scenes(file) }.map_err(|e| Fail::msg(e.to_string()))?;
        if found != count {
            return Err(Fail::msg(format!("{tool} kept {found} pictures instead of {count}")));
        }
        std::fs::rename(&new, self.tmp.join(out)).map_err(|e| Fail::msg(e.to_string()))?;
        Ok(count)
    }

    /// The track's packets through one tool: (pictures with data, pictures, whether the tool filled gaps).
    /// `list`: their times go to the file `LIST`, from the same reading.
    #[allow(clippy::too_many_arguments)]
    fn extract_data(&mut self, src: &Path, index: u32, dur: f64, (tool, exe, args): (&str, &Path, &[OsString]), out: &str, dv: bool, list: bool) -> R<(u64, u64, bool)> {
        let mut read: Vec<OsString> = ["-v", "error", "-nostdin", "-progress", "pipe:2", "-nostats"].map(Into::into).into();
        if list {
            read.extend(["-y".into(), "-copyts".into()]);
        }
        read.push("-i".into());
        read.push(src.into());
        read.extend(["-map".into(), format!("0:{index}").into()]);
        read.extend(["-c", "copy", "-f", "hevc", "-"].map(Into::into));
        if list {
            read.extend(["-map".into(), format!("0:{index}").into()]);
            read.extend(["-c", "copy", "-f", "framecrc", LIST].map(Into::into));
        }
        let (r, w) = make_pipe().map_err(|e| Fail::msg(format!("Cannot make a pipe: {e}")))?;
        let mut taker = self.start(tool, exe, args, Flavor::Plain, r, None)?;
        let ff = self.tools.ffmpeg.clone();
        // an early return drops what was started, which kills it
        let mut reading = self.start("ffmpeg", &ff, &read, Flavor::Ffmpeg, Stdio::null(), Some(w))?;
        if let Err(e) = self.wait(&mut [&mut reading, &mut taker], 0, dur) {
            reading.kill();
            taker.kill();
            return Err(e);
        }
        // the exit codes do not tell: the data is counted
        let file = std::fs::File::open(self.tmp.join(out)).ok();
        let found = match file {
            Some(f) if dv => count_rpus(f),
            Some(f) => count_scenes(f),
            None => Ok(0),
        }
        .map_err(|e| Fail::msg(e.to_string()))?;
        let all = lock(&reading.prog).frames;
        if found > 0 && !reading.ok() {
            return Err(self.failed(&reading));
        }
        if found > 0 && !taker.ok() {
            return Err(self.failed(&taker));
        }
        let filled = lock(&taker.tail).iter().any(|l| l.contains("Filling metadata gaps"));
        Ok((found, all, filled))
    }

    /// After the encode of video `n` into `name`: HEVC gets the data now, AV1 has it from the encoder. When the
    /// encode's pictures are not the `pictures` the data is for, it is left out of HEVC and taken out of AV1.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn write_dynamic(&mut self, codec: VideoCodec, n: usize, name: &str, keep: &mut Keep, pictures: u64, p: &Prog) -> R<()> {
        if !keep.any() {
            return Ok(());
        }
        if p.frames != pictures || p.dup > 0 || p.drop > 0 {
            let why = if p.frames != pictures {
                format!("the encode has {} pictures, the source {pictures}", p.frames)
            } else {
                "the frame rate was converted".to_string()
            };
            for (there, what) in [(keep.dv.is_some(), "Dolby Vision"), (keep.plus, "HDR10+")] {
                if there {
                    self.note(format!("{what} dropped: {why}"));
                }
            }
            *keep = Keep::default();
            if av1(codec) {
                self.strip_metadata(name)?;
            }
            return Ok(());
        }
        if hevc(codec) {
            if keep.plus {
                let exe = self.tools.hdr10plus_tool.clone();
                let args = ["inject".into(), "-i".into(), name.into(), "-j".into(), json_file(n).into(), "-o".into()];
                if let Err(why) = self.inject("hdr10plus_tool", &exe, &args, name, 1)? {
                    self.note(format!("HDR10+ dropped: {why}"));
                    keep.plus = false;
                }
            }
            if keep.dv.is_some() {
                let exe = self.tools.dovi_tool.clone();
                let args = ["inject-rpu".into(), "-i".into(), name.into(), "-r".into(), rpu_file(n).into(), "-o".into()];
                // about the data's own size more
                let more = std::fs::metadata(self.tmp.join(rpu_file(n))).map_or(1, |m| (m.len() * 9 / 10).max(1));
                if let Err(why) = self.inject("dovi_tool", &exe, &args, name, more)? {
                    self.note(format!("Dolby Vision dropped: {why}"));
                    keep.dv = None;
                }
            }
        }
        if keep.plus {
            self.note(if keep.filled {
                "HDR10+ kept (the source lacks it on some pictures; hdr10plus_tool filled them in)".into()
            } else {
                "HDR10+ kept".into()
            });
        }
        Ok(())
    }

    /// Writes a new file with the data and puts it in place of `name`; on any failure `name` stays as it was.
    fn inject(&mut self, tool: &str, exe: &Path, args: &[OsString], name: &str, more: u64) -> R<Result<(), String>> {
        const NEW: &str = "inject.265";
        let mut args = args.to_vec();
        args.push(NEW.into());
        let size = |p: &Path| std::fs::metadata(p).map_or(0, |m| m.len());
        let (old, new) = (self.tmp.join(name), self.tmp.join(NEW));
        let done = match self.run_tool(tool, exe, &args, Flavor::Plain, 0.0) {
            Err(Fail::Cancelled) => return Err(Fail::Cancelled),
            Err(Fail::Msg(m) | Fail::Memory(m)) => Err(m),
            Ok(p) if !p.ok() => Err(format!("{tool} failed: {}", p.error_line())),
            Ok(_) if size(&new) < size(&old) + more => Err(format!("{tool} wrote a file that is too small")),
            Ok(_) => std::fs::rename(&new, &old).map_err(|e| format!("cannot replace the encode: {e}")),
        };
        if done.is_err() {
            let _ = std::fs::remove_file(&new);
        }
        Ok(done)
    }

    /// Takes the metadata units out of an AV1 encode. The static HDR values go too; mkvmerge is given them.
    fn strip_metadata(&mut self, name: &str) -> R<()> {
        const NEW: &str = "strip.ivf";
        self.begin_hold("Writing HDR data");
        let args: Vec<OsString> = ["-v", "error", "-nostdin", "-y", "-i", name, "-c", "copy", "-bsf:v", "filter_units=remove_types=5", "-f", "ivf", NEW]
            .map(Into::into)
            .into();
        let ff = self.tools.ffmpeg.clone();
        let new = self.tmp.join(NEW);
        let done = match self.run_tool("ffmpeg", &ff, &args, Flavor::Ffmpeg, 0.0) {
            Err(Fail::Cancelled) => return Err(Fail::Cancelled),
            Ok(p) => p.ok() && std::fs::rename(&new, self.tmp.join(name)).is_ok(),
            Err(Fail::Msg(_) | Fail::Memory(_)) => false,
        };
        if !done {
            let _ = std::fs::remove_file(&new);
            self.note("Incomplete HDR data could not be taken out of the video".into());
        }
        Ok(())
    }

    /// Linux: VCEEncC leaves "unspecified" in the stream for the colours it is told. Writes them into `name`; on a failure
    /// it stays as it was, and only the container says them.
    pub(super) fn write_colours(&mut self, codec: VideoCodec, color: &Color, extra: &str, name: &str) -> R<()> {
        let (filter, format) = match codec {
            VideoCodec::AmfH264 => ("h264_metadata", "h264"),
            VideoCodec::AmfHevc => ("hevc_metadata", "hevc"),
            _ => return Ok(()),
        };
        let known = [("colour_primaries", color.primaries), ("transfer_characteristics", color.transfer), ("matrix_coefficients", color.matrix)];
        let known: Vec<String> = known.iter().filter_map(|(k, v)| v.filter(|v| *v != 2).map(|v| format!("{k}={v}"))).collect();
        // the user's own are not known here
        if !LINUX || known.is_empty() || chunk::uses(extra, &["--colorprim", "--transfer", "--colormatrix"], &[]) {
            return Ok(());
        }
        const NEW: &str = "colours.tmp";
        self.begin_hold("Writing colour data");
        let filter = format!("{filter}={}", known.join(":"));
        let args: Vec<OsString> = ["-v", "error", "-xerror", "-nostdin", "-y", "-f", format, "-i", name, "-c", "copy", "-bsf:v", &filter, "-f", format, NEW]
            .map(Into::into)
            .into();
        let size = |p: &Path| std::fs::metadata(p).map_or(0, |m| m.len());
        let (ff, old, new) = (self.tools.ffmpeg.clone(), self.tmp.join(name), self.tmp.join(NEW));
        let done = match self.run_tool("ffmpeg", &ff, &args, Flavor::Ffmpeg, 0.0) {
            Err(Fail::Cancelled) => return Err(Fail::Cancelled),
            // -xerror: a picture it cannot read is an error, not left out
            Ok(p) => p.ok() && size(&new) >= size(&old) / 100 * 99 && std::fs::rename(&new, &old).is_ok(),
            Err(Fail::Msg(_) | Fail::Memory(_)) => false,
        };
        if !done {
            let _ = std::fs::remove_file(&new);
            self.note("The colours could not be written into the video itself, only into the file".into());
        }
        Ok(())
    }

    /// `written`: the Dolby Vision profile and compatibility of each track that got it; the finished file must say so.
    pub(super) fn check_dovi(&mut self, file: &Path, written: &[(u8, u8)]) {
        if written.is_empty() {
            return;
        }
        let back = probe::probe_any(&self.tools, &a(file)).ok();
        for &(profile, compat) in written {
            let said = back.iter().flat_map(|m| &m.tracks).filter_map(|t| t.video.as_ref());
            let there = said.into_iter().any(|v| v.dovi_profile == Some(profile) && v.dovi_compat == Some(compat));
            self.note(if there {
                format!("Dolby Vision kept (profile {profile}.{compat})")
            } else {
                format!("Dolby Vision: the finished file does not record profile {profile}.{compat}")
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn video(profile: Option<u8>, compat: u8, plus: bool, transfer: u8) -> VideoInfo {
        let color = crate::media::model::Color { transfer: Some(transfer), ..Default::default() };
        VideoInfo { dovi_profile: profile, dovi_compat: profile.map(|_| compat), dovi_usable: profile.is_some(), hdr10plus: plus, color, ..Default::default() }
    }

    fn case(video: &VideoInfo) -> Case<'_> {
        Case {
            codec: VideoCodec::X265,
            ten_bit: true,
            source_codec: "hevc",
            video,
            sdr: false,
            script: false,
            extra: "",
            rate_changes: false,
            dovi_tool: true,
            hdr10plus_tool: true,
        }
    }

    fn dropped(c: &Case, why: &str) {
        let (keep, notes) = choose(c);
        assert!(!keep.any(), "{why}");
        assert_eq!(notes, [format!("Dolby Vision dropped: {why}"), format!("HDR10+ dropped: {why}")]);
    }

    #[test]
    fn what_is_kept() {
        let v = video(Some(8), 1, true, 16);
        assert_eq!(choose(&case(&v)), (Keep { dv: Some(1), plus: true, ..Keep::default() }, vec![]));
        dropped(&Case { codec: VideoCodec::X264, ..case(&v) }, "the output is not HEVC or AV1");
        dropped(&Case { sdr: true, script: true, ..case(&v) }, "converted to SDR");
        dropped(&Case { ten_bit: false, ..case(&v) }, "the output is 8-bit");
        dropped(&Case { source_codec: "av1", ..case(&v) }, "the source is not HEVC");
        dropped(&Case { script: true, ..case(&v) }, "a script is in use");
        dropped(&Case { rate_changes: true, ..case(&v) }, "the frame rate changes");
        dropped(&Case { codec: VideoCodec::AmfAv1, ..case(&v) }, "AMD and Intel encoders cannot keep it in AV1");
        assert!(choose(&Case { codec: VideoCodec::AmfHevc, ..case(&v) }).0.any());
        for (codec, extra) in [
            (VideoCodec::X265, "--colorprim bt709"),
            (VideoCodec::X265, "--dhdr10-info a.json"),
            (VideoCodec::NvencHevc, "--dhdr10-gen hdr10plus"),
            (VideoCodec::NvencHevc, "--vpp-resize spline36"),
            (VideoCodec::SvtAv1, "-w 100"),
            (VideoCodec::VtHevc, "-vf scale=100:-2"),
        ] {
            dropped(&Case { codec, extra, ..case(&v) }, "the extra arguments change the picture or this data");
        }
        assert!(choose(&Case { extra: "--aq-mode 3", ..case(&v) }).0.any());

        let seven = video(Some(7), 6, false, 16);
        assert_eq!(choose(&case(&seven)).0, Keep { dv: Some(1), convert: true, ..Keep::default() });
        let hlg = video(Some(8), 4, false, 18);
        assert_eq!(choose(&case(&hlg)).0.dv, Some(4));
        for (v, why) in [
            (video(Some(8), 2, false, 1), "profile 8.2 is not supported"),
            (video(Some(8), 4, false, 16), "the output is not HLG"),
            (video(Some(8), 1, false, 18), "the output is not PQ"),
            (VideoInfo { dovi_usable: false, ..video(Some(8), 1, false, 16) }, "profile 8.1 is not supported"),
        ] {
            assert_eq!(choose(&case(&v)), (Keep::default(), vec![format!("Dolby Vision dropped: {why}")]));
        }
        let (keep, notes) = choose(&Case { dovi_tool: false, ..case(&v) });
        assert_eq!((keep.dv, keep.plus, notes), (None, true, vec!["Dolby Vision dropped: dovi_tool is not installed (Settings)".to_string()]));
        let (keep, notes) = choose(&Case { hdr10plus_tool: false, ..case(&v) });
        assert_eq!((keep.dv, keep.plus, notes), (Some(1), false, vec!["HDR10+ dropped: hdr10plus_tool is not installed (Settings)".to_string()]));
    }

    #[test]
    fn encoder_arguments() {
        let keep = Keep { dv: Some(4), plus: true, ..Keep::default() };
        assert_eq!(keep.encoder_args(VideoCodec::SvtAv1, 0).join(" "), "--dolby-vision-rpu dv0.rpu --hdr10plus-json plus0.json");
        assert_eq!(keep.encoder_args(VideoCodec::NvencAv1, 1).join(" "), "--dolby-vision-profile 10.4 --dolby-vision-rpu dv1.rpu --dhdr10-info plus1.json");
        assert!(keep.encoder_args(VideoCodec::X265, 0).is_empty());
    }

    #[test]
    fn counting() {
        let rpu = [0, 0, 0, 1, 25, 0, 0, 3, 1, 9, 0, 0, 0, 1, 25, 7];
        assert_eq!(count_rpus(&rpu[..]).unwrap(), 2);
        assert_eq!(count_rpus(&[][..]).unwrap(), 0);
        let json = r#"{"JSONInfo":{"a":"SceneInfo"},"SceneInfo":[{"x":{"y":[1,{"z":2}]},"s":"}{\""},{}],"SceneInfoSummary":{"a":[{}]}}"#;
        assert_eq!(count_scenes(json.as_bytes()).unwrap(), 2);
        assert_eq!(count_scenes(&b"{}"[..]).unwrap(), 0);
    }
}
