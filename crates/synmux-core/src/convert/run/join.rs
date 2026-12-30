// Joining matching parts into one MKV without re-encoding: mkvmerge appends them, every seam is then checked, and
// only a result that passed gets its name.
use super::*;
use crate::batch::join::{self as rules, Ends};
use crate::batch::plan::file_name;

const LIST: &str = "frames.md5";
/// What ffmpeg says only because it sought into an open GOP.
const SEEK_NOISE: &str = "mmco: unref short failure";

/// Joins `parts`, probed files, in their order into `out`, or "name (2).mkv" ... when that is taken. Runs on the
/// calling thread; `report` as in `run_job`.
pub fn join(tools: &Tools, parts: &[Media], out: &Path, control: &Control, report: &mut dyn FnMut(String, f32, Speed)) -> State {
    let started = Instant::now();
    let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| join_inner(tools, parts, out, control, report)));
    match res {
        Ok(Ok(out)) => State::Done { output: out.output, seconds: started.elapsed().as_secs() as u32, note: out.note },
        Ok(Err(Fail::Cancelled)) => State::Cancelled,
        Ok(Err(Fail::Msg(m) | Fail::Memory(m))) => State::Failed { error: m },
        Err(_) => State::Failed { error: "Internal error".into() },
    }
}

/// Opened so that no one else can write it while it is joined.
fn hold(path: &Path) -> std::io::Result<std::fs::File> {
    #[cfg(windows)]
    return crate::batch::plan::open_unwritten(path);
    #[cfg(not(windows))]
    std::fs::File::open(path)
}

fn join_inner(tools: &Tools, parts: &[Media], out: &Path, ctl: &Control, report: &mut dyn FnMut(String, f32, Speed)) -> R<Outcome> {
    if parts.len() < 2 {
        return Err(Fail::msg("Joining needs at least 2 files"));
    }
    if ctl.cancelled() {
        return Err(Fail::Cancelled);
    }
    let tools = tools.absolute();
    if !tools.ffmpeg.exists() || !tools.mkvmerge.exists() || !tools.mkvextract.exists() {
        return Err(Fail::msg("ffmpeg or mkvtoolnix not found"));
    }
    let (mut held, mut bytes) = (Vec::new(), 0u64);
    for m in parts {
        let name = file_name(&m.path);
        let file = hold(&m.path).map_err(|e| Fail::msg(format!("{name} cannot be read, or is still being written: {e}")))?;
        bytes += file.metadata().map_err(|e| Fail::msg(format!("{name}: {e}")))?.len();
        held.push(file);
        if let Some(why) = rules::mismatch(&parts[0], m) {
            return Err(Fail::msg(format!("{name}: {why}")));
        }
    }
    let out = a(out);
    let dir = out.parent().map(Path::to_path_buf).unwrap_or_default();
    std::fs::create_dir_all(&dir).map_err(|e| Fail::msg(format!("Cannot create the output folder: {e}")))?;
    let need = bytes + bytes / 100;
    if let Some(free) = engine::free_space(&dir).filter(|&free| free < need) {
        return Err(Fail::msg(format!("Not enough free space: {} MB needed, {} MB free", need >> 20, free >> 20)));
    }
    let tmp = make_tmp(&dir).map_err(|e| Fail::msg(format!("Cannot make a temporary folder: {e}")))?;
    // the Runner's own times are the files' (start 0), its duration the whole result's
    let media = Media { duration: parts.iter().map(|m| m.duration).sum(), start: 0.0, ..parts[0].clone() };
    let job = Job { media, keep_chapters: true, keep_attachments: true, trim: None, edits: Default::default() };
    let o = Options::default();
    let mut r = Runner { tools, job: &job, chosen: &job.media.path, o: &o, ctl, report, tmp: tmp.clone(), notes: Vec::new(), stages: Stages::new(vec![1.0, 6.0, 3.0]), span: WHOLE, host: None, seen: Default::default(), trt: Vec::new(), processor: false, range: None, pictures: 0, unsure: false, holds: Vec::new(), key: None, burn: None, tone: None, card: None, shown: Vec::new(), early: 0.0, outside: 0.0 };
    let res = r.join_parts(parts).and_then(|result| {
        r.check()?;
        let placed = place(&result, &out).map_err(|e| Fail::msg(format!("Cannot write {}: {e}", out.display())))?;
        Ok(Outcome { output: placed, note: r.notes.join("; ") })
    });
    remove_tmp(&tmp);
    drop(held);
    res
}

