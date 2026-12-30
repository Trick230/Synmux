// What the track editing adds to a job: outside chapters and added attachments.
use super::*;
use crate::convert::retime;
use crate::media::files::{same_path, with_counter};

/// Where the job keeps its copy of the `k`-th added file, under its own name, in its temporary folder.
pub(super) fn staged(k: usize, p: &Path) -> String {
    format!("attach/{k}/{}", called(p))
}

/// Said by the source's attachments and by the added ones alike.
pub(super) const NO_MP4_ATTACHMENTS: &str = "Attachments left out (MP4 cannot hold them)";

fn called(p: &Path) -> String {
    p.file_name().unwrap_or_default().to_string_lossy().into_owned()
}

fn mime(name: &str) -> &'static str {
    match name.rsplit_once('.').map(|x| x.1.to_ascii_lowercase()).as_deref() {
        Some("ttf") => "font/ttf",
        Some("otf") => "font/otf",
        Some("ttc") => "font/collection",
        Some("jpg" | "jpeg") => "image/jpeg",
        Some("png") => "image/png",
        Some("gif") => "image/gif",
        Some("webp") => "image/webp",
        Some("txt") => "text/plain",
        Some("xml") => "text/xml",
        Some("pdf") => "application/pdf",
        _ => "application/octet-stream",
    }
}

impl Runner<'_> {
    /// Holds the added files to being there and good before anything is encoded; the outside chapters file comes
    /// back as Matroska XML.
    pub(super) fn check_edits(&mut self, mp4: bool, kept: &[usize]) -> R<Option<String>> {
        let job = self.job;
        // copied in: what is attached and burned from is what was checked, whatever its folder's name
        for (k, p) in job.edits.attach.iter().enumerate() {
            let failed = |e: std::io::Error| Fail::msg(format!("{}: {e}", called(p)));
            let data = std::fs::read(a(p)).map_err(failed)?;
            if data.is_empty() {
                return Err(Fail::msg(format!("{}: the file is empty", called(p))));
            }
            let to = self.tmp.join(staged(k, p));
            std::fs::create_dir_all(to.parent().unwrap_or(&self.tmp)).map_err(failed)?;
            std::fs::write(to, data).map_err(failed)?;
        }
        if mp4 && !job.edits.attach.is_empty() && !self.notes.iter().any(|n| n == NO_MP4_ATTACHMENTS) {
            self.notes.push(NO_MP4_ATTACHMENTS.into());
        }
        // ffmpeg enables the first track of a kind where none is the default
        let turned_off = |kind| {
            let mut of = kept.iter().filter(|&&i| job.media.tracks[i].kind == kind);
            of.clone().any(|i| job.edits.was.get(i).is_some_and(|w| w.1)) && !of.any(|&i| job.media.tracks[i].default)
        };
        if mp4 && [Kind::Audio, Kind::Subtitle].into_iter().any(turned_off) {
            self.notes.push("MP4 makes the first track of a kind the default where none is".into());
        }
        let Some(file) = &job.edits.chapters else { return Ok(None) };
        let name = called(file);
        let failed = |e: Fail| match e {
            Fail::Msg(why) => Fail::msg(format!("{name}: {why}")),
            e => e,
        };
        let bytes = std::fs::read(a(file)).map_err(|e| Fail::msg(format!("{name}: {e}")))?;
        // before the first stage: the tools' own progress must not move the bar
        self.begin_hold("Analysing");
        // as in the join: mkvmerge reads whatever it takes, mkvextract writes it as XML
        std::fs::write(self.tmp.join("given.srt"), "1\r\n00:00:00,000 --> 00:00:01,000\r\n-\r\n").map_err(|e| Fail::msg(format!("Cannot write the chapters: {e}")))?;
        let mut args: Vec<String> = ["--gui-mode", "--ui-language", tools::ENGLISH, "-o", "given.mkv"].map(String::from).to_vec();
        if std::str::from_utf8(&bytes).is_ok() {
            args.extend(["--chapter-charset".into(), "UTF-8".into()]);
        }
        args.extend(["--chapters".into(), a(file).to_string_lossy().into_owned(), "given.srt".into()]);
        self.mkvmerge_opts(args).map_err(failed)?;
        // mkvextract writes no file when there are no chapters
        let _ = std::fs::remove_file(self.tmp.join("given.xml"));
        let made = self.tmp.join("given.mkv");
        self.mkvextract(&made, "chapters", &[os("given.xml")]).map_err(failed)?;
        let xml = std::fs::read(self.tmp.join("given.xml")).map_err(|_| Fail::msg(format!("{name}: it has no chapters")))?;
        Ok(Some(String::from_utf8_lossy(&xml).into_owned()))
    }

    /// The outside chapters as the mux takes them: cut as the video is, on the video's own times, or `late`
    /// seconds on where the output keeps the source's start.
    pub(super) fn outside_chapters(&mut self, xml: String, late: f64) -> R<Option<&'static str>> {
        const FILE: &str = "chapters.xml";
        let cut = match self.range {
            Some(r) => retime::chapters(&xml, r.start - self.outside, if r.to_end { f64::INFINITY } else { r.end - self.outside }),
            None if late > 0.0 => retime::chapters(&xml, -late, f64::INFINITY),
            None => Some(xml),
        };
        let Some(cut) = cut else {
            self.notes.push("Chapters left out: none falls in the trimmed part".into());
            return Ok(None);
        };
        std::fs::write(self.tmp.join(FILE), cut).map_err(|e| Fail::msg(format!("Cannot write the chapters: {e}")))?;
        Ok(Some(FILE))
    }

    /// mkvmerge's options for the added attachments, one of each name; `taken`: the names the source's have.
    pub(super) fn added_attachments(&mut self, taken: &[&str]) -> Vec<String> {
        let job = self.job;
        let mut names: Vec<String> = taken.iter().map(|n| n.to_lowercase()).collect();
        let mut args = Vec::new();
        for (k, p) in job.edits.attach.iter().enumerate() {
            // the same file added twice goes in once
            if job.edits.attach[..k].iter().any(|x| same_path(x, p)) {
                continue;
            }
            let own = called(p);
            let mut name = own.clone();
            let mut n = 2;
            while names.contains(&name.to_lowercase()) {
                name = with_counter(&own, n);
                n += 1;
            }
            if name != own {
                self.notes.push(format!("Attachment {own} added as {name}: that name is taken"));
            }
            names.push(name.to_lowercase());
            args.extend(["--attachment-name".into(), name, "--attachment-mime-type".into(), mime(&own).into()]);
            args.extend(["--attach-file".into(), staged(k, p)]);
        }
        args
    }
}
