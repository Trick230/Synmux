// One preview picture.
use super::*;
use super::burn::of_pictures;
use crate::filters::preview;

pub(super) use crate::filters::preview::{bgra_args, NO_PICTURE};

impl<'a> Runner<'a> {
    /// `Ok(Err(..))`: the picture before the filters failed, and the other one was stopped for that.
    fn preview(&mut self, req: &Request, kept: &Kept, before: &(dyn Fn(Before) + Sync)) -> R<Result<Shown, String>> {
        let path = a(&req.path);
        let v = &req.video;
        if v.dovi_profile == Some(5) {
            return Err(Fail::msg(DOVI_5));
        }
        if v.fps.is_none() {
            self.notes.push(FPS_ASSUMED.into());
        }
        let fps = v.fps.unwrap_or((25, 1));
        let rate = fps.0 as f64 / fps.1 as f64;
        if req.duration > 0.0 && req.frame >= preview::frames(req.duration, rate) {
            return Err(Fail::msg(preview::NO_PICTURE));
        }
        let engine = if req.filters.needs_engine() { Some(self.load_engine(&req.filters)?) } else { None };
        let seen = filter::decoded(v, &req.filters);
        let source = Source { path: &path, index: req.index, info: &seen, ten_bit: req.ten_bit || self.tones(v), fps, range: None, delay: 0.0 };
        let planned = |r: &mut Runner| -> R<(Option<filter::Plan>, Option<Option<[u32; 4]>>)> {
            let mut crop = req.crop;
            let Some(e) = &engine else { return Ok((None, crop)) };
            let mut found = None;
            if req.filters.crop == Crop::Auto {
                if crop.is_none() {
                    if req.duration > 0.0 {
                        crop = Some(r.detect_crop(&source, req.duration)?);
                    } else {
                        r.notes.push("Automatic crop skipped: the length is unknown".into());
                    }
                }
                found = crop.flatten();
            }
            Ok((Some(r.plan(e, v, fps, &req.filters, found, source.ten_bit, Some(kept))?), crop))
        };
        let ratio_of = |p: &filter::Plan| filter::reduced(p.fps.0 as u64 * fps.1 as u64, p.fps.1 as u64 * fps.0 as u64);
        // only a script's rate waits for the crop to be found
        let mut ready = None;
        let ratio = match &engine {
            Some(_) if req.filters.script.is_some() => ready.insert(planned(self)?).0.as_ref().map_or((1, 1), ratio_of),
            Some(e) => filter::plan(v, fps, &req.filters, None, e.gpu, &[], None, &mut Vec::new()).map_or((1, 1), |p| ratio_of(&p)),
            None => (1, 1),
        };
        let matrix = preview::matrix(v);
        let turned = filter::turned(v, req.filters.rotate);
        let even = (turned.width & !1, turned.height & !1);
        let (first, count, offset) = preview::window(req.frame, ratio);

        let make_before = |r: &mut Runner| -> R<()> {
            if !req.before {
                return Ok(());
            }
            let info = VideoInfo { bwdif: false, ..turned.clone() };
            let untouched = Source { path: &path, index: req.index, info: &info, ten_bit: req.ten_bit, fps, range: None, delay: 0.0 };
            // from the same seek as "after": another one can land on another source picture (late or VFR video)
            let (count, at) = (req.frame - first + 1, req.frame - first);
            let dec = untouched.sample_args(chunk::seek_to(first, 0.0, rate), count);
            let picture = r.picture(dec, None, None, (at, matrix), "before.raw", even, count as f64 / rate)?;
            before(Before { picture, dar: turned.dar });
            Ok(())
        };
        let make_after = |r: &mut Runner| -> R<Shown> {
            let (plan, crop) = match ready {
                Some(p) => p,
                None => planned(r)?,
            };
            let out = plan.as_ref().map_or(&seen, |p| &p.info);
            r.find_tone_kept(out, req.ten_bit)?;
            // what the pipeline notes about a short window says nothing about the source
            let mut notes = r.notes.clone();
            let decoded = Source { info: plan.as_ref().map_or(&seen, |p| &p.decoded), ..source };
            let dec = decoded.sample_args(chunk::seek_to(first, 0.0, rate), count);
            let mut script = engine.as_ref().zip(plan.as_ref()).map(|(e, p)| Script { engine: e, args: p.args.clone(), rates: (fps, p.fps), start: 0 });
            if let Some(s) = script.as_mut().filter(|_| req.filters.script.is_some()) {
                s.args.push(format!("start={first}"));
                s.start = first;
            }
            let size = plan.as_ref().map_or(even, |p| (p.info.width, p.info.height));
            // the window's first picture as the encode numbers what comes out of the filters
            let from = (first * ratio.0 as u64).div_ceil(ratio.1 as u64);
            let said = r.notes.len();
            let mut subtitles = None;
            if req.burn.is_some() || r.tone.is_some() {
                let out = &r.toned(out);
                let out_fps = plan.as_ref().map_or(fps, |p| p.fps);
                let near = (from + offset) as f64 * out_fps.1 as f64 / out_fps.0 as f64;
                match r.subtitles(plan.as_ref(), v, out, near) {
                    Ok(true) => notes.extend_from_slice(&r.notes[said..]),
                    // no lines here: nothing to say
                    Ok(false) => {}
                    Err(Fail::Msg(why)) => notes.push(why),
                    Err(e) => return Err(e),
                }
                r.check()?;
                subtitles = Some((out.clone(), out_fps));
            }
            let draw = |r: &Runner, first: u64| subtitles.as_ref().and_then(|(out, fps)| r.drawing(first, *fps, out, req.ten_bit));
            let said = r.notes.len();
            let mut after = None;
            // on Linux a process with a model is not kept: it holds the lock that lets one run
            let locks = LINUX && !req.filters.models().is_empty();
            if let Some(s) = script.as_ref().filter(|_| req.filters.script.is_none() && r.host.is_none()) {
                let one = draw(r, from + offset);
                let made = kept.picture(r, &dec, s, (offset, matrix), one.as_deref(), size);
                if locks {
                    kept.end();
                }
                after = made?;
            }
            let after = match after {
                Some(p) => p,
                None => {
                    let dur = count as f64 / rate;
                    let mut drawn = None;
                    if let Some(all) = draw(r, from) {
                        match r.picture(dec.clone(), script.as_ref(), Some(&all), (offset, r.matrix(matrix)), "after.raw", size, dur) {
                            Ok(p) => drawn = Some(Ok(p)),
                            Err(Fail::Msg(why)) => drawn = Some(Err(why)),
                            Err(e) => return Err(e),
                        }
                    }
                    match drawn {
                        Some(Ok(p)) => p,
                        failed => {
                            // the picture is not lost with the subtitles
                            let p = r.picture(dec, script.as_ref(), None, (offset, matrix), "after.raw", size, dur)?;
                            if let Some(Err(why)) = failed {
                                notes.push(format!("{} not drawn: {why}", r.drawer().0));
                            }
                            p
                        }
                    }
                }
            };
            notes.extend(r.notes[said..].iter().filter(|n| n.starts_with("Font ") || n.contains(" not drawn: ")).cloned());
            // but not that the processor had to make this picture
            if r.processor && !notes.iter().any(|n| n == prepared::CARD_NOTE) {
                notes.push(prepared::CARD_NOTE.into());
            }
            Ok(Shown { after, kept: plan.as_ref().map_or([0; 4], |p| p.kept), crop, notes })
        };

        // a script as the source is read once at a time
        if self.host.is_some() {
            // nor does what it notes here say anything about the source
            let notes = self.notes.clone();
            make_before(self)?;
            self.notes = notes;
            return make_after(self).map(Ok);
        }
        let (tools, job, o, ctl, tmp) = (self.tools.clone(), self.job, self.o, self.ctl, self.tmp.clone());
        std::thread::scope(|s| {
            let other = s.spawn(move || {
                let mut report = |_: String, _: f32, _: Speed| {};
                let mut r = Runner { tools, job, chosen: &job.media.path, o, ctl, report: &mut report, tmp, notes: Vec::new(), stages: Stages::new(vec![1.0]), span: WHOLE, host: None, seen: Default::default(), trt: Vec::new(), processor: false, range: None, pictures: 0, unsure: false, holds: Vec::new(), key: None, burn: None, tone: None, card: None, shown: Vec::new(), early: 0.0, outside: 0.0 };
                match make_before(&mut r) {
                    // without it the other one is no use
                    Err(Fail::Msg(m) | Fail::Memory(m)) if !ctl.cancelled() => {
                        ctl.cancel();
                        Some(m)
                    }
                    _ => None,
                }
            });
            let after = make_after(self);
            match other.join() {
                Ok(None) => after.map(Ok),
                Ok(Some(m)) => Ok(Err(m)),
                Err(_) => Err(Fail::msg("Internal error")),
            }
        })
    }