/// What mkvmerge -J says of a file that probing does not keep.
#[derive(Default)]
struct Said {
    title: String,
    chapters: bool,
    /// codec_private_data and tag_number_of_frames by track id.
    tracks: Vec<(u32, String, Option<u64>)>,
    /// (id, name, size, MIME type)
    attachments: Vec<(u64, String, u64, String)>,
}

fn said(tools: &Tools, path: &Path) -> Option<Said> {
    let mut arg = os("=");
    arg.push(path);
    let c = probe::capture(&tools.mkvmerge, &["--ui-language".as_ref(), tools::ENGLISH.as_ref(), "-J".as_ref(), arg.as_os_str()]).ok()?;
    let v: serde_json::Value = serde_json::from_str(&c.stdout).ok()?;
    let text = |v: &serde_json::Value| v.as_str().unwrap_or("").to_string();
    let list = |key: &str| v[key].as_array().cloned().unwrap_or_default();
    Some(Said {
        title: text(&v["container"]["properties"]["title"]),
        chapters: !list("chapters").is_empty(),
        tracks: list("tracks")
            .iter()
            .map(|t| {
                let p = &t["properties"];
                let frames = p["tag_number_of_frames"].as_u64().or_else(|| p["tag_number_of_frames"].as_str()?.parse().ok());
                (t["id"].as_u64().unwrap_or(0) as u32, text(&p["codec_private_data"]), frames)
            })
            .collect(),
        attachments: list("attachments")
            .iter()
            .map(|x| (x["id"].as_u64().unwrap_or(0), text(&x["file_name"]), x["size"].as_u64().unwrap_or(0), text(&x["content_type"])))
            .collect(),
    })
}

/// One part as it is read before muxing. Times are the file's own.
struct Part {
    path: PathBuf,
    name: String,
    said: Said,
    /// The earliest timestamp of any track, and the first video track's first picture.
    earliest: f64,
    first: f64,
    /// How long before the first picture the sound starts.
    lead: f64,
    ends: Ends,
    /// A picture has no presentation time (AVI): its place in the result is not measured.
    untimed: bool,
}

fn video_tracks(media: &Media) -> impl Iterator<Item = &Track> {
    media.tracks.iter().filter(|t| t.kind == Kind::Video)
}

fn one_picture(t: &Track) -> f64 {
    t.video.as_ref().and_then(|v| v.fps).map_or(0.04, |f| f.1 as f64 / f.0 as f64)
}

