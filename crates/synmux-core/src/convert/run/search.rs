// Automatic quality and chunks.
use super::*;
use crate::convert::trim;

/// The whole of the current stage.
pub(super) const WHOLE: (f32, f32) = (0.0, 1.0);

/// How many pictures at `to` fps last as long as `frames` at `from` fps, rounded up.
pub(super) fn converted(frames: u64, from: (u32, u32), to: (u32, u32)) -> u64 {
    (frames as u128 * to.0 as u128 * from.1 as u128).div_ceil(to.1 as u128 * from.0 as u128) as u64
}

/// Where a quality sample at `t` seconds starts for a filter script, which is told its first source picture, one
/// that starts a group of the rate change. Also that picture's number in the encode. `from_start`: the range's first.
fn sample_start(t: f64, from_start: u64, rates: ((u32, u32), (u32, u32)), out: (u32, u32)) -> (u64, u64) {
    let (from, to) = rates;
    let rate = from.0 as f64 / from.1 as f64;
    let group = filter::reduced(to.0 as u64 * from.1 as u64, to.1 as u64 * from.0 as u64).1 as u64;
    let first = (from_start + (t * rate).round() as u64) / group * group;
    (first, (first.saturating_sub(from_start) as f64 / rate * (out.0 as f64 / out.1 as f64)).round() as u64)
}

// ---------- decoder and encoder pairs, several at once ----------

pub(super) struct Pair {
    dec: Vec<OsString>,
    exe: PathBuf,
    enc: Vec<OsString>,
    frames: u64,
    /// The drawing step between the two.
    draw: Option<Vec<OsString>>,
}

pub(super) struct Active {
    k: usize,
    dec: Proc,
    enc: Proc,
    draw: Option<Proc>,
    accepted: bool,
}

pub(super) enum Stop {
    /// Cancelled, or a process that could not be run at all.
    Fail(Fail),
    /// An encoder failed: its line.
    Encoder(String),
    /// The pictures did not arrive as they should.
    Pictures(String),
}

impl From<Fail> for Stop {
    fn from(f: Fail) -> Stop {
        Stop::Fail(f)
    }
}

/// What a pair has finished.
enum Part {
    /// The decoder sent this many pictures.
    Pictures(u64),
    /// The encoder's file is complete.
    File,
}

/// The pictures looked at where a chunk starts, before anything is encoded.
const PROBE: u64 = 8;

/// What the scan of a whole track found.
pub(super) struct Scan {
    pub(super) crc: Vec<(u64, u32)>,
    plan: Vec<(u64, u64)>,
    phase: f64,
    pub(super) dup: u64,
    pub(super) drop: u64,
    pub(super) damaged: bool,
}

pub(super) const DAMAGED: &str = "Source damaged or incomplete";

/// The check for samples.
fn some_pictures(_: usize, part: Part) -> Result<(), String> {
    match part {
        Part::Pictures(0) => Err("no pictures in a sample".into()),
        _ => Ok(()),
    }
}

/// The start of a file, enough for its headers.
pub(super) fn head_of(p: &Path) -> std::io::Result<Vec<u8>> {
    let mut b = Vec::new();
    std::fs::File::open(p)?.take(64 << 10).read_to_end(&mut b)?;
    Ok(b)
}

impl<'a> Runner<'a> {
    /// The borders of the picture, judged by places all over the track.
    pub(super) fn detect_crop(&mut self, s: &Source, dur: f64) -> R<Option<[u32; 4]>> {
        const PLACES: usize = 9;
        let ff = self.tools.ffmpeg.clone();
        let mut found = Vec::new();
        for i in 0..PLACES {
            let file = format!("crop{i}.txt");
            let at = dur * (0.08 + 0.84 * i as f64 / (PLACES - 1) as f64);
            self.span = (i as f32 / PLACES as f32, 1.0 / PLACES as f32);
            let p = self.run_tool("ffmpeg", &ff, &s.crop_args(at, &file), Flavor::Ffmpeg, 0.0);
            self.span = WHOLE;
            let path = self.tmp.join(&file);
            let p = p?;
            if let Some(m) = self.source_memory(&p) {
                return Err(Fail::Memory(m));
            }
            if p.ok() {
                found.extend(std::fs::read_to_string(&path).ok().and_then(|t| filter::parse_crop(&t)));
            }
            let _ = std::fs::remove_file(&path);
        }
        Ok(filter::merge_crop(&found, s.info.width & !1, s.info.height & !1))
    }

