// What a run of synmux-cli is going to do, worked out before anything is read or made: the options,
// the sources with their extra files, and what is wrong enough to start nothing.
use std::ffi::OsStr;
use std::path::{Path, PathBuf};

use crate::batch::{profiles::Profiles, settings};
use crate::convert::run::Control;
use crate::media::model::{stem, Job, Media, Mode, Options};
use crate::media::{files, probe};
use crate::tools::Tools;

#[derive(Debug, Clone, PartialEq)]
pub struct Source {
    pub path: PathBuf,
    pub extras: Vec<PathBuf>,
}

#[derive(Debug, Default)]
pub struct Plan {
    pub sources: Vec<Source>,
    pub warnings: Vec<String>,
}

/// The profile's options on top of the defaults, or else those the window last saved; with them, what
/// they are called. Never the defaults alone.
pub fn options(profile: Option<&str>, settings_file: Option<&Path>, profiles_file: Option<&Path>) -> Result<(Options, String), String> {
    let Some(asked) = profile else {
        let text = settings::read_strict(settings_file.ok_or("there is no place for settings.txt")?)?;
        if !settings::has_video(&text) {
            return Err("settings.txt does not say what to encode with".into());
        }
        return Ok((settings::parse(&text), "last used options".into()));
    };
    let profiles = Profiles::load(profiles_file.ok_or("there is no place for profiles.txt")?)?;
    let Some((name, text)) = profiles.get(asked) else {
        let known = profiles.names();
        return Err(match known.is_empty() {
            true => format!("no profile \"{asked}\": none is saved"),
            false => format!("no profile \"{asked}\"; there are: {}", known.join(", ")),
        });
    };
    if !settings::has_video(text) {
        return Err(format!("the profile \"{name}\" does not say what to encode with"));
    }
    Ok((settings::apply_profile(text, &Options::default()), format!("profile \"{name}\"")))
}

/// The output folder: `--out`, made absolute, or else the saved one; "" is beside each source.
pub fn out_dir(out: Option<&OsStr>, saved: &str) -> Result<String, String> {
    let Some(out) = out else {
        let saved = saved.trim();
        if !saved.is_empty() && !Path::new(saved).is_absolute() {
            return Err(format!("the saved output folder is not a full path: {saved} (give --out)"));
        }
        if Path::new(saved).is_file() {
            return Err(format!("the saved output folder is a file: {saved}"));
        }
        return Ok(saved.to_string());
    };
    let text = out.to_str().ok_or("--out is not valid text")?;
    if text.trim().is_empty() || text.contains('"') {
        return Err(format!("--out is not a folder: \"{text}\""));
    }
    let full = std::path::absolute(text).map_err(|e| format!("--out: {e}"))?;
    if full.is_file() {
        return Err(format!("--out is a file: {}", full.display()));
    }
    full.into_os_string().into_string().map_err(|_| "--out is not valid text".into())
}