impl Runner<'_> {
    /// The whole join in the temporary folder: the path of a result that passed every check.
    fn join_parts(&mut self, media: &[Media]) -> R<PathBuf> {
        self.begin("Reading");
        let mut parts = Vec::new();
        for m in media {
            parts.push(self.read_part(m)?);
            self.tick(parts.len() as f32 / media.len() as f32, 0.0);
        }
        self.same_styles(media, &parts)?;
        if media.iter().any(|m| rules::hdr_differs(&media[0], m)) {
            self.notes.push("The parts' HDR figures differ; the first part's are in the headers".into());
        }
        let chapters = self.part_chapters(&parts)?;
        let attached = self.attachments(media, &parts)?;

        // where each part's zero should land in the result
        let mut base = vec![if media[0].matroska { 0.0 } else { -parts[0].earliest }];
        let mut pulls = vec![0.0];
        for k in 1..parts.len() {
            let (prev, part) = (&parts[k - 1], &parts[k]);
            base.push(base[k - 1] + rules::seam(&prev.ends, part.lead) - part.first);
            pulls.push(rules::pull(&prev.ends, part.first, part.earliest, part.lead));
        }
        let mkv = self.tmp.join("out.mkv");
        let kept = self.notes.len();
        let mut again = false;
        let (made, base) = loop {
            self.notes.truncate(kept);
            if again {
                self.begin_hold("Adjusting sync");
            } else {
                self.begin("Muxing");
            }
            let own: Vec<(String, f64)> = chapters.iter().zip(&base).filter_map(|(c, &b)| Some((c.clone()?, b))).collect();
            let chapter_file = rules::merge_chapters(&own);
            self.append(media, &parts, &pulls, chapter_file.as_deref(), &attached)?;
            self.sort_warnings(media, &parts, kept)?;
            let made = probe::probe_any(&self.tools, &mkv).map_err(|e| Fail::msg(format!("The joined file cannot be read back: {e}")))?;
            if made.tracks.len() != media[0].tracks.len() {
                return Err(Fail::msg("The joined file lacks tracks"));
            }
            // where each part did land
            let video = video_tracks(&made).next().map(|t| t.index).ok_or_else(|| Fail::msg("The joined file has no video"))?;
            let (mut landed, mut off) = (Vec::new(), Vec::new());
            for k in 0..parts.len() {
                let want = k.checked_sub(1).map(|p| landed[p] + rules::seam(&parts[p].ends, parts[k].lead));
                let guess = want.map_or(base[0], |w| w - parts[k].first);
                let at = if parts[k].untimed { guess } else { self.landed(&media[k], &parts[k], &mkv, &made, video, guess)? };
                off.push(want.map_or(0.0, |w| at + parts[k].first - w));
                landed.push(at);
            }
            let wrong = off.iter().any(|d| d.abs() > 0.002);
            let moved = !own.is_empty() && (landed[0] - base[0]).abs() > 0.002;
            if !again && (wrong || moved) {
                base[0] = landed[0];
                for k in 1..parts.len() {
                    base[k] = base[k - 1] + rules::seam(&parts[k - 1].ends, parts[k].lead) - parts[k].first;
                    pulls[k] += off[k];
                }
                again = true;
                continue;
            }
            if let Some(k) = off.iter().position(|d| d.abs() > 0.002) {
                return Err(Fail::msg(format!("{} cannot be placed: it lands {:.0} ms from the join", parts[k].name, off[k] * 1000.0)));
            }
            break (made, landed);
        };

        self.begin("Checking");
        self.count_pictures(media, &parts, &made, &base)?;
        for k in 1..parts.len() {
            self.check_seam(&media[k], &parts[k], &mkv, &made, base[k])?;
            self.tick(k as f32 / (parts.len() - 1) as f32, 0.0);
        }
        Ok(mkv)
    }

    /// Reads where a part's tracks start and end, from its packets: a header may claim more than the file has.
    fn read_part(&mut self, m: &Media) -> R<Part> {
        let path = a(&m.path);
        let name = file_name(&m.path);
        let said = said(&self.tools, &path).ok_or_else(|| Fail::msg(format!("{name}: mkvmerge cannot read it")))?;
        let (mut earliest, mut first, mut sound, mut untimed) = (f64::INFINITY, None, f64::INFINITY, false);
        let (mut ends, mut last) = (Ends { picture: f64::NEG_INFINITY, sound: None, last: f64::NEG_INFINITY }, f64::NEG_INFINITY);
        let tail = Some(m.duration - 30.0).filter(|&t| t > 0.0);
        for t in &m.tracks {
            let head = self.listed(&path, t.index, None, &["-frames", "16"], None)?;
            earliest = head.iter().map(|p| p.time).fold(earliest, f64::min);
            if t.kind == Kind::Video && first.is_none() {
                first = head.iter().filter(|p| !p.discard).map(|p| p.time).reduce(f64::min);
                untimed = head.iter().any(|p| p.untimed);
            }
            if t.kind == Kind::Audio {
                sound = head.iter().map(|p| p.time).fold(sound, f64::min);
            }
            let packets = self.listed(&path, t.index, tail, &[], None)?;
            let one = if t.kind == Kind::Video { one_picture(t) } else { 0.0 };
            let end = packets.iter().map(|p| p.time + if p.duration > 0.0 { p.duration } else { one }).fold(f64::NEG_INFINITY, f64::max);
            last = last.max(end);
            match t.kind {
                Kind::Video => ends.picture = ends.picture.max(end),
                Kind::Audio if end.is_finite() && ends.sound.is_none_or(|s| end > s.0) => {
                    ends.sound = Some((end, packets.iter().map(|p| p.duration).fold(0.0, f64::max)));
                }
                _ => {}
            }
        }
        ends.last = last;
        let end = if m.matroska { last } else { last - m.start };
        let Some(first) = first.filter(|_| ends.picture.is_finite() && end + 1.0 >= m.duration) else {
            return Err(Fail::msg(format!("{name}: the file is incomplete")));
        };
        Ok(Part { path, name, said, earliest, first, lead: (first - sound).max(0.0), ends, untimed })
    }

    /// ASS and VobSub keep their styles and palette in the headers, of which the result has the first part's.
    fn same_styles(&self, media: &[Media], parts: &[Part]) -> R<()> {
        let private = |k: usize, t: &Track| parts[k].said.tracks.iter().find(|x| Some(x.0) == t.mkv_id).map_or("", |x| x.1.as_str());
        for (n, t) in media[0].tracks.iter().enumerate().filter(|(_, t)| matches!(t.codec.as_str(), "ass" | "ssa" | "dvd_subtitle")) {
            for k in 1..media.len() {
                let (one, other) = (private(0, t), private(k, &media[k].tracks[n]));
                if one.is_empty() || one != other {
                    return Err(Fail::msg(format!("{}: different subtitle styles", parts[k].name)));
                }
            }
        }
        Ok(())
    }

    /// Each part's chapters as mkvextract writes them.
    fn part_chapters(&mut self, parts: &[Part]) -> R<Vec<Option<String>>> {
        let mut all = Vec::new();
        for p in parts {
            if !p.said.chapters {
                all.push(None);
                continue;
            }
            // mkvextract reads Matroska only
            let mut from = p.path.clone();
            if from.extension().is_none_or(|e| !e.eq_ignore_ascii_case("mkv") && !e.eq_ignore_ascii_case("webm")) {
                let mut input = os("=");
                input.push(&from);
                let mut args: Vec<String> = ["--gui-mode", "--ui-language", tools::ENGLISH, "-o", "chapters.mkv", "-A", "-D", "-S", "--no-attachments", "--no-global-tags"].map(String::from).to_vec();
                args.push(input.to_string_lossy().into_owned());
                self.mkvmerge_opts(args)?;
                from = self.tmp.join("chapters.mkv");
            }
            let xml = self.extracted(&from, "chapters", "part.xml", "part.xml")?;
            let _ = std::fs::remove_file(self.tmp.join("part.xml"));
            all.push(Some(String::from_utf8_lossy(&xml).into_owned()));
        }
        Ok(all)
    }

    /// Each later part's attachment options: one that an earlier part has is left out, and one with its name and
    /// size but other content is attached under another name.
    fn attachments(&mut self, media: &[Media], parts: &[Part]) -> R<(Vec<String>, Vec<Vec<String>>)> {
        let mut added = Vec::new();
        let mut per_part = vec![Vec::new()];
        // (name, size, content)
        let mut seen: Vec<(String, u64, Vec<u8>)> = Vec::new();
        let mut names: Vec<String> = parts[0].said.attachments.iter().map(|x| x.1.clone()).collect();
        for (k, p) in parts.iter().enumerate().skip(1) {
            let mut out = Vec::new();
            for (id, name, size, mime) in &p.said.attachments {
                let same = |x: &(u64, String, u64, String)| x.1 == *name && x.2 == *size;
                let earlier: Vec<usize> = (0..k).filter(|&j| parts[j].said.attachments.iter().any(same)).collect();
                if earlier.is_empty() {
                    names.push(name.clone());
                    continue;
                }
                if !media[k].matroska || earlier.iter().any(|&j| !media[j].matroska) {
                    continue;
                }
                for &j in &earlier {
                    if !seen.iter().any(|s| s.0 == *name && s.1 == *size) {
                        for x in parts[j].said.attachments.iter().filter(|x| same(x)) {
                            let content = self.attachment(&parts[j].path, x.0)?;
                            seen.push((name.clone(), *size, content));
                        }
                    }
                }
                let content = self.attachment(&p.path, *id)?;
                out.push(id.to_string());
                if seen.iter().any(|s| s.0 == *name && s.1 == *size && s.2 == content) {
                    continue;
                }
                let new = (2..).map(|n| crate::media::files::with_counter(name, n)).find(|n| !names.contains(n)).unwrap_or_default();
                let file = format!("att{k}-{id}");
                std::fs::write(self.tmp.join(&file), &content).map_err(|e| Fail::msg(format!("Cannot write an attachment: {e}")))?;
                added.extend(["--attachment-name".to_string(), new.clone(), "--attachment-mime-type".into(), mime.clone(), "--attach-file".into(), file]);
                names.push(new);
                seen.push((name.clone(), *size, content));
            }
            per_part.push(if out.is_empty() { Vec::new() } else { vec!["--attachments".to_string(), format!("!{}", out.join(","))] });
        }
        Ok((added, per_part))
    }

    fn attachment(&mut self, file: &Path, id: u64) -> R<Vec<u8>> {
        let content = self.extracted(file, "attachments", &format!("{id}:attachment"), "attachment")?;
        let _ = std::fs::remove_file(self.tmp.join("attachment"));
        Ok(content)
    }

    /// mkvmerge's append into out.mkv.
    fn append(&mut self, media: &[Media], parts: &[Part], pulls: &[f64], chapters: Option<&str>, attached: &(Vec<String>, Vec<Vec<String>>)) -> R<()> {
        let id = |k: usize, n: usize| media[k].tracks[n].mkv_id.unwrap_or(0);
        let pairs: Vec<String> = (1..media.len()).flat_map(|k| (0..media[k].tracks.len()).map(move |n| format!("{k}:{}:{}:{}", id(k, n), k - 1, id(k - 1, n)))).collect();
        let mut args: Vec<String> = ["--gui-mode", "--ui-language", tools::ENGLISH, "-o", "out.mkv", "--title", &parts[0].said.title, "--append-mode", "file", "--append-to"].map(String::from).to_vec();
        args.push(pairs.join(","));
        if let Some(xml) = chapters {
            std::fs::write(self.tmp.join("chapters.xml"), xml).map_err(|e| Fail::msg(format!("Cannot write the chapters: {e}")))?;
            args.extend(["--chapters".into(), "chapters.xml".into()]);
        }
        args.extend_from_slice(&attached.0);
        for (k, p) in parts.iter().enumerate() {
            if k > 0 {
                args.extend(["+".into(), "--no-global-tags".into()]);
                let sync = -(pulls[k] * 1000.0).round() as i64;
                if sync != 0 {
                    for n in 0..media[k].tracks.len() {
                        args.extend(["--sync".into(), format!("{}:{sync}", id(k, n))]);
                    }
                }
                args.extend_from_slice(&attached.1[k]);
            }
            args.push("--no-chapters".into());
            // "=": no other file is read along with it (VOB and TS sequences)
            args.push(format!("={}", p.path.to_string_lossy()));
        }
        self.mkvmerge_opts(args)
    }

    /// A damaged source fails the join, and so do differing sound or subtitle headers. Differing video headers are
    /// left to the seam check, which decodes; Opus headers may differ harmlessly.
    fn sort_warnings(&mut self, media: &[Media], parts: &[Part], from: usize) -> R<()> {
        let warnings = self.notes.split_off(from);
        for w in warnings {
            // the file names in it are not mkvmerge's words
            let said = parts.iter().fold(w.clone(), |w, p| w.replace(p.path.to_string_lossy().as_ref(), "")).to_lowercase();
            if ["resync", "structur", "damaged"].iter().any(|k| said.contains(k)) {
                return Err(Fail::msg(w));
            }
            if !said.contains("codec's private data") {
                self.notes.push(w);
                continue;
            }
            // "The track number 1 from the file 'PART' can probably not ..."
            let tid = said.split("track number ").nth(1).and_then(|x| x.split_whitespace().next()?.parse::<u32>().ok());
            let own = parts.iter().zip(media).find(|(p, _)| tid.is_some_and(|tid| w.contains(&format!("number {tid} from the file '{}' can", p.path.to_string_lossy()))));
            let track = own.and_then(|(p, m)| Some((p, m.tracks.iter().find(|t| t.mkv_id == tid)?)));
            match track {
                Some((_, t)) if t.kind == Kind::Video || t.codec == "opus" => {}
                Some((p, t)) => {
                    let what = if t.kind == Kind::Audio { "sound" } else { "subtitle" };
                    return Err(Fail::msg(format!("{}: its {what} settings are not those of the files before it", p.name)));
                }
                None => return Err(Fail::msg(w)),
            }
        }
        Ok(())
    }

    /// Where the part's zero is in the result, from its first packets found there unchanged near `guess`.
    fn landed(&mut self, m: &Media, p: &Part, mkv: &Path, made: &Media, video: u32, guess: f64) -> R<f64> {
        let t = video_tracks(m).next().ok_or_else(|| Fail::msg("No video track"))?;
        let bsf = trim::bare(&t.codec);
        let here = self.listed(&p.path, t.index, None, &["-frames", "8"], bsf)?;
        let from = Some(guess + p.first - made.start - 1.0).filter(|&t| t > 0.0);
        let to = format!("{:.6}", guess + p.first + 2.0);
        let there = self.listed(mkv, video, from, &["-to", &to], bsf)?;
        let same = |w: &&[trim::Packet]| w.iter().zip(&here).all(|(a, b)| a.size == b.size && a.crc == b.crc);
        // the key picture's alone: the ones after it may be timed a little differently
        let offset = |w: &[trim::Packet]| w[0].time - here[0].time;
        let found = (!here.is_empty()).then(|| there.windows(here.len()).filter(same).map(offset).min_by(|a, b| (a - guess).abs().total_cmp(&(b - guess).abs())));
        found.flatten().ok_or_else(|| Fail::msg(format!("{}: its pictures are not found in the joined file", p.name)))
    }

    /// The result has as many pictures as the parts together; with pictures that have no times, its length too.
    fn count_pictures(&mut self, media: &[Media], parts: &[Part], made: &Media, base: &[f64]) -> R<()> {
        let mkv = self.tmp.join("out.mkv");
        let untimed = parts.iter().any(|p| p.untimed);
        for (n, t) in video_tracks(made).enumerate() {
            let mut sum = 0;
            for (k, p) in parts.iter().enumerate() {
                let own = video_tracks(&media[k]).nth(n).ok_or_else(|| Fail::msg("A video track is missing"))?;
                let count = self.count_packets(&p.path, own.index)?;
                // a header's figure may be stale
                let tag = p.said.tracks.iter().find(|x| Some(x.0) == own.mkv_id).and_then(|x| x.2);
                let tag = tag.or_else(|| *probe::counted_pictures(&self.tools, &p.path).get(own.index as usize)?);
                if let Some(tag) = tag.filter(|&tag| tag > count) {
                    self.notes.push(format!("{}: has {count} of the {tag} pictures its header says; it may be damaged or cut", p.name));
                }
                sum += count;
            }
            let got = self.count_packets(&mkv, t.index)?;
            if got != sum {
                return Err(Fail::msg(format!("Video incomplete: {got} of {sum} frames reached the file")));
            }
        }
        let k = parts.len() - 1;
        let end = base[k] + parts[k].ends.last;
        if untimed && (made.duration + made.start - end).abs() > 1.0 {
            return Err(Fail::msg(format!("The joined file is {:.1} s long instead of {end:.1} s", made.duration)));
        }
        Ok(())
    }

    /// The track's packets, counted as they are read.
    fn count_packets(&mut self, src: &Path, index: u32) -> R<u64> {
        let mut args: Vec<OsString> = ["-hide_banner", "-loglevel", "error", "-nostdin", "-y", "-i"].iter().map(|s| os(s)).collect();
        args.push(src.as_os_str().to_owned());
        args.extend([os("-map"), os(&format!("0:{index}")), os("-c"), os("copy"), os("-copyinkf"), os("-f"), os("framecrc"), os(LIST)]);
        let ff = self.tools.ffmpeg.clone();
        let p = self.run_tool("ffmpeg", &ff, &args, Flavor::Ffmpeg, 0.0)?;
        if !p.ok() {
            return Err(self.failed(&p));
        }
        let list = std::fs::File::open(self.tmp.join(LIST)).map_err(|e| Fail::msg(format!("Cannot count the pictures: {e}")))?;
        let lines = std::io::BufRead::lines(BufReader::new(list)).map_while(Result::ok);
        Ok(lines.filter(|l| !l.starts_with('#')).count() as u64)
    }

    /// The MD5 of up to `count` decoded pictures, with their times in the file, and what the decoder complained of.
    /// `seek`: seconds from the file's start, and whether to show all from the key picture there on.
    fn pictures_of(&mut self, src: &Path, index: u32, seek: Option<(f64, bool)>, count: u64) -> R<(Vec<trim::Packet>, Option<String>)> {
        let mut args: Vec<OsString> = ["-hide_banner", "-loglevel", "error", "-nostdin", "-y"].iter().map(|s| os(s)).collect();
        if let Some((at, from_key)) = seek {
            if from_key {
                args.push(os("-noaccurate_seek"));
            }
            args.extend([os("-ss"), os(&format!("{at:.6}"))]);
        }
        args.extend([os("-copyts"), os("-i"), src.as_os_str().to_owned(), os("-map"), os(&format!("0:{index}"))]);
        args.extend(["-an", "-sn", "-dn", "-fps_mode", "passthrough", "-enc_time_base", "demux", "-frames:v"].map(os));
        args.extend([os(&count.to_string()), os("-f"), os("framemd5"), os(LIST)]);
        let ff = self.tools.ffmpeg.clone();
        let p = self.run_tool("ffmpeg", &ff, &args, Flavor::Ffmpeg, 0.0)?;
        if !p.ok() {
            return Err(self.failed(&p));
        }
        let said = lock(&p.tail).iter().find(|l| !l.contains(SEEK_NOISE)).cloned();
        let list = self.tmp.join(LIST);
        let found = std::fs::File::open(&list).map(|f| trim::parse_packets(BufReader::new(f))).unwrap_or_default();
        let _ = std::fs::remove_file(&list);
        Ok((found, said))
    }

    /// Decodes the result across the seam before `part` and again from its middle, against the part decoded alone:
    /// every picture the part shows has to be there, the same, at its time. `base`: where the part's zero landed.
    fn check_seam(&mut self, m: &Media, p: &Part, mkv: &Path, made: &Media, base: f64) -> R<()> {
        let broken = |why: &str| Fail::msg(format!("{} cannot be joined: {why}", p.name));
        for (t, there) in video_tracks(m).zip(video_tracks(made)) {
            let one = one_picture(t);
            // a: from the last key picture before the seam to the part's second one
            let seam = base + p.first;
            let before = Some(seam - one - made.start).filter(|&s| s > 0.0);
            let key = self.listed(mkv, there.index, before, &["-frames", "1"], None)?.first().map_or(made.start, |k| k.time);
            let ten = (10.0 / one).ceil() as u64;
            let head = self.listed(&p.path, t.index, None, &["-frames", &ten.to_string()], None)?;
            let second = head.iter().filter(|k| k.key && !k.discard).map(|k| k.time).filter(|&k| k > p.first + one / 2.0).reduce(f64::min);
            let count = second.map_or(ten, |k| ((k - p.first) / one).round() as u64 + 1).clamp(48, ten.max(48));
            let (alone, part_said) = self.pictures_of(&p.path, t.index, None, count)?;
            let all = ((seam - key).max(0.0) / one).ceil() as u64 + count + 32;
            // the same seek as `listed`'s, to land on the same picture
            let (joined, said) = self.pictures_of(mkv, there.index, before.map(|b| (b, true)), all)?;
            if let Some(why) = said.or(part_said.filter(|_| m.matroska)) {
                return Err(broken(&format!("decoding at the join fails ({why})")));
            }
            // pictures without times: the part's first one says where its zero is
            let base = match alone.first().filter(|_| p.untimed) {
                Some(f) => {
                    let near = joined.iter().filter(|j| j.crc == f.crc).map(|j| j.time - f.time);
                    near.min_by(|a, b| (a - base).abs().total_cmp(&(b - base).abs())).unwrap_or(base)
                }
                None => base,
            };
            let missing = |part: &[trim::Packet], joined: &[trim::Packet]| {
                part.is_empty() || !part.iter().all(|a| joined.iter().any(|j| j.crc == a.crc && (j.time - a.time - base).abs() < one / 2.0))
            };
            if missing(&alone, &joined) {
                return Err(broken("the pictures after the join are not the file's own"));
            }
            // b: a fresh decoder at a key picture near the middle
            let middle = (p.first + p.ends.picture) / 2.0;
            let near = self.listed(&p.path, t.index, Some(middle - m.start), &["-frames", &ten.to_string()], None)?;
            // a TS is sought to any packet, not to a key picture
            let key = near.iter().find(|k| k.key && !k.discard).map(|k| k.time).or(second).unwrap_or(p.first);
            let early = (key - 3.0).max(p.first);
            let seek = Some((early - m.start, false)).filter(|_| early > p.first);
            let count = ((key - early) / one).ceil() as u64 + 24;
            let (mut alone, part_said) = self.pictures_of(&p.path, t.index, seek, count)?;
            alone.retain(|a| a.time >= key - one / 2.0);
            // ffmpeg counts from the first picture it can show, which may be past `early`
            alone.truncate(24);
            let at = base + alone.first().map_or(key, |a| a.time.max(key)) - made.start;
            // ffmpeg seeks 3/23 s before the time asked for when the result's pictures are reordered
            let lands = self.listed(mkv, there.index, Some(at + 0.003), &["-frames", "1"], None)?.first().map(|k| k.time - made.start);
            let lead = if lands.is_some_and(|l| l < at - one / 2.0) { 3.0 / 23.0 } else { 0.0 };
            let (joined, said) = self.pictures_of(mkv, there.index, Some((at + lead + 0.003, true)), 24 + 32)?;
            if let Some(why) = said.or(part_said.filter(|_| m.matroska)) {
                return Err(broken(&format!("decoding after the join fails ({why})")));
            }
            // a decoder starting inside an AVI's reordered pictures loses the first few, in the file alone too
            if let Some(start) = joined.first().filter(|_| p.untimed) {
                alone.retain(|a| a.time + base >= start.time - one / 2.0);
            }
            if (p.untimed && alone.len() < 12) || missing(&alone, &joined) {
                return Err(broken("the pictures after the join are not the file's own"));
            }
        }
        Ok(())
    }
}