    /// Auto quality on a filtered track: every sample goes through the filters once, into a lossless file that the
    /// search then reads like a source; subtitles are drawn into it here, and HDR is made SDR.
    pub(super) fn find_filtered_quality(&mut self, s: &Source, script: &Script, plan: &filter::Plan, vo: &VideoOptions, exe: &Path, starts: &[f64]) -> R<Result<i32, String>> {
        let ff = self.tools.ffmpeg.clone();
        let s = &Source { info: &plan.decoded, ..*s };
        let name = |i: usize| format!("f{i}.mkv");
        let (from, to) = script.rates;
        let frames = quality::sample_frames(plan.fps.0 as f64 / plan.fps.1 as f64);
        // as many source pictures as give that many filtered ones
        let sources = converted(frames, to, from);
        let notes = self.notes.len();
        let mut made = Ok(());
        for (i, t) in starts.iter().enumerate() {
            self.span = (i as f32 / starts.len() as f32, 1.0 / starts.len() as f32);
            let (mut seek, mut args, mut start) = (Some(*t), script.args.clone(), 0);
            // the number of the sample's first picture in the encode
            let mut picture = (t * (plan.fps.0 as f64 / plan.fps.1 as f64)).round() as u64;
            if self.o.filters.script.is_some() {
                // filter.py is told which picture the sample starts at, one that starts a group of the rate change
                let rate = from.0 as f64 / from.1 as f64;
                let from_start = s.range.map_or(0, |r| r.first);
                let (first, number) = sample_start(*t, from_start, script.rates, plan.fps);
                seek = match s.range {
                    Some(_) => Some(first.saturating_sub(from_start) as f64 / rate),
                    None => chunk::seek_to(first, 0.0, rate),
                };
                args.push(format!("start={first}"));
                start = first;
                picture = number;
            }
            let dec = s.sample_args(seek, sources);
            let dur = sources as f64 * from.1 as f64 / from.0 as f64;
            let script = Script { engine: script.engine, args, rates: script.rates, start };
            let draw = self.drawing(picture, plan.fps, &plan.info, s.ten_bit);
            made = self.pipeline((&ff, dec), Some(&script), draw.as_deref(), (&ff, encode::ffv1_args(&name(i))), &name(i), dur, None, &mut false).map(|_| ());
            if made.is_err() {
                break;
            }
        }
        self.span = WHOLE;
        // the whole encode judges the source
        let said = self.notes.split_off(notes);
        self.notes.extend(said.into_iter().filter(|n| prepared::is_note(n)));
        self.begin("Finding quality");
        let found = match made {
            Ok(()) => {
                let (info, ten_bit) = (self.toned(&plan.info), self.depth(s.ten_bit));
                let files: Vec<PathBuf> = (0..starts.len()).map(|i| self.tmp.join(name(i))).collect();
                let sample = |i: usize| Source { path: &files[i], index: 0, info: &info, ten_bit, fps: plan.fps, range: None, delay: 0.0 };
                let decs = (0..files.len()).map(|i| sample(i).sample_args(None, frames)).collect();
                let r = self.search_quality(&sample(0), decs, vo, exe);
                self.measured(r)
            }
            Err(e) => self.measured(Err(Stop::Fail(e))),
        };
        for i in 0..starts.len() {
            let _ = std::fs::remove_file(self.tmp.join(name(i)));
        }
        found
    }