    /// Gets the burned track's lines around `near` ready, as for the encode of `source` into `out`. False: there are
    /// none there.
    fn subtitles(&mut self, plan: Option<&filter::Plan>, source: &VideoInfo, out: &VideoInfo, near: f64) -> R<bool> {
        let job = self.job;
        let media = &job.media;
        let Some(i) = media.tracks.iter().position(|t| t.kind == Kind::Subtitle && t.keep && t.burn) else { return Ok(false) };
        let t = &media.tracks[i];
        if !encode::mp4_text_sub(&t.codec) && !of_pictures(&t.codec) && !self.mkv_webvtt(t) {
            return Err(Fail::msg(format!("Track {} cannot be burned in: {} subtitles are not supported", i + 1, t.codec)));
        }
        self.burn = self.prepare_burn(i, Some(near))?;
        self.finish_burn(plan, source, out).map_err(|e| match e {
            Fail::Msg(why) => Fail::msg(format!("Track {} cannot be burned in: {why}", i + 1)),
            e => e,
        })?;
        Ok(self.burn.is_some())
    }

    /// Picture `offset` of what comes out of the pipeline, in BGRA; `draw`: the drawing step's arguments.
    fn picture(
        &mut self,
        dec: Vec<OsString>,
        script: Option<&Script>,
        draw: Option<&[OsString]>,
        (offset, matrix): (u64, u8),
        out: &str,
        size: (u32, u32),
        dur: f64,
    ) -> R<Picture> {
        let ff = self.tools.ffmpeg.clone();
        if let Err(e) = self.pipeline((&ff, dec), script, draw, (&ff, preview::bgra_args(offset, matrix, out)), out, dur, None, &mut false) {
            return Err(match e {
                // the position lies past the last picture: nothing was selected
                Fail::Msg(m) if m.ends_with(" wrote nothing") || m.ends_with("no picture arrived") => Fail::msg(preview::NO_PICTURE),
                e => e,
            });
        }
        self.written(out, size)
    }