/// Whether two absolute paths are the same folder: by their text, else by what is there.
pub(crate) fn same_folder(a: &Path, b: &Path) -> Result<bool, String> {
    let plain = |p: &Path| PathBuf::from(p.to_string_lossy().trim_end_matches(['/', '\\']));
    if files::same_path(&plain(a), &plain(b)) {
        return Ok(true);
    }
    let real = |p: &Path| match p.canonicalize() {
        Ok(c) => Ok(Some(c)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(format!("cannot check the folder {}: {e}", p.display())),
    };
    Ok(matches!((real(a)?, real(b)?), (Some(a), Some(b)) if a == b))
}

fn known(p: &Path) -> bool {
    let ext = p.extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default();
    files::VIDEO_EXT.contains(&ext.as_str()) || files::EXTRA_EXT.contains(&ext.as_str()) || files::script_format(p).is_some()
}

/// The files in a folder. Unlike `files::expand`, what cannot be read is an error, not left out.
fn list(dir: &Path) -> Result<Vec<PathBuf>, String> {
    let failed = |e: std::io::Error| format!("cannot list {}: {e}", dir.display());
    let mut found = vec![];
    for entry in std::fs::read_dir(dir).map_err(failed)? {
        let path = entry.map_err(failed)?.path();
        if std::fs::metadata(&path).map_err(|e| format!("cannot read {}: {e}", path.display()))?.is_file() {
            found.push(path);
        }
    }
    Ok(found)
}

/// A folder argument without the quote left at its end: cmd turns "D:\x\" into D:\x".
pub fn unquoted(arg: &OsStr) -> &OsStr {
    let bytes = arg.as_encoded_bytes();
    // SAFETY: cut right before an ASCII character, which the encoding allows
    bytes.strip_suffix(b"\"").map_or(arg, |b| unsafe { OsStr::from_encoded_bytes_unchecked(b) })
}

/// The sources the arguments name, each with its extra files. `out`: the output folder, None: beside each.
pub fn sources<S: AsRef<OsStr>>(args: &[S], out: Option<&Path>) -> Result<Plan, String> {
    let mut videos: Vec<PathBuf> = vec![];
    let mut extras: Vec<(PathBuf, bool)> = vec![]; // true: named itself
    let mut scripts = 0;
    let mut warnings: Vec<String> = vec![];
    for arg in args {
        let arg = unquoted(arg.as_ref());
        let shown = arg.to_string_lossy();
        let path = std::path::absolute(arg).map_err(|e| format!("\"{shown}\": {e}"))?;
        let meta = std::fs::metadata(&path).map_err(|e| {
            if shown.contains(['*', '?']) {
                format!("{shown}: * and ? are not expanded, give the folder")
            } else if e.kind() == std::io::ErrorKind::NotFound {
                format!("{shown} does not exist")
            } else {
                format!("cannot read {shown}: {e}")
            }
        })?;
        let named = !meta.is_dir();
        let (v, e) = if !named {
            let (mut v, mut e) = (vec![], vec![]);
            scripts += files::add_folder(list(&path)?, &mut v, &mut e);
            if match out {
                Some(out) => same_folder(&path, out)?,
                None => true,
            } {
                return Err(format!("the results of the folder {shown} would go into it: give --out with another folder"));
            }
            (v, e)
        } else if known(&path) {
            let (v, e, _) = files::expand(&[path]);
            (v, e)
        } else {
            return Err(format!("{shown}: this type of file is not known"));
        };
        for v in v {
            match videos.iter().find(|x| files::same_path(x, &v)) {
                // a folder can tell names apart by their case
                Some(x) if !matches!((x.canonicalize(), v.canonicalize()), (Ok(a), Ok(b)) if a == b) => {
                    warnings.push(format!("{} is left out: its name reads as {}", v.display(), x.display()));
                }
                Some(_) => {}
                None => videos.push(v),
            }
        }
        for e in e {
            match extras.iter_mut().find(|x| files::same_path(&x.0, &e)) {
                Some(x) => x.1 |= named,
                None => extras.push((e, named)),
            }
        }
    }
    let mut plan = Plan { sources: videos.into_iter().map(|path| Source { path, extras: vec![] }).collect(), warnings };
    match scripts {
        0 => {}
        1 => plan.warnings.push("1 script in the folder left out: add it directly".into()),
        n => plan.warnings.push(format!("{n} scripts in the folder left out: add them directly")),
    }
    for (extra, named) in extras {
        match video_of(&plan.sources, &extra, named) {
            Ok(i) => plan.sources[i].extras.push(extra),
            Err(e) if named => return Err(e),
            Err(e) => plan.warnings.push(format!("{e}: left out")),
        }
    }
    Ok(plan)
}

/// The window's rule (the longest name that matches), but a video in the extra's own folder wins, and
/// no choice is made between equals.
pub(crate) fn video_of(sources: &[Source], extra: &Path, named: bool) -> Result<usize, String> {
    let beside = |i: &usize| sources[*i].path.parent().zip(extra.parent()).is_some_and(|(a, b)| files::same_path(a, b));
    let mut found: Vec<usize> = (0..sources.len()).filter(|&i| files::matches(&sources[i].path, extra)).collect();
    if found.iter().any(beside) {
        found.retain(beside);
    }
    let longest = found.iter().map(|&i| stem(&sources[i].path).len()).max();
    found.retain(|&i| Some(stem(&sources[i].path).len()) == longest);
    match found[..] {
        [i] => Ok(i),
        [] if named && sources.len() == 1 => Ok(0),
        [] => Err(format!("no video matches {}", extra.display())),
        _ => Err(format!("more than one video matches {}", extra.display())),
    }
}

/// Opens for reading and lets no one else write: fails when another program has the file open for writing.
#[cfg(windows)]
pub(crate) fn open_unwritten(path: &Path) -> std::io::Result<std::fs::File> {
    use std::os::windows::fs::OpenOptionsExt;
    use windows_sys::Win32::Storage::FileSystem::FILE_SHARE_READ;
    std::fs::OpenOptions::new().read(true).share_mode(FILE_SHARE_READ).open(path)
}

/// Whether another program has the file open for writing.
#[cfg(windows)]
fn being_written(path: &Path) -> bool {
    use windows_sys::Win32::Foundation::ERROR_SHARING_VIOLATION;
    open_unwritten(path).is_err_and(|e| e.raw_os_error() == Some(ERROR_SHARING_VIOLATION as i32))
}

#[cfg(not(windows))]
fn being_written(_: &Path) -> bool {
    false
}

pub fn file_name(p: &Path) -> String {
    p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
}

/// The source read as the window reads it when it is added, its extra files with it.
pub fn read(tools: &Tools, source: &Source, control: &Control) -> Result<Job, String> {
    let busy = |p: &Path| being_written(p).then(|| format!("{} is still being written", file_name(p)));
    if let Some(e) = busy(&source.path) {
        return Err(e);
    }
    let media = probe::probe_with(tools, &source.path, control)?;
    let mut job = Job { media, keep_chapters: true, keep_attachments: true, trim: None, edits: Default::default() };
    for path in &source.extras {
        if control.cancelled() {
            break;
        }
        if let Some(e) = busy(path) {
            return Err(e);
        }
        let lang = files::lang_of(&source.path, path);
        let mut track = probe::probe_external(tools, path, lang).map_err(|e| format!("{}: {e}", file_name(path)))?;
        track.file = Some(path.clone());
        track.keep = true;
        job.media.tracks.push(track);
    }
    Ok(job)
}

/// What `--skip-existing` cannot work with.
pub fn check_skip(sources: &[Source], o: &Options) -> Result<(), String> {
    if o.mode != Mode::Convert {
        return Err("--skip-existing is for converting only".into());
    }
    let out = o.out_dir.trim();
    let mut names: Vec<(String, &Path)> = vec![];
    for s in sources {
        let inside = match s.path.parent() {
            _ if out.is_empty() => true,
            Some(p) => same_folder(p, Path::new(out))?,
            None => false,
        };
        if inside {
            return Err(format!("--skip-existing: {} is in the output folder itself (give --out with another folder)", s.path.display()));
        }
        let name = files::result_name(&s.path, o.container).to_lowercase();
        if let Some((_, other)) = names.iter().find(|n| n.0 == name) {
            return Err(format!("--skip-existing: {} and {} give the same result name", other.display(), s.path.display()));
        }
        names.push((name, &s.path));
    }
    Ok(())
}

/// The result already there for a source, which `--skip-existing` leaves out.
pub fn existing(source: &Path, o: &Options) -> Option<PathBuf> {
    let there = Path::new(o.out_dir.trim()).join(files::result_name(source, o.container));
    there.is_file().then_some(there)
}

/// The job of a source before it is read, for the names of what it would give.
fn unread(path: &Path) -> crate::media::model::Job {
    let media = Media { path: path.to_path_buf(), matroska: false, duration: 0., start: 0., tracks: vec![], attachments: 0, chapters: 0 };
    crate::media::model::Job { media, keep_chapters: true, keep_attachments: true, trim: None, edits: Default::default() }
}

/// What a run would do, a line for each source, extra file and skip.
pub fn dry_run(sources: &[Source], o: &Options, skip: bool) -> Vec<String> {
    let mut lines = vec![];
    let mut taken: Vec<PathBuf> = vec![];
    for s in sources {
        if let Some(there) = skip.then(|| existing(&s.path, o)).flatten() {
            lines.push(format!("skip {}: {} is there", s.path.display(), there.display()));
            continue;
        }
        let job = unread(&s.path);
        let to = match o.mode {
            Mode::Extract => files::out_folder(&job, o),
            Mode::Convert => {
                let to = files::output_path(&job.media.path, o, &taken);
                taken.push(to.clone());
                to
            }
        };
        lines.push(format!("{} -> {}", s.path.display(), to.display()));
        lines.extend(s.extras.iter().map(|e| format!("  + {}", e.display())));
    }
    lines
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::media::model::{Container, VideoCodec};

    /// A folder of its own for one test, removed at its end.
    struct Dir(PathBuf);

    impl Dir {
        fn new(test: &str, files: &[&str]) -> Dir {
            let d = Dir(std::env::temp_dir().join(format!("synmux-plan-{}-{test}", std::process::id())));
            std::fs::create_dir_all(&d.0).unwrap();
            for f in files {
                let p = d.path(f);
                std::fs::create_dir_all(p.parent().unwrap()).unwrap();
                std::fs::write(p, "video=copy\n").unwrap();
            }
            d
        }

        fn path(&self, name: &str) -> PathBuf {
            name.split('/').fold(self.0.clone(), |p, n| p.join(n))
        }

        fn sources(&self, args: &[&str], out: &str) -> Result<Plan, String> {
            let args: Vec<PathBuf> = args.iter().map(|a| self.path(a)).collect();
            sources(&args, Some(&self.path(out)))
        }
    }

    impl Drop for Dir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn a_profile_goes_over_the_defaults_and_not_over_the_settings() {
        let d = Dir::new("options", &[]);
        let (s, p) = (d.path("settings.txt"), d.path("profiles.txt"));
        std::fs::write(&s, "mode=extract\nvideo=x265\nbitrate=256\nout_dir=D:\\x\n").unwrap();
        std::fs::write(&p, "[Small]\nvideo=x264\n[Bad]\nbitrate=96\n").unwrap();
        let (o, name) = options(Some("small"), Some(&s), Some(&p)).unwrap();
        assert_eq!(name, "profile \"Small\"");
        assert_eq!(o, Options { video: VideoCodec::X264, ..Options::default() });
        let (o, name) = options(None, Some(&s), Some(&p)).unwrap();
        assert_eq!((name.as_str(), o.video, o.mode, o.bitrate), ("last used options", VideoCodec::X265, Mode::Extract, 256));
        assert_eq!(options(Some("x"), Some(&s), Some(&p)), Err("no profile \"x\"; there are: Small, Bad".into()));
        assert!(options(Some("Bad"), Some(&s), Some(&p)).is_err());
        assert_eq!(options(Some("x"), Some(&s), Some(&d.path("none"))), Err("no profile \"x\": none is saved".into()));
        assert!(options(None, Some(&d.path("none")), Some(&p)).is_err());
        std::fs::write(&s, "bitrate=96\n").unwrap();
        assert!(options(None, Some(&s), Some(&p)).is_err());
    }

    #[test]
    fn the_output_folder() {
        let d = Dir::new("out", &["file"]);
        let out = |o: &str, saved: &str| out_dir(Some(OsStr::new(o)), saved);
        assert!(Path::new(&out("new", "x").unwrap()).is_absolute());
        for bad in ["", "  ", "a\"b"] {
            assert!(out(bad, "").is_err(), "{bad:?}");
        }
        assert!(out(d.path("file").to_str().unwrap(), "").is_err());
        assert_eq!(out_dir(None, "  "), Ok(String::new()));
        assert!(out_dir(None, "rel\\x").is_err());
    }

    #[test]
    fn extras_go_to_the_video_of_their_folder() {
        let d = Dir::new("extras", &["a/01.mkv", "a/01.srt", "b/01.mkv", "b/01.srt", "b/other.srt", "c/x.mkv", "c/stray.srt", "01.ass", "y.ass"]);
        let plan = d.sources(&["a", "b", "c"], "out").unwrap();
        let got: Vec<_> = plan.sources.iter().map(|s| (s.path.clone(), s.extras.clone())).collect();
        assert_eq!(
            got,
            [(d.path("a/01.mkv"), vec![d.path("a/01.srt")]), (d.path("b/01.mkv"), vec![d.path("b/01.srt")]), (d.path("c/x.mkv"), vec![])]
        );
        // one video and a stray file in its folder: not attached
        assert_eq!(plan.warnings.len(), 2);
        assert!(d.sources(&["c"], "out").unwrap().sources[0].extras.is_empty());
        // named, it goes to the only source
        assert_eq!(d.sources(&["c/x.mkv", "y.ass"], "out").unwrap().sources[0].extras, [d.path("y.ass")]);
        assert!(d.sources(&["a/01.mkv", "c/x.mkv", "y.ass"], "out").is_err());
        // two equal names and no video of its own folder
        assert!(d.sources(&["a", "b", "01.ass"], "out").is_err());
        assert!(d.sources(&["y.ass"], "out").is_err());
    }

    #[test]
    fn what_starts_nothing() {
        let d = Dir::new("wrong", &["a/1.mkv", "a/notes.txt", "a/s.vpy"]);
        assert!(d.sources(&["none.mkv"], "out").is_err_and(|e| e.ends_with("does not exist")));
        assert!(d.sources(&["a/*.mkv"], "out").is_err_and(|e| e.ends_with("give the folder")));
        assert!(d.sources(&["a/notes.txt"], "out").is_err());
        assert!(d.sources(&["a"], "a").is_err());
        assert!(sources(&[d.path("a")], None).is_err());
        assert_eq!(sources(&[d.path("a/1.mkv")], None).unwrap().sources.len(), 1);
        // the folder's script is left out, and said; the file is one source however it is named
        let again = if cfg!(windows) { "a/1.MKV\"" } else { "a/./1.mkv" };
        let plan = d.sources(&["a", "a/1.mkv", again], "out").unwrap();
        assert_eq!((plan.sources.len(), plan.warnings.len()), (1, 1));
        assert_eq!(d.sources(&["a/s.vpy"], "out").unwrap().sources.len(), 1);
    }

    #[test]
    fn what_is_skipped() {
        let d = Dir::new("skip", &["a/1.mkv", "a/2.mp4", "b/1.MP4", "out/2.mkv"]);
        let mut o = Options { video: VideoCodec::X264, out_dir: d.path("out").to_string_lossy().into_owned(), ..Options::default() };
        let sources = d.sources(&["a"], "out").unwrap().sources;
        assert_eq!(check_skip(&sources, &o), Ok(()));
        assert_eq!(existing(&sources[0].path, &o), None);
        assert_eq!(existing(&sources[1].path, &o), Some(d.path("out/2.mkv")));
        let lines = dry_run(&sources, &o, true);
        assert!(lines[0].ends_with("1.mkv") && lines[1].starts_with("skip "), "{lines:?}");
        assert!(dry_run(&sources, &o, false)[1].ends_with("2 (2).mkv"));
        o.container = Container::Mp4;
        assert_eq!(existing(&sources[1].path, &o), None);
        assert!(check_skip(&d.sources(&["a", "b"], "out").unwrap().sources, &o).is_err());
        o.mode = Mode::Extract;
        assert!(check_skip(&sources, &o).is_err());
        o.mode = Mode::Convert;
        o.out_dir = d.path("a").to_string_lossy().into_owned();
        assert!(check_skip(&sources, &o).is_err());
        o.out_dir = String::new();
        assert!(check_skip(&sources, &o).is_err());
    }
}