    /// Auto quality on a script: seeking in one runs it again, so every sample is read once into a lossless file that
    /// the search then reads like a source. Also with subtitles to draw or HDR to make SDR: the sample then holds that.
    pub(super) fn find_script_quality(&mut self, s: &Source, vo: &VideoOptions, exe: &Path, starts: &[f64]) -> R<Result<i32, String>> {
        let ff = self.tools.ffmpeg.clone();
        let name = |i: usize| format!("f{i}.mkv");
        let frames = quality::sample_frames(s.fps.0 as f64 / s.fps.1 as f64);
        let notes = self.notes.len();
        let mut made = Ok(());
        for (i, t) in starts.iter().enumerate() {
            self.span = (i as f32 / starts.len() as f32, 1.0 / starts.len() as f32);
            let dur = frames as f64 * s.fps.1 as f64 / s.fps.0 as f64;
            let picture = (t * s.fps.0 as f64 / s.fps.1 as f64).round() as u64;
            let draw = self.drawing(picture, s.fps, s.info, s.ten_bit);
            made = self.pipeline((&ff, s.sample_args(Some(*t), frames)), None, draw.as_deref(), (&ff, encode::ffv1_args(&name(i))), &name(i), dur, None, &mut false).map(|_| ());
            if made.is_err() {
                break;
            }
        }
        self.span = WHOLE;
        self.notes.truncate(notes); // the whole encode judges the source
        self.begin("Finding quality");
        let found = match made {
            Ok(()) => {
                // what the sample holds needs no filters
                let info = VideoInfo {
                    width: s.info.width & !1,
                    height: s.info.height & !1,
                    interlaced: false,
                    bwdif: false,
                    unmark: false,
                    turn: Rotate::Off, // the sample is already turned
                    color: encode::effective_color(&self.toned(s.info)),
                    ..s.info.clone()
                };
                let ten_bit = self.depth(s.ten_bit);
                let files: Vec<PathBuf> = (0..starts.len()).map(|i| self.tmp.join(name(i))).collect();
                let sample = |i: usize| Source { path: &files[i], index: 0, info: &info, ten_bit, fps: s.fps, range: None, delay: 0.0 };
                let decs = (0..files.len()).map(|i| sample(i).sample_args(None, frames)).collect();
                let r = self.search_quality(&sample(0), decs, vo, exe);
                self.measured(r)
            }
            Err(e) => self.measured(Err(Stop::Fail(e))),
        };
        for i in 0..starts.len() {
            let _ = std::fs::remove_file(self.tmp.join(name(i)));
        }
        found
    }

    fn start_pair(&self, k: usize, j: &Pair) -> R<Active> {
        let (r, w) = make_pipe().map_err(|e| Fail::msg(format!("Cannot make a pipe: {e}")))?;
        let (r, w, lines) = match &j.draw {
            Some(args) => {
                let (r2, w2) = make_pipe().map_err(|e| Fail::msg(format!("Cannot make a pipe: {e}")))?;
                (r2, w, Some((args, r, w2)))
            }
            None => (r, w, None),
        };
        let enc = self.start(&exe_name(&j.exe), &j.exe, &j.enc, Flavor::Plain, r, None)?;
        let draw = match lines {
            Some((args, input, output)) => Some(self.start(self.drawer().0, &self.tools.ffmpeg, args, Flavor::Ffmpeg, input, Some(output))?),
            None => None,
        };
        let dec = self.start("ffmpeg", &self.tools.ffmpeg, &j.dec, Flavor::Ffmpeg, Stdio::null(), Some(w))?;
        Ok(Active { k, dec, draw, enc, accepted: false })
    }