    pub(super) fn written(&self, out: &str, (width, height): (u32, u32)) -> R<Picture> {
        let none = || Fail::msg(preview::NO_PICTURE);
        let bgra = std::fs::read(self.tmp.join(out)).map_err(|_| none())?;
        if bgra.len() as u64 != width as u64 * height as u64 * 4 {
            return Err(none());
        }
        Ok(Picture { width, height, bgra })
    }
}

/// One picture of a source before and after the filters, on the calling thread; the first one goes to `before` as
/// soon as it is there. Writes nothing next to the source. `ctl` serves one call: a failure may use it to stop the rest.
pub fn preview(tools: &Tools, req: &Request, kept: &Kept, before: &(dyn Fn(Before) + Sync), ctl: &Control) -> Result<Shown, preview::Error> {
    let res = preview_inner(tools, req, kept, before, ctl);
    if matches!(res, Err(Fail::Memory(_))) {
        forget_fitted();
    }
    match res {
        Ok(Err(m)) => Err(preview::Error::Failed(m)),
        _ if ctl.cancelled() => Err(preview::Error::Cancelled),
        Ok(Ok(shown)) => Ok(shown),
        Err(Fail::Cancelled) => Err(preview::Error::Cancelled),
        Err(Fail::Msg(m) | Fail::Memory(m)) => Err(preview::Error::Failed(m)),
    }
}

