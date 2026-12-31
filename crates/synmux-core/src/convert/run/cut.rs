// The copied tracks, text subtitles and chapters of a trimmed job.
use super::*;
use crate::convert::retime;

const LIST: &str = "trim.crc";
const REFRESH: &str = "Trim: the video refreshes itself gradually, so it cannot be cut in this container without re-encoding";

impl Runner<'_> {
    /// The track's packets from `from` on, with times from the container's start. `bsf`: see `trim::bare`.
    pub(super) fn listed(&mut self, src: &Path, index: u32, from: Option<f64>, limit: &[&str], bsf: Option<&str>) -> R<Vec<trim::Packet>> {
        let mut args: Vec<OsString> = ["-hide_banner", "-loglevel", "error", "-nostdin", "-y"].iter().map(|s| os(s)).collect();
        if let Some(t) = from {
            args.extend([os("-ss"), os(&format!("{t:.6}"))]);
        }
        args.extend([os("-copyts"), os("-i"), src.as_os_str().to_owned()]);
        args.extend([os("-map"), os(&format!("0:{index}")), os("-c"), os("copy"), os("-copyinkf")]);
        if let Some(f) = bsf {
            args.extend([os("-bsf:0"), os(f)]);
        }
        args.extend(limit.iter().map(|s| os(s)));
        args.extend([os("-f"), os("framecrc"), os(LIST)]);
        let ff = self.tools.ffmpeg.clone();
        let p = self.run_tool("ffmpeg", &ff, &args, Flavor::Ffmpeg, 0.0)?;
        if !p.ok() {
            return Err(self.failed(&p));
        }
        let list = self.tmp.join(LIST);
        let mut found = std::fs::File::open(&list).map(|f| trim::parse_packets(BufReader::new(f))).unwrap_or_default();
        let _ = std::fs::remove_file(&list);
        for p in &mut found {
            p.time -= self.job.media.start - self.early;
            p.dts -= self.job.media.start - self.early;
        }
        Ok(found)
    }

    /// The range of a job that copies its video: from the key picture at or before the asked start to the first one
    /// at or after the asked end.
    pub(super) fn key_range(&mut self, mut r: trim::Range, t: &Track, asked: f64) -> R<trim::Range> {
        let media = &self.job.media;
        let (zero, duration) = (media.start, media.duration);
        // Matroska seeks by its first video track's key pictures
        let first = media.tracks.iter().find(|x| x.kind == Kind::Video && x.file.is_none()).map(|x| x.index);
        let mut exact = r.seeks && !(media.matroska && first != Some(t.index));
        let number = media.tracks.iter().position(|x| x.index == t.index && x.file == t.file).unwrap_or(0) + 1;
        let mut src = self.track_src(t);
        let mut index = t.index;
        let bsf = trim::bare(&t.codec);
        let fps = t.video.as_ref().and_then(|v| v.fps).unwrap_or((25, 1));
        let one = fps.1 as f64 / fps.0 as f64;
        let to = format!("{:.6}", zero + asked + 60.0);
        // H.264 in AVI has no presentation time at all: mkvmerge finds them, so its remux of the video is listed
        let (mut apart, mut remux) = (0.0, None);
        if let Some(id) = t.mkv_id.filter(|_| t.codec == "h264") {
            let here = self.listed(&src, index, None, &["-frames", "8"], None)?;
            if !here.is_empty() && here.iter().all(|p| p.untimed) {
                let options = ["--video-tracks", &id.to_string(), "-A", "-S", "--no-chapters", "--no-attachments", "--no-global-tags"].map(String::from);
                let file = self.pass("keys.mkv", &src, &options)?;
                let there = self.listed(&file, 0, None, &["-frames", "8"], None)?;
                let low = |p: &[trim::Packet]| p.iter().map(|p| p.time).fold(f64::INFINITY, f64::min);
                apart = low(&there) - low(&here);
                (src, index, exact, remux) = (file.clone(), 0, true, Some(file));
            }
        }
        // without a presentation time only MPEG's pictures can be placed; other key pictures would be placed too early
        let mpeg = matches!(t.codec.as_str(), "mpeg4" | "mpeg2video" | "mpeg1video");
        // mkvmerge keeps the decoding time of such a picture from AVI (and MKV), and works out its own for MPEG's files
        let decoding = r.seeks;
        let stored = move |p: &trim::Packet| if p.untimed && decoding { p.dts } else { p.time };
        let mut passed = Vec::new();
        let mut timed = |mut p: Vec<trim::Packet>| {
            if mpeg {
                trim::shown(&mut p, one);
            } else {
                passed.extend(p.iter().filter(|p| p.key && p.untimed).map(|p| p.time));
                p.iter_mut().for_each(|p| p.key &= !p.untimed);
            }
            p.iter_mut().for_each(|p| (p.time, p.dts) = (p.time - apart, p.dts - apart));
            p
        };
        let mut packets = Vec::new();
        let mut start = None;
        for back in [10.0, 40.0, 160.0, f64::INFINITY] {
            let from = (exact && asked > back).then(|| asked - back);
            start = from;
            packets = timed(self.listed(&src, index, from, &["-to", &to], bsf)?);
            if from.is_none() || packets.iter().any(|p| p.key && p.time <= asked + 0.001) {
                if !packets.iter().any(|p| p.time > asked) || !packets.iter().any(|p| p.key) {
                    packets = timed(self.listed(&src, index, from, &[], bsf)?);
                }
                break;
            }
        }
        // the last key picture shown by then
        let last = |p: &[trim::Packet], by: f64, hidden: bool| p.iter().filter(|p| p.key && p.discard == hidden && p.time <= by + 0.001).max_by(|a, b| a.time.total_cmp(&b.time)).cloned();
        // pictures an MP4 edit list hides: mkvmerge keeps them, so before the first key picture after them one of theirs is cut at
        let hidden = packets.iter().any(|p| p.discard);
        let unseen = last(&packets, asked, true);
        packets.retain(|p| !p.discard);
        if packets.is_empty() {
            return Err(Fail::msg("Trim: the pictures' times cannot be read"));
        }
        // not to be taken for a video that starts late
        if !packets.iter().any(|p| p.key) && unseen.is_none() {
            return Err(Fail::msg("Trim: the video's key pictures cannot be found, so it cannot be cut without re-encoding"));
        }
        let times: Vec<(f64, bool)> = packets.iter().map(|p| (p.time, p.key)).collect();
        if trim::place(&times, asked, fps).is_none() {
            return Err(Fail::msg("Trim: the start is past the video's last picture"));
        }
        let packets_untimed = packets.iter().any(|p| p.untimed && p.time <= asked + 0.001);
        let mut key = last(&packets, asked, false);
        // pictures there but none with a time: not to be taken for a video that starts late
        if key.is_none() && !mpeg && packets_untimed {
            return Err(Fail::msg("Trim: the video's key pictures cannot be found, so it cannot be cut without re-encoding"));
        }
        key = key.or(unseen);
        if key.is_none() && hidden {
            return Err(Fail::msg("Trim: the video's first pictures are hidden by the file, so it cannot be cut there without re-encoding; start later"));
        }
        // a video may start inside its first picture: that key picture is the one
        key = key.or_else(|| packets.iter().find(|p| p.key && stored(p) <= asked + 0.001).cloned());
        // a picture that only starts a gradual refresh is clean some pictures later
        if let Some(k) = key.clone().filter(|k| t.codec == "h264" && !k.discard && k.time > 0.001) {
            let count = self.recovery(&src, index, k.time + apart)?;
            if count > 0 && !r.seeks {
                return Err(Fail::msg(REFRESH));
            }
            if count > 0 {
                // the refresh counts the pictures others refer to, in decoding order, and one more to be safe; the video
                // itself says which they are, as not every program marks them in the container, or rightly
                let clean = |refs: &[trim::Packet], key: &trim::Packet| {
                    let at = refs.iter().position(|x| x.dts == key.dts)?;
                    refs.get(at + 1 + count as usize).map(|x| x.time)
                };
                let search = |refs: &[trim::Packet]| refs.iter().rev().find(|k| k.key && clean(refs, k).is_some_and(|c| c <= asked + 0.001)).cloned();
                let mut refs = timed(self.listed(&src, index, start, &["-to", &to], Some(trim::REFERENCES))?);
                refs.retain(|p| !p.discard);
                let mut found = search(&refs);
                if found.is_none() {
                    if start.is_some() {
                        refs = timed(self.listed(&src, index, None, &["-to", &to], Some(trim::REFERENCES))?);
                        refs.retain(|p| !p.discard);
                        found = search(&refs);
                    }
                    found = found.or_else(|| refs.iter().find(|p| p.key).cloned());
                }
                key = found.or(Some(k.clone()));
                // the one taken may be whole, as a file's first picture is
                if let Some(f) = key.as_ref() {
                    if f.dts == k.dts || self.recovery(&src, index, f.time + apart)? > 0 {
                        let broken = clean(&refs, f).map_or(count as f64 * one, |c| c - f.time);
                        self.notes.push(format!("Track {number}: the first {broken:.1} s may be broken up, the video refreshes itself gradually"));
                    }
                }
            }
        }
        // no key picture there: the video's start is not cut
        r.start = key.as_ref().map_or(asked, |k| if k.discard { stored(k) } else { stored(k).max(0.0) });
        if key.as_ref().is_some_and(|k| k.discard) && r.start < -0.001 {
            self.notes.push(format!("Track {number}: {:.1} s of pictures hidden in the source are shown at the start", -r.start));
        }
        let chosen = key.as_ref().map(|k| k.time);
        self.key = key.filter(|k| stored(k) > 0.001 || hidden);
        let mut ended = None;
        if !r.to_end {
            let end = r.end;
            let from = exact.then_some(end - 0.001);
            let until = format!("{:.6}", zero + end + 60.0);
            let after = |p: Vec<trim::Packet>| p.into_iter().filter(|p| p.key && !p.discard && p.time >= end - 0.001).min_by(|a, b| a.time.total_cmp(&b.time));
            let mut next = after(timed(self.listed(&src, index, from, &["-to", &until], bsf)?));
            if next.is_none() {
                next = after(timed(self.listed(&src, index, from, &[], bsf)?));
            }
            let gradual = next.as_ref().filter(|_| t.codec == "h264" && !r.seeks);
            if gradual.map(|k| self.recovery(&src, index, k.time + apart)).transpose()?.is_some_and(|count| count > 0) {
                return Err(Fail::msg(REFRESH));
            }
            match next {
                Some(k) => (r.end, ended) = (stored(&k), Some((end, k.time))),
                None => (r.end, r.to_end, ended) = (duration, true, Some((end, duration))),
            }
        }
        // key pictures that had to be passed over, as they have no time
        let note = |s: f64| format!("Track {number}: cut at {s:.1} s, the nearest key picture found");
        if chosen.is_some_and(|at| passed.iter().any(|&x| x > at + 0.001 && x < asked - 0.5)) {
            self.notes.push(note(r.start));
        }
        if ended.is_some_and(|(end, at)| passed.iter().any(|&x| x >= end && x < at - 0.001)) {
            self.notes.push(note(r.end));
        }
        if let Some(file) = remux {
            let _ = std::fs::remove_file(file);
        }
        Ok(r)
    }

    /// How many reference pictures after the key picture at `at` the video is clean, as its recovery point says; 0: at
    /// once. ffmpeg lists the packets it traces, so the key picture's own is the one read.
    fn recovery(&mut self, src: &Path, index: u32, at: f64) -> R<u32> {
        let time = at + self.job.media.start;
        let (map, to) = (format!("0:{index}"), format!("{:.6}", time + 0.5));
        // a seek may land after the picture asked for: then from further back
        for back in [-0.001, 5.0, 40.0] {
            let from = format!("{:.6}", time - back);
            let mut args: Vec<&std::ffi::OsStr> = vec!["-hide_banner".as_ref(), "-nostdin".as_ref()];
            if time > back {
                args.extend::<[&std::ffi::OsStr; 2]>(["-ss".as_ref(), from.as_ref()]);
            }
            args.extend::<[&std::ffi::OsStr; 2]>(["-copyts".as_ref(), "-i".as_ref()]);
            args.push(src.as_os_str());
            args.extend::<[&std::ffi::OsStr; 13]>([
                "-map".as_ref(), map.as_ref(), "-c".as_ref(), "copy".as_ref(), "-copyinkf".as_ref(), "-bsf:v".as_ref(), "trace_headers".as_ref(),
                "-to".as_ref(), to.as_ref(), "-f".as_ref(), "framecrc".as_ref(), "-flush_packets".as_ref(), "1".as_ref(),
            ]);
            args.push("-".as_ref());
            let said = probe::capture(&self.tools.ffmpeg, &args).map_err(Fail::msg)?;
            let listed = trim::parse_packets(said.stdout.as_bytes());
            if let Some(i) = listed.iter().position(|p| p.key && (p.time - time).abs() < 0.005) {
                let traced = said.stderr.split("] Packet: ").nth(i + 1).unwrap_or_default();
                let count = traced.lines().find_map(|l| l.split_once("recovery_frame_cnt")?.1.rsplit('=').next()?.trim().parse().ok());
                return Ok(count.unwrap_or(0));
            }
        }
        Err(Fail::msg("Trim: a key picture of the video cannot be read"))
    }

    /// An mkvmerge run that makes `name` out of `file`.
    pub(super) fn pass(&mut self, name: &str, file: &Path, options: &[String]) -> R<PathBuf> {
        // laced packets have no times of their own: a later --sync then stretches or drops some (ALAC)
        let mut args: Vec<OsString> = ["--gui-mode", "--ui-language", tools::ENGLISH, "--disable-lacing", "-o", name].iter().map(|s| os(s)).collect();
        args.extend(options.iter().map(|s| os(s)));
        let mut input = os("=");
        input.push(file);
        args.push(input);
        self.begin_hold("Muxing");
        let mm = self.tools.mkvmerge.clone();
        let p = self.run_tool("mkvmerge", &mm, &args, Flavor::Mkv, 0.0)?;
        if !matches!(p.code(), Some(0) | Some(1)) {
            return Err(self.failed(&p));
        }
        Ok(a(&self.tmp.join(name)))
    }

    /// Stream `index` of `file` up to the time `to` of its own, with the times kept, in `name`.
    fn ended(&mut self, name: &str, file: &Path, index: u32, to: f64) -> R<PathBuf> {
        let mut args: Vec<OsString> = ["-hide_banner", "-loglevel", "error", "-nostdin", "-y", "-copyts", "-i"].iter().map(|s| os(s)).collect();
        args.push(file.as_os_str().to_owned());
        args.extend(["-map", &format!("0:{index}"), "-map_metadata", "-1", "-map_chapters", "-1", "-c", "copy", "-to", &format!("{to:.6}"), name].iter().map(|s| os(s)));
        self.begin_hold("Muxing");
        let ff = self.tools.ffmpeg.clone();
        let p = self.run_tool("ffmpeg", &ff, &args, Flavor::Ffmpeg, 0.0)?;
        if !p.ok() {
            return Err(self.failed(&p));
        }
        Ok(a(&self.tmp.join(name)))
    }

    pub(super) fn mkvextract(&mut self, file: &Path, mode: &str, what: &[OsString]) -> R<()> {
        let mut args = vec![os("--ui-language"), os(tools::ENGLISH), os("--gui-mode"), file.as_os_str().to_owned(), os(mode)];
        args.extend_from_slice(what);
        let tool = self.tools.mkvextract.clone();
        let p = self.run_tool("mkvextract", &tool, &args, Flavor::Mkv, 0.0)?;
        if !matches!(p.code(), Some(0) | Some(1)) {
            return Err(self.failed(&p));
        }
        Ok(())
    }

    pub(super) fn extracted(&mut self, file: &Path, mode: &str, what: &str, name: &str) -> R<Vec<u8>> {
        self.mkvextract(file, mode, &[os(what)])?;
        std::fs::read(self.tmp.join(name)).map_err(|e| Fail::msg(format!("Cannot read what mkvextract wrote: {e}")))
    }

    /// How much later `whole` times a packet than the source does, from the same packet found in both: the first
    /// packets of the two need not be the same one (mkvmerge keeps what an MP4 edit list hides). Pictures decide
    /// before sound; None: no track's packets are found once, unchanged.
    pub(super) fn same_packet(&mut self, media: &Media, own: &[(usize, u32)], whole: &Path) -> R<Option<f64>> {
        for kind in [Kind::Video, Kind::Audio] {
            for &(i, tid) in own.iter().filter(|x| media.tracks[x.0].kind == kind) {
                let t = &media.tracks[i];
                let bsf = if t.codec == "aac" { Some("aac_adtstoasc") } else { trim::bare(&t.codec) };
                let mut here = self.listed(&self.track_src(t), t.index, None, &["-frames", "64"], bsf)?;
                let there = self.listed(whole, tid, None, &["-frames", "1000"], bsf)?;
                if here.is_empty() {
                    continue;
                }
                let once = |here: &[trim::Packet]| {
                    let mut found = there.windows(here.len()).filter(|w| w.iter().zip(here).all(|(a, b)| a.size == b.size && a.crc == b.crc));
                    found.next().filter(|_| found.next().is_none()).map(|w| w.to_vec())
                };
                let mut found = once(&here);
                if found.is_none() {
                    // mkvmerge drops the priming of delayed sound
                    here = trim::unprimed(here, kind);
                    found = once(&here);
                }
                if let Some(mut w) = found {
                    // the source's times for these are decoding ones: see `timed_h264`
                    if let Some((_, times)) = self.shown.iter().find(|x| x.0 == i) {
                        here.iter_mut().zip(times).for_each(|(p, &time)| (p.time, p.untimed) = (time, false));
                    }
                    // a remux gives the B pictures of WMV and AVI the times they lack
                    if w[0].untimed != here[0].untimed && matches!(t.codec.as_str(), "vc1" | "wmv3" | "mpeg4") {
                        let fps = t.video.as_ref().and_then(|v| v.fps).unwrap_or((25, 1));
                        for p in [&mut w, &mut here] {
                            trim::shown(p, fps.1 as f64 / fps.0 as f64);
                            p.iter_mut().for_each(|p| p.untimed = false);
                        }
                    }
                    if w[0].untimed == here[0].untimed {
                        // Matroska rounds to 1 ms: the mean over the run takes that out
                        let first = w[0].time - here[0].time;
                        let all: Vec<f64> = w.iter().zip(&here).filter(|(a, b)| a.untimed == b.untimed).map(|(a, b)| a.time - b.time).filter(|d| (d - first).abs() < 0.0015).collect();
                        return Ok(Some(all.iter().sum::<f64>() / all.len() as f64));
                    }
                }
            }
        }
        Ok(None)
    }

    /// The mux inputs for the copied tracks, cut as the encoded ones are: added to `inputs` and `place_of`.
    /// Returns the chapter file for mkvmerge.
    pub(super) fn cut_inputs(&mut self, groups: &[Group], inputs: &mut Vec<MuxInput>, place_of: &mut [Option<(usize, u32)>], want_attach: bool) -> R<Option<&'static str>> {
        const CHAPTERS: &str = "chapters.xml";
        let Some(r) = self.range else { return Ok(None) };
        let job = self.job;
        let media = &job.media;
        let zero = media.start;
        let tmp = a(&self.tmp);
        let ms = |s: f64| -((s * 1000.0).round() as i64);
        let clock = |s: f64| {
            let t = (s.max(0.0) * 1000.0).round() as u64;
            format!("{:02}:{:02}:{:02}.{:03}", t / 3_600_000, t / 60_000 % 60, t / 1000 % 60, t % 1000)
        };
        let mut chapters = None;
        // what the key picture's time is in the video pass
        let mut lead = None;
        let decides = groups.iter().flat_map(|g| &g.tids).map(|x| x.0).filter(|&i| media.tracks[i].kind == Kind::Video).min();
        for (gi, g) in groups.iter().enumerate() {
            let made = g.path.starts_with(&tmp);
            let matroska = made || if g.primary { media.matroska } else { probe::mkv_info(&self.tools, &g.path).is_some_and(|m| m.matroska) };
            // the tracks' numbers in the file the next runs read
            let mut own = g.tids.clone();
            // only Matroska keeps the times through a split, and only it can be extracted from
            let whole = if matroska || (g.tids.is_empty() && !g.chapters) {
                g.path.clone()
            } else {
                let mut options = vec!["--no-attachments".to_string(), "--no-global-tags".to_string()];
                options.extend(select(media, &g.tids));
                // numbered anew, in the order asked for
                own.sort_by_key(|x| x.1);
                own.iter_mut().zip(0..).for_each(|(x, k)| x.1 = k);
                self.pass(&format!("g{gi}.mkv"), &g.path, &options)?
            };
            if g.chapters && media.chapters > 0 {
                let name = format!("source{gi}.xml");
                let xml = String::from_utf8_lossy(&self.extracted(&whole, "chapters", &name, &name)?).into_owned();
                let base = if media.matroska { media.start } else { 0.0 };
                if let Some(cut) = retime::chapters(&xml, r.start + base, if r.to_end { f64::INFINITY } else { r.end + base }) {
                    std::fs::write(self.tmp.join(CHAPTERS), cut).map_err(|e| Fail::msg(format!("Cannot write the chapters: {e}")))?;
                    chapters = Some(CHAPTERS);
                }
            }
            // the whole remux can be large: gone once nothing more is made from it
            let spent = |inputs: &[MuxInput]| {
                if whole != g.path && inputs.iter().all(|x| Path::new(&x.file) != whole) {
                    let _ = std::fs::remove_file(&whole);
                }
            };
            let input = |file: &Path, tracks: Vec<MuxTrack>| MuxInput { file: file.to_string_lossy().into_owned(), primary: g.primary, chapters: false, attachments: false, chapter_sync_ms: None, tracks };
            if g.tids.is_empty() {
                inputs.push(MuxInput { attachments: g.primary && want_attach, ..input(&g.path, Vec::new()) });
                spent(inputs);
                continue;
            }
            // what the file's own zero is in the file mkvmerge splits
            let put = if g.primary { zero } else { -self.outside };
            let base = if !g.primary && !self.edited(g)? {
                put
            } else if g.primary && !made && media.matroska {
                media.start
            } else {
                match self.same_packet(media, &own, &whole)? {
                    Some(apart) => apart + put,
                    None => {
                        let &(i, tid) = own.iter().find(|x| media.tracks[x.0].kind == Kind::Audio).unwrap_or(&own[0]);
                        let first = |p: Vec<trim::Packet>| p.into_iter().map(|p| p.time).reduce(f64::min);
                        let there = first(self.listed(&whole, tid, None, &["-frames", "8"], None)?);
                        let here = first(self.listed(&self.track_src(&media.tracks[i]), media.tracks[i].index, None, &["-frames", "8"], None)?);
                        there.zip(here).map(|(there, here)| there + put - here).ok_or_else(|| Fail::msg("Trim: the tracks' times cannot be read"))?
                    }
                }
            };
            let (from, to) = (r.start + base, r.end + base);
            let shared = if g.primary { &["--no-chapters", "--no-attachments", "--no-global-tags"][..] } else { &["--no-chapters", "--no-attachments"] };
            let first_input = inputs.len();
            for video in [true, false] {
                let mut tids: Vec<(usize, u32)> = own.iter().copied().filter(|x| (media.tracks[x.0].kind == Kind::Video) == video).collect();
                if tids.is_empty() {
                    continue;
                }
                tids.sort_by_key(|x| x.1);
                // mkvmerge cannot split FLAC: ffmpeg ends it, one file for each track
                if !r.to_end {
                    let (flac, others): (Vec<_>, Vec<_>) = tids.into_iter().partition(|x| media.tracks[x.0].codec == "flac");
                    tids = others;
                    for (i, tid) in flac {
                        let t = &media.tracks[i];
                        let file = self.ended(&format!("f{i}.mka"), &whole, tid, to)?;
                        let track = MuxTrack { kind: t.kind, tid: 0, lang: self.lang(&t.lang), title: t.title.clone(), default: t.default, forced: t.forced, video: None, tags: None, sync_ms: Some(ms(from)) };
                        place_of[i] = Some((inputs.len(), 0));
                        inputs.push(MuxInput { primary: false, ..input(&file, vec![track]) });
                    }
                    if tids.is_empty() {
                        continue;
                    }
                }
                let cut = !r.to_end || (video && self.key.is_some()) || tids.iter().any(|x| media.tracks[x.0].codec == "alac");
                let file = if cut {
                    let mut options: Vec<String> = shared.iter().map(|s| s.to_string()).collect();
                    options.extend(select(media, &tids));
                    // the video is split half a picture before each key picture
                    let half = if video {
                        let fps = decides.and_then(|i| media.tracks[i].video.as_ref()?.fps).unwrap_or((25, 1));
                        0.5 * fps.1 as f64 / fps.0 as f64
                    } else {
                        0.0
                    };
                    let start = if video && self.key.is_some() { from - half } else { 0.0 };
                    let end = if r.to_end { String::new() } else { clock(to - half) };
                    // --split belongs to the output, so it goes before the input's own options
                    options.splice(0..0, ["--split".to_string(), format!("parts:{}-{end}", clock(start))]);
                    self.pass(&format!("p{gi}{}.mkv", if video { "v" } else { "" }), &whole, &options)?
                } else {
                    whole.clone()
                };
                let new_id = |k: usize, tid: u32| if cut { k as u32 } else { tid };
                // rounded up, the shift would put the first key picture before zero, where mkvmerge drops it
                let mut shift = if video { -((from * 1000.0 + 0.01).floor() as i64) } else { ms(from) };
                if let Some(key) = self.key.clone().filter(|_| video) {
                    if lead.is_none() {
                        let k = tids.iter().position(|x| Some(x.0) == decides).unwrap_or(0);
                        let t = &media.tracks[tids[k].0];
                        let got = self.listed(&file, new_id(k, tids[k].1), None, &["-frames", "1"], trim::bare(&t.codec))?;
                        let got = got.first().filter(|p| p.size == key.size && p.crc == key.crc);
                        lead = Some(got.ok_or_else(|| Fail::msg("Trim failed: the video does not start at the chosen key picture"))?.time + zero);
                        // headers neither apart from the pictures nor in this one: the same size whatever is done with them
                        if t.codec == "mpeg4" {
                            let mut sizes = Vec::new();
                            for bsf in [None, Some("remove_extra"), Some("dump_extra=freq=k")] {
                                sizes.push(self.listed(&file, new_id(k, tids[k].1), None, &["-frames", "1"], bsf)?.first().map(|p| p.size));
                            }
                            if sizes.windows(2).all(|x| x[0] == x[1]) {
                                return Err(Fail::msg("Trim: the video's headers are only at its start, so it cannot be cut there without re-encoding"));
                            }
                        }
                    }
                    shift = ms(lead.unwrap_or(from));
                    for &(i, _) in tids.iter().filter(|x| Some(x.0) != decides) {
                        let t = &media.tracks[i];
                        let fps = t.video.as_ref().and_then(|v| v.fps).unwrap_or((25, 1));
                        let near = 0.5 * fps.1 as f64 / fps.0 as f64;
                        let until = format!("{:.6}", zero + r.start + 1.0);
                        let own = self.listed(&self.track_src(t), t.index, None, &["-to", &until], None)?;
                        if !own.iter().any(|p| p.key && (p.time - r.start).abs() < near) {
                            self.notes.push(format!("Track {}: it has no key picture at the start, so it is broken up to its next one", i + 1));
                        }
                    }
                }
                let mut tracks = Vec::new();
                for (k, &(i, tid)) in tids.iter().enumerate() {
                    let t = &media.tracks[i];
                    let id = new_id(k, tid);
                    let track = MuxTrack { kind: t.kind, tid: id, lang: self.lang(&t.lang), title: t.title.clone(), default: t.default, forced: t.forced, video: None, tags: None, sync_ms: Some(shift) };
                    if t.kind == Kind::Subtitle {
                        let none = format!("Track {} left out: it has no lines in the range", i + 1);
                        // a split with nothing in it may write no file
                        if !file.exists() {
                            self.notes.push(none);
                            continue;
                        }
                        let ass = matches!(t.codec.as_str(), "ass" | "ssa");
                        if ass || matches!(t.codec.as_str(), "subrip" | "srt" | "text" | "mov_text") {
                            let name = format!("s{i}.{}", if ass { "ass" } else { "srt" });
                            let text = String::from_utf8(self.extracted(&file, "tracks", &format!("{id}:{name}"), &name)?).map_err(|_| Fail::msg(format!("Trim: the text of track {} is not UTF-8", i + 1)))?;
                            let end = (!r.to_end).then_some(to);
                            let (text, lines) = if ass { retime::ass(&text, from, end) } else { retime::srt(&text, from, end) };
                            if lines == 0 {
                                self.notes.push(none);
                                continue;
                            }
                            std::fs::write(self.tmp.join(&name), text).map_err(|e| Fail::msg(format!("Cannot write the subtitles: {e}")))?;
                            place_of[i] = Some((inputs.len(), 0));
                            inputs.push(MuxInput { primary: false, ..input(Path::new(&name), vec![MuxTrack { tid: 0, ..track }]) });
                            continue;
                        }
                        // as the split file's times
                        let lines: Vec<(f64, f64)> = if t.codec == "hdmv_pgs_subtitle" {
                            let name = format!("s{i}.sup");
                            retime::pgs(&self.extracted(&file, "tracks", &format!("{id}:{name}"), &name)?)
                        } else {
                            self.listed(&file, id, None, &[], None)?.iter().filter(|p| !p.discard).map(|p| (p.time + zero, p.time + zero + p.duration)).collect()
                        };
                        if !lines.iter().any(|&(a, b)| (a >= from - 0.0005 || b > from + 0.0005) && (r.to_end || a < to)) {
                            self.notes.push(none);
                            continue;
                        }
                        if lines.iter().any(|&(a, b)| a < from - 0.0005 && b > from + 0.0005) {
                            self.notes.push(format!("Track {}: the subtitle on screen at the start is lost", i + 1));
                        }
                        if !matches!(t.codec.as_str(), "hdmv_pgs_subtitle" | "dvd_subtitle" | "dvb_subtitle") && !r.to_end && lines.iter().any(|&(a, b)| a < to && b > to + 0.0005) {
                            self.notes.push(format!("Track {}: the subtitle on screen at the end keeps its full length", i + 1));
                        }
                    }
                    tracks.push((i, track));
                }
                if !tracks.is_empty() {
                    for (i, t) in &tracks {
                        place_of[*i] = Some((inputs.len(), t.tid));
                    }
                    inputs.push(input(&file, tracks.into_iter().map(|x| x.1).collect()));
                }
            }
            // the source's own attachments and global tags: from an input that is the file itself
            if g.primary {
                let own = g.path.to_string_lossy();
                match inputs[first_input..].iter_mut().find(|x| x.file == own) {
                    Some(x) => x.attachments = want_attach,
                    None => inputs.push(MuxInput { attachments: want_attach, ..input(&g.path, Vec::new()) }),
                }
            }
            spent(inputs);
        }
        Ok(chapters)
    }
}

/// mkvmerge's options that keep these tracks of its input, numbered in the output by their order in the input:
/// left alone, it puts pictures before sound and sound before subtitles.
fn select(media: &Media, tids: &[(usize, u32)]) -> Vec<String> {
    let mut out = Vec::new();
    for (kind, option, none) in [(Kind::Video, "--video-tracks", "-D"), (Kind::Audio, "--audio-tracks", "-A"), (Kind::Subtitle, "--subtitle-tracks", "-S")] {
        let ids = tids.iter().filter(|x| media.tracks[x.0].kind == kind).map(|x| x.1.to_string()).collect::<Vec<_>>();
        match ids.is_empty() {
            true => out.push(none.into()),
            false => out.extend([option.into(), ids.join(",")]),
        }
    }
    let mut order: Vec<u32> = tids.iter().map(|x| x.1).collect();
    order.sort_unstable();
    if !order.is_empty() {
        out.extend(["--track-order".into(), order.iter().map(|x| format!("0:{x}")).collect::<Vec<_>>().join(",")]);
    }
    out
}