    /// Runs decoder-encoder pairs, `workers` at a time, in order; the first failure ends them all. `accept` sees
    /// what each pair (by index) finished and may say what is wrong with it. `span`: the part of the stage this is.
    fn pairs(
        &mut self,
        jobs: &[Pair],
        workers: usize,
        span: (f32, f32),
        accept: &dyn Fn(usize, Part) -> Result<(), String>,
    ) -> Result<Vec<u64>, Stop> {
        let total = jobs.iter().map(|j| j.frames).sum::<u64>().max(1);
        let mut sent = vec![0; jobs.len()];
        let mut active: Vec<Active> = Vec::new(); // dropped on every way out, which kills what still runs
        let (mut next, mut finished) = (0, 0);
        loop {
            self.check()?;
            while next < jobs.len() && active.len() < workers.max(1) {
                active.push(self.start_pair(next, &jobs[next])?);
                next += 1;
            }
            let (mut now, mut fps, mut ended) = (finished, 0.0, false);
            let mut i = 0;
            while i < active.len() {
                let x = &mut active[i];
                let enc_over = x.enc.poll()?;
                let dec_over = x.dec.poll()?;
                let draw_over = match &mut x.draw {
                    Some(p) => p.poll()?,
                    None => true,
                };
                let (frames, rate, produced) = {
                    let g = lock(&x.dec.prog);
                    (g.frames, g.fps, g.frames > 0 || g.out_us > 0)
                };
                // before the others, which fail when its pipes break
                if let Some(p) = x.draw.as_ref().filter(|p| draw_over && burn::failed_by_itself(p.ok(), &lock(&p.tail))) {
                    self.check()?;
                    return Err(Stop::Pictures(p.error_line()));
                }
                if enc_over && !x.enc.ok() {
                    self.check()?; // a cancel kills them too
                    // a decoder that never produced a picture is the root cause
                    return Err(if dec_over && !x.dec.ok() && !produced && x.enc.no_device().is_none() {
                        Stop::Pictures(x.dec.error_line())
                    } else {
                        Stop::Encoder(x.enc.error_line())
                    });
                }
                if dec_over && x.dec.ok() && !x.accepted {
                    accept(x.k, Part::Pictures(frames)).map_err(Stop::Pictures)?;
                    x.accepted = true;
                }
                if dec_over && enc_over && draw_over {
                    self.check()?;
                    // before the decoder's, which fails when its pipe breaks
                    if let Some(p) = x.draw.as_ref().filter(|p| !p.ok()) {
                        return Err(Stop::Pictures(p.error_line()));
                    }
                    if !x.dec.ok() {
                        return Err(Stop::Pictures(x.dec.error_line()));
                    }
                    if let Some(p) = &x.draw {
                        if lock(&p.prog).frames != frames {
                            return Err(Stop::Pictures(format!("the {} step lost pictures", self.drawer().1)));
                        }
                        self.note_fonts(p);
                    }
                    accept(x.k, Part::File).map_err(Stop::Pictures)?;
                    self.keep_build(&x.enc);
                    sent[x.k] = frames;
                    finished += jobs[x.k].frames;
                    now += jobs[x.k].frames;
                    active.swap_remove(i);
                    ended = true;
                    continue;
                }
                now += frames.min(jobs[x.k].frames);
                if !dec_over {
                    fps += x.dec.fps(rate, frames);
                }
                i += 1;
            }
            self.tick(span.0 + span.1 * (now as f64 / total as f64) as f32, fps);
            if next == jobs.len() && active.is_empty() {
                return Ok(sent);
            }
            if !ended {
                std::thread::sleep(Duration::from_millis(60));
            }
        }
    }

    /// Reads the whole track once for its checksums and scene changes, and plans the chunks. Or says why not.
    pub(super) fn scan(&mut self, s: &Source, dur: f64) -> R<Result<Scan, String>> {
        let (crc, cuts) = (self.tmp.join("scan.crc"), self.tmp.join("scan.txt"));
        let ff = self.tools.ffmpeg.clone();
        let p = self.run_tool("ffmpeg", &ff, &s.scan_args("scan.crc", "scan.txt"), Flavor::Ffmpeg, dur)?;
        let sums = std::fs::read_to_string(&crc).ok().and_then(|t| chunk::parse_crc(&t));
        let seen = std::fs::File::open(&cuts).ok().map(|f| chunk::parse_cuts(BufReader::new(f)));
        let _ = std::fs::remove_file(&crc);
        let _ = std::fs::remove_file(&cuts);
        if !p.ok() {
            return Ok(Err(p.error_line()));
        }
        let (Some(crc), Some((first, cuts))) = (sums, seen) else { return Ok(Err("the scan cannot be read".into())) };
        let (sent, dup, drop) = {
            let g = lock(&p.prog);
            (g.frames, g.dup, g.drop)
        };
        if crc.is_empty() || crc.len() as u64 != sent {
            return Ok(Err(format!("the scan has {} of {sent} frames", crc.len())));
        }
        let fps = s.fps.0 as f64 / s.fps.1 as f64;
        // a range's pictures are counted from its first one
        let phase = if s.range.is_some() { 0.0 } else { chunk::phase(first, fps) };
        let damaged = !self.unsure && dur - crc.len() as f64 / fps > 1.0 || lock(&p.tail).iter().any(|l| !self.seek_noise(l));
        let plan = chunk::plan(crc.len() as u64, &chunk::cut_frames(&cuts, phase, fps), fps);
        let mut scan = Scan { crc, plan, phase, dup, drop, damaged };
        let good = self.probe_cuts(s, &scan)?;
        match chunk::merge(&scan.plan, &good) {
            Some(p) => scan.plan = p,
            None => {
                let bad = good.iter().filter(|g| !**g).count();
                return Ok(Err(format!("{bad} of {} chunk starts give other pictures", good.len() - 1)));
            }
        }
        // only a range has its first chunk checked, and no other can take its place
        if !good.is_empty() && !good[0] {
            return Ok(Err("the range's start gives other pictures".into()));
        }
        Ok(Ok(scan))
    }