fn preview_inner(tools: &Tools, req: &Request, kept: &Kept, before: &(dyn Fn(Before) + Sync), ctl: &Control) -> R<Result<Shown, String>> {
    if !req.path.is_file() {
        return Err(Fail::msg("Source file not found"));
    }
    let tools = tools.absolute();
    if !tools.ffmpeg.exists() {
        return Err(Fail::msg("ffmpeg not found"));
    }
    let script = files::script_format(&req.path).is_some();
    if script && !script::as_listed(&req.path) {
        return Err(Fail::msg(script::CHANGED));
    }
    let tmp = make_tmp(&std::env::temp_dir()).map_err(|e| Fail::msg(format!("Cannot make a temporary folder: {e}")))?;
    let host = match script.then(|| Host::open(&tools, &req.path, Some(&tmp))).transpose() {
        Ok(h) => h,
        Err(e) => {
            remove_tmp(&tmp);
            return Err(Fail::Msg(e));
        }
    };
    // the runner wants a job and options; the preview reads the media of subtitles that are burned in, and the
    // filters for where they go (rotation, script)
    let media = req.burn.clone().unwrap_or_else(|| Media { path: req.path.clone(), matroska: false, duration: req.duration, start: 0.0, tracks: Vec::new(), attachments: 0, chapters: 0 });
    let job = Job { media, keep_chapters: false, keep_attachments: false, trim: None, edits: crate::media::model::Edits { attach: req.fonts.clone(), ..Default::default() } };
    let mut o = Options::default();
    o.filters = req.filters.clone();
    let mut report = |_: String, _: f32, _: Speed| {};
    let mut r = Runner { tools, job: &job, chosen: &job.media.path, o: &o, ctl, report: &mut report, tmp: tmp.clone(), notes: Vec::new(), stages: Stages::new(vec![1.0]), span: WHOLE, host, seen: Default::default(), trt: Vec::new(), processor: false, range: None, pictures: 0, unsure: false, holds: Vec::new(), key: None, burn: None, tone: None, card: None, shown: Vec::new(), early: 0.0, outside: 0.0 };
    let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| r.preview(req, kept, before)));
    remove_tmp(&tmp);
    res.unwrap_or_else(|_| Err(Fail::msg("Internal error")))
}

/// A still picture of any format ffmpeg reads, to match the colours of.
pub fn reference(tools: &Tools, path: &Path) -> Result<Picture, String> {
    let unread = || format!("Cannot read {}", path.file_name().unwrap_or_default().to_string_lossy());
    // through stdin, as a % in a picture's name would stand for numbers; fd: can seek in it, which TIFF needs
    let file = std::fs::File::open(path).map_err(|_| unread())?;
    let args = ["-hide_banner", "-loglevel", "error", "-i", "fd:", "-frames:v", "1", "-pix_fmt", "rgb24", "-c:v", "ppm", "-f", "image2pipe", "pipe:1"];
    let out = crate::tools::command(&tools.ffmpeg).args(args).stdin(file).output().map_err(|e| format!("Cannot run ffmpeg: {e}"))?;
    from_ppm(&out.stdout).ok_or_else(unread)
}

fn from_ppm(data: &[u8]) -> Option<Picture> {
    // P6, the width, the height and 255, each with one white space after it
    let mut parts = data.splitn(5, |b| b.is_ascii_whitespace());
    let mut next = || std::str::from_utf8(parts.next()?).ok();
    let kind = next()?;
    let (width, height): (u32, u32) = (next()?.parse().ok()?, next()?.parse().ok()?);
    let depth = next()?;
    let rgb = parts.next()?;
    if kind != "P6" || depth != "255" || rgb.len() != width as usize * height as usize * 3 {
        return None;
    }
    Some(Picture { width, height, bgra: rgb.chunks_exact(3).flat_map(|p| [p[2], p[1], p[0], 255]).collect() })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_ppm_is_read() {
        // the pixels may hold white space
        let p = from_ppm(b"P6\n2 1\n255\n\x20\x0a\x01\x02\x03\x04").unwrap();
        assert_eq!((p.width, p.height, p.bgra), (2, 1, vec![1, 10, 32, 255, 4, 3, 2, 255]));
        assert!(from_ppm(b"P6\n2 1\n255\n123").is_none());
        assert!(from_ppm(b"").is_none());
    }
}