    /// Whether seeking to each chunk gives the scan's pictures, judged by its first ones.
    fn probe_cuts(&mut self, s: &Source, scan: &Scan) -> R<Vec<bool>> {
        let ff = self.tools.ffmpeg.clone();
        let mut good = vec![true; scan.plan.len()];
        let starts: Vec<usize> = (usize::from(s.range.is_none())..scan.plan.len()).collect();
        for some in starts.chunks(chunk::workers(s.info.width, s.info.height, chunk::free_ram())) {
            let mut procs = Vec::new();
            for &k in some {
                let (first, len) = scan.plan[k];
                let args = s.probe_args(s.seek_of(first, scan.phase), len.min(PROBE), &format!("p{k}.crc"));
                procs.push(self.start("ffmpeg", &ff, &args, Flavor::Ffmpeg, Stdio::null(), None)?);
            }
            self.wait(&mut procs.iter_mut().collect::<Vec<_>>(), 0, 0.0)?;
            for (p, &k) in procs.iter().zip(some) {
                let (first, len) = scan.plan[k];
                let file = self.tmp.join(format!("p{k}.crc"));
                let sums = std::fs::read_to_string(&file).unwrap_or_default();
                good[k] = p.ok() && chunk::same_pictures(&scan.crc, first, len.min(PROBE), &sums);
                let _ = std::fs::remove_file(&file);
            }
        }
        Ok(good)
    }

    /// Encodes the track as chunks into `out`. Or says why it has to be encoded whole (empty: chunks would bring
    /// nothing); nothing is left behind then.
    pub(super) fn chunks(&mut self, s: &Source, scan: &Scan, vo: &VideoOptions, exe: &Path, out: &str) -> R<Result<(), String>> {
        let codec = self.o.video;
        let plan = &scan.plan;
        let workers = chunk::workers(s.info.width, s.info.height, chunk::free_ram()).min(plan.len());
        if workers < 2 {
            return Ok(Err(String::new()));
        }
        let mut share = chunk::share(codec, workers, cores());
        if codec == VideoCodec::X264 {
            share.push("--stitchable".into()); // the same headers whatever the pictures are
        }
        let color = encode::effective_color(&self.toned(s.info));
        let name = |k: usize| format!("c{k}.{}", encode::video_ext(codec));
        let jobs: Vec<Pair> = plan
            .iter()
            .enumerate()
            .map(|(k, &(first, frames))| Pair {
                dec: s.chunk_args(s.seek_of(first, scan.phase), frames, &format!("c{k}.crc")),
                exe: exe.to_path_buf(),
                enc: encode::encoder_args(codec, vo, self.o.content, &color, s.fps, &share, &name(k)),
                frames,
                draw: self.drawing(first, s.fps, s.info, s.ten_bit),
            })
            .collect();
        let tmp = self.tmp.clone();
        let headers = std::cell::RefCell::new(None); // the first finished chunk's
        let accept = |k: usize, part: Part| match part {
            Part::Pictures(sent) => {
                let (first, len) = plan[k];
                let sums = std::fs::read_to_string(tmp.join(format!("c{k}.crc"))).unwrap_or_default();
                if sent == len && chunk::same_pictures(&scan.crc, first, len, &sums) {
                    Ok(())
                } else {
                    Err(format!("chunk {}: the pictures differ", k + 1))
                }
            }
            Part::File => {
                let h = head_of(&tmp.join(name(k))).map(|b| chunk::headers(codec, &b)).unwrap_or_default();
                if !h.is_empty() && *headers.borrow_mut().get_or_insert_with(|| h.clone()) == h {
                    Ok(())
                } else {
                    Err(format!("chunk {}: the stream headers differ", k + 1))
                }
            }
        };
        let done = match self.pairs(&jobs, workers, (0.0, 1.0), &accept) {
            Ok(_) => self.join(plan, &name, scan.crc.len() as u64, out)?,
            Err(Stop::Fail(f)) => return Err(f),
            Err(Stop::Encoder(e) | Stop::Pictures(e)) => Err(e),
        };
        for k in 0..plan.len() {
            let _ = std::fs::remove_file(tmp.join(name(k)));
            let _ = std::fs::remove_file(tmp.join(format!("c{k}.crc")));
        }
        if done.is_err() {
            let _ = std::fs::remove_file(tmp.join(out));
        }
        self.check()?;
        self.seen.args = jobs.into_iter().map(|j| j.enc).collect();
        Ok(done)
    }

    /// The finished chunks one after the other in `out`; each is deleted once it is in. A disk error is the
    /// job's: a whole encode would need the same room.
    fn join(&self, plan: &[(u64, u64)], name: &dyn Fn(usize) -> String, total: u64, out: &str) -> R<Result<(), String>> {
        let io = |e: std::io::Error| Fail::msg(format!("Cannot join the chunks: {e}"));
        let mut w = BufWriter::with_capacity(1 << 20, std::fs::File::create(self.tmp.join(out)).map_err(io)?);
        let mut head = None;
        for (k, &(first, len)) in plan.iter().enumerate() {
            self.check()?;
            let p = self.tmp.join(name(k));
            let mut f = BufReader::with_capacity(1 << 20, std::fs::File::open(&p).map_err(io)?);
            if self.o.video == VideoCodec::SvtAv1 {
                match chunk::append_ivf(&mut f, &mut w, first, len, total, &mut head) {
                    Ok(()) => {}
                    Err(chunk::JoinError::Io(e)) => return Err(io(e)),
                    Err(chunk::JoinError::Format(e)) => return Ok(Err(format!("chunk {}: {e}", k + 1))),
                }
            } else {
                std::io::copy(&mut f, &mut w).map_err(io)?;
            }
            drop(f);
            let _ = std::fs::remove_file(&p);
        }
        w.flush().map_err(io)?;
        Ok(Ok(()))
    }

    /// Only a cancel or a lack of memory ends the job; any other failure to measure becomes its reason.
    pub(super) fn measured<T>(&self, r: Result<T, Stop>) -> R<Result<T, String>> {
        match r {
            Ok(v) => Ok(Ok(v)),
            Err(Stop::Fail(e @ (Fail::Cancelled | Fail::Memory(_)))) => Err(e),
            // no other quality would do either: the file fails now
            Err(Stop::Encoder(m)) if m == NO_AMF || m == NO_QSV || m == NO_APPLE || m == NO_SVT || m.ends_with(BAD_CPU) || m.ends_with(UPDATE_CPU) => Err(Fail::Msg(m)),
            Err(Stop::Fail(Fail::Msg(m)) | Stop::Encoder(m) | Stop::Pictures(m)) => {
                self.check()?;
                Ok(Err(m))
            }
        }
    }

    /// The bytes of the track's packets, the seconds they cover and where the samples for its quality start (empty: no idea).
    pub(super) fn packets(&mut self, s: &Source, dur: f64) -> Result<(u64, Option<f64>, Vec<f64>), Stop> {
        const LIST: &str = "packets.crc";
        if self.host.is_some() {
            // only copying them would run the whole script
            return Err(Stop::Pictures("a script has no packets".into()));
        }
        let ff = self.tools.ffmpeg.clone();
        let p = self.run_tool("ffmpeg", &ff, &s.packet_args(LIST), Flavor::Ffmpeg, dur)?;
        let list = self.tmp.join(LIST);
        let found = std::fs::File::open(&list).ok().and_then(|f| scenes::parse_packets(BufReader::new(f)));
        let _ = std::fs::remove_file(&list);
        match found.map(|v| match &s.range {
            Some(r) => trim::within(v, r),
            None => v,
        }) {
            Some(v) if p.ok() => Ok((v.iter().map(|x| x.1).sum(), scenes::packet_span(&v), scenes::samples(&v, dur))),
            _ => Err(Stop::Pictures("the packets cannot be read".into())),
        }
    }

    /// The quality number to use, or why it could not be found.
    pub(super) fn find_quality(&mut self, s: &Source, vo: &VideoOptions, exe: &Path, starts: &[f64]) -> R<Result<i32, String>> {
        let frames = quality::sample_frames(s.fps.0 as f64 / s.fps.1 as f64);
        let decs = starts.iter().map(|t| s.sample_args(Some(*t), frames)).collect();
        let r = self.search_quality(s, decs, vo, exe);
        self.measured(r)
    }

    /// `decs`: each sample's decoder arguments; `s` says what their pictures are.
    fn search_quality(&mut self, s: &Source, decs: Vec<Vec<OsString>>, vo: &VideoOptions, exe: &Path) -> Result<i32, Stop> {
        let codec = self.o.video;
        let frames = quality::sample_frames(s.fps.0 as f64 / s.fps.1 as f64);
        let workers = if codec.hardware() { 1 } else { chunk::workers(s.info.width, s.info.height, chunk::free_ram()) };
        let share = if codec.nvenc() {
            scenes::max_bitrate_args(scenes::max_bitrate(s.info.width, s.info.height, &vo.extra))
        } else {
            chunk::share(codec, workers, cores())
        };
        let color = encode::effective_color(s.info);
        let (lo, hi) = quality::range(codec, self.o.content);
        // the stage in equal parts: the ceilings, then encoding and scoring for every number tried
        let part = 1.0 / (1 + 2 * quality::steps(lo, hi)) as f32;
        let small = part / decs.len() as f32;
        let mut ceilings = Vec::new();
        for (i, d) in decs.iter().enumerate() {
            ceilings.push(self.score(s, d, None, frames, (small * i as f32, small))?);
        }
        let mut at = part;
        quality::search(lo, hi, |q| {
            let vo = VideoOptions { quality: q, ..vo.clone() };
            let name = |i: usize| format!("q{i}.{}", encode::video_ext(codec));
            let jobs: Vec<Pair> = decs
                .iter()
                .enumerate()
                .map(|(i, d)| Pair {
                    dec: d.clone(),
                    exe: exe.to_path_buf(),
                    enc: encode::encoder_args(codec, &vo, self.o.content, &color, s.fps, &share, &name(i)),
                    frames,
                    draw: None,
                })
                .collect();
            let sent = self.pairs(&jobs, workers, (at, part), &some_pictures)?;
            let mut good = true;
            for (i, d) in decs.iter().enumerate() {
                let (n, score, cambi) = self.score(s, d, Some(&name(i)), frames, (at + part + small * i as f32, small))?;
                if n != sent[i] || n != ceilings[i].0 {
                    return Err(Stop::Pictures("the samples' frame counts differ".into()));
                }
                if !quality::good(score, ceilings[i].1) || !scenes::banding_ok(cambi, ceilings[i].2) {
                    good = false;
                    break;
                }
            }
            for i in 0..decs.len() {
                let _ = std::fs::remove_file(self.tmp.join(name(i)));
            }
            at += 2.0 * part;
            Ok(good)
        })
    }

    /// Number, VMAF and banding (hardware encoders only, else 0) of a sample's pictures (None: the source's own) against those
    /// `dec` sends.
    fn score(&mut self, s: &Source, dec: &[OsString], sample: Option<&str>, frames: u64, span: (f32, f32)) -> Result<(u64, f64, f64), Stop> {
        let (sent, log) = self.compare(s, dec, sample, frames, span)?;
        match std::fs::read_to_string(&log).ok().and_then(|t| quality::parse_score(&t)) {
            Some((n, ..)) if n != sent => Err(Stop::Pictures("the samples' frame counts differ".into())),
            Some((_, _, None)) if self.o.video.hardware() => Err(Stop::Pictures("no banding score".into())),
            Some((n, v, cambi)) => Ok((n, v, cambi.unwrap_or(0.0))),
            None => Err(Stop::Pictures("no score".into())),
        }
    }

    /// libvmaf over the pictures `dec` sends: how many those were, and the log.
    fn compare(&mut self, s: &Source, dec: &[OsString], sample: Option<&str>, frames: u64, span: (f32, f32)) -> Result<(u64, PathBuf), Stop> {
        const LOG: &str = "score.json";
        let log = self.tmp.join(LOG);
        let _ = std::fs::remove_file(&log);
        let job = Pair {
            dec: dec.to_vec(),
            exe: self.tools.ffmpeg.clone(),
            enc: quality::score_args(sample, (s.info.width, s.info.height), s.fps, cores(), self.o.video.hardware(), LOG),
            frames,
            draw: None,
        };
        let sent = self.pairs(&[job], 1, span, &some_pictures)?;
        Ok((sent[0], log))
    }
}

fn cores() -> usize {
    std::thread::available_parallelism().map_or(1, |n| n.get())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_script_sample_starts_a_group_and_knows_its_number() {
        let (film, ntsc) = ((24000, 1001), (30000, 1001));
        // no change of rate; the range starts at source picture 240
        assert_eq!(sample_start(100.0, 240, (film, film), film), (2638, 2398));
        // groups of 4 source pictures: 243 + 480 = 723 starts at 720, 477 pictures into the range
        assert_eq!(sample_start(20.0, 243, (film, ntsc), ntsc), (720, 596));
        // one before the range is its first
        assert_eq!(sample_start(0.0, 243, (film, ntsc), ntsc), (240, 0));
    }
}
