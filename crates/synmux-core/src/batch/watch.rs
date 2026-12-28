// The watch folder: which of a folder's videos are ready to be converted, worked out from one listing
// after another. Nothing here moves, changes or deletes a source. No GUI code.
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};

use crate::batch::plan::{self, file_name, Source};
use crate::media::files;
use crate::media::model::{Container, Mode, Options, State};

/// A file is ready after LISTINGS listings with the same size and time, over STABLE at least.
const LISTINGS: u32 = 3;
const STABLE: Duration = Duration::from_secs(10);
/// A wait longer than this between two listings (a sleep) starts the count again.
const GAP: Duration = Duration::from_secs(15);

type Mark = (u64, Option<SystemTime>); // size, time

#[derive(Debug, Clone)]
pub struct Found {
    pub path: PathBuf,
    pub size: u64,
    pub modified: Option<SystemTime>,
}

#[derive(Debug, Clone, Default)]
pub struct Listing {
    pub files: Vec<Found>,
    /// The names of the files in the output folder.
    pub out: Vec<String>,
}

/// The video and then its extra files (an .idx with its .sub), as they were when found ready.
#[derive(Debug, Clone, PartialEq)]
struct Stamp(Vec<(PathBuf, Mark)>);

#[derive(Debug, Clone)]
pub struct Ready {
    pub source: Source,
    stamp: Stamp,
}

impl Ready {
    /// Every file as it was, and none being written.
    pub fn unchanged(&self) -> bool {
        self.stamp.0.iter().all(|(p, mark)| std::fs::metadata(p).is_ok_and(|m| (m.len(), m.modified().ok()) == *mark) && free(p))
    }

    /// Whether a file is seen to differ; one that cannot be read is not known to.
    pub fn changed(&self) -> bool {
        self.stamp.0.iter().any(|(p, mark)| std::fs::metadata(p).is_ok_and(|m| (m.len(), m.modified().ok()) != *mark))
    }
}

/// How a source that was given ended; one that was done needs nothing said.
pub enum End {
    /// Given again only once its files have changed.
    Failed,
    /// Not converted: given again.
    Again,
}

/// How a watched source's run ended: the state it keeps and what the watch is told. `Again`: it was not
/// done.
pub fn settle(state: State, changed: impl FnOnce() -> bool, readable: impl FnOnce() -> bool) -> (State, Option<End>) {
    match state {
        State::Failed { .. } => {
            let how = if readable() { End::Failed } else { End::Again };
            (state, Some(how))
        }
        State::Done { ref output, .. } if changed() => {
            let name = output.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            (State::Failed { error: format!("changed while converting, check {name}") }, Some(End::Failed))
        }
        _ => (state, None),
    }
}

#[derive(Debug, Default)]
pub struct Step {
    /// In natural order.
    pub ready: Vec<Ready>,
    /// Videos that are not ready yet.
    pub copying: usize,
    pub unreadable: Option<String>,
    pub notes: Vec<String>,
    /// Videos that had their result when the watch first looked.
    pub already_done: usize,
}

struct Seen {
    mark: Mark,
    since: Instant,
    listings: u32,
}

enum Given {
    Out,
    Failed(Stamp),
    Back,
}

pub struct Watch {
    dir: PathBuf,
    out: PathBuf,
    container: Container,
    seen: HashMap<PathBuf, Seen>,
    last: Option<Instant>,
    started: bool,
    already_done: usize,
    given: HashMap<PathBuf, Given>,
    claimed: HashMap<String, PathBuf>, // result name in lower case, the video it is for
    left: HashMap<PathBuf, Mark>,      // left out while the video stays like this
    noted: HashSet<PathBuf>,
}

/// Only a successful open means that no one is writing; off Windows there is no such test.
#[cfg(windows)]
pub fn free(path: &Path) -> bool {
    plan::open_unwritten(path).is_ok()
}

#[cfg(not(windows))]
pub fn free(_: &Path) -> bool {
    true
}

/// The files in a folder with what they are; one that cannot be read is left out.
fn entries(dir: &Path) -> Result<Vec<(PathBuf, std::fs::Metadata)>, String> {
    let failed = |e: std::io::Error| format!("cannot list {}: {e}", dir.display());
    let mut found = vec![];
    for entry in std::fs::read_dir(dir).map_err(failed)? {
        let path = entry.map_err(failed)?.path();
        // not the entry's own metadata: on Windows it can be old while a file is written
        if let Some(meta) = std::fs::metadata(&path).ok().filter(|m| m.is_file()) {
            found.push((path, meta));
        }
    }
    Ok(found)
}

pub fn list(dir: &Path, out: &Path) -> Result<Listing, String> {
    let files = entries(dir)?.into_iter().map(|(path, m)| Found { path, size: m.len(), modified: m.modified().ok() }).collect();
    let out = names(out)?;
    Ok(Listing { files, out })
}

/// The names of a folder's files and links, without a look at each one.
fn names(dir: &Path) -> Result<Vec<String>, String> {
    let failed = |e: std::io::Error| format!("cannot list {}: {e}", dir.display());
    let mut found = vec![];
    for entry in std::fs::read_dir(dir).map_err(failed)? {
        let entry = entry.map_err(failed)?;
        if entry.file_type().is_ok_and(|t| t.is_file() || t.is_symlink()) {
            found.push(entry.file_name().to_string_lossy().into_owned());
        }
    }
    Ok(found)
}

impl Watch {
    /// Makes the output folder. An error: nothing to watch.
    pub fn new(dir: &Path, o: &Options) -> Result<Watch, String> {
        if o.mode != Mode::Convert {
            return Err("watching a folder is for converting only".into());
        }
        if o.out_dir.trim().is_empty() {
            return Err("watching a folder needs an output folder".into());
        }
        let full = |p: &Path| std::path::absolute(p).map_err(|e| format!("{}: {e}", p.display()));
        let (dir, out) = (full(dir)?, full(Path::new(o.out_dir.trim()))?);
        std::fs::read_dir(&dir).map_err(|e| format!("cannot list {}: {e}", dir.display()))?;
        std::fs::create_dir_all(&out).map_err(|e| format!("cannot make the output folder: {e}"))?;
        if plan::same_folder(&dir, &out)? {
            return Err("the output folder is the watched folder itself".into());
        }
        Ok(Watch::at(dir, out, o.container))
    }

    fn at(dir: PathBuf, out: PathBuf, container: Container) -> Watch {
        Watch {
            dir,
            out,
            container,
            seen: HashMap::new(),
            last: None,
            started: false,
            already_done: 0,
            given: HashMap::new(),
            claimed: HashMap::new(),
            left: HashMap::new(),
            noted: HashSet::new(),
        }
    }

    /// The watched folder and the output folder, both absolute: what `list` takes.
    pub fn folders(&self) -> (&Path, &Path) {
        (&self.dir, &self.out)
    }

    /// Whether a result written in `folder` would be taken by this watch.
    pub fn takes_from(&self, folder: &Path) -> bool {
        std::path::absolute(folder).is_ok_and(|f| plan::same_folder(&self.dir, &f).unwrap_or(false))
    }

    /// Whether both folders can be listed now.
    pub fn readable(&self) -> bool {
        std::fs::read_dir(&self.dir).is_ok() && std::fs::read_dir(&self.out).is_ok()
    }

    fn stable(&self, path: &Path, now: Instant) -> bool {
        let s = &self.seen[path];
        s.mark.0 > 0 && s.listings >= LISTINGS && now.duration_since(s.since) >= STABLE
    }

    /// Takes in a listing begun at `began` and made at `now`; `free`: the writing test, asked only of files
    /// that stopped changing.
    pub fn step(&mut self, l: Result<Listing, String>, began: Instant, now: Instant, free: &dyn Fn(&Path) -> bool) -> Step {
        let clock = Instant::now();
        let mut step = Step { already_done: self.already_done, ..Step::default() };
        let l = match l {
            Ok(l) => l,
            Err(e) => {
                self.seen.clear();
                step.unreadable = Some(e);
                return step;
            }
        };
        if self.last.is_some_and(|t| began.saturating_duration_since(t) > GAP) {
            self.seen.clear();
        }
        let mut seen = HashMap::new();
        for f in &l.files {
            let mark = (f.size, f.modified);
            let s = match self.seen.get(&f.path) {
                Some(s) if s.mark == mark => Seen { mark, since: s.since, listings: s.listings.saturating_add(1) },
                _ => Seen { mark, since: now, listings: 1 },
            };
            seen.insert(f.path.clone(), s);
        }
        self.seen = seen;
        let (mut videos, mut extras) = (vec![], vec![]);
        files::add_folder(l.files.into_iter().map(|f| f.path).collect(), &mut videos, &mut extras);
        let there: HashSet<String> = l.out.iter().map(|n| n.to_lowercase()).collect();
        let videos: Vec<(PathBuf, String)> = videos
            .into_iter()
            .map(|v| {
                let name = files::result_name(&v, self.container).to_lowercase();
                (v, name)
            })
            .collect();
        // a claim goes with its video, unless that was given or has its result
        let (seen, given) = (&self.seen, &self.given);
        self.claimed.retain(|name, v| seen.contains_key(v) || matches!(given.get(v), Some(Given::Out)) || there.contains(name));
        if !self.started {
            self.started = true;
            for (v, name) in videos.iter().filter(|v| there.contains(&v.1)) {
                self.already_done += 1;
                self.left.insert(v.clone(), self.seen[v].mark);
                self.claimed.entry(name.clone()).or_insert_with(|| v.clone());
            }
            step.already_done = self.already_done;
        }
        for (v, name) in &videos {
            let mark = self.seen[v].mark;
            let given = self.given.get(v);
            if matches!(given, Some(Given::Out)) || self.left.get(v) == Some(&mark) {
                continue;
            }
            // one given before has passed this, and its result's name is its own
            if given.is_none() {
                let done = there.contains(name);
                let why = match self.claimed.get(name) {
                    Some(other) if other != v => Some(format!("{} gives the same result name", file_name(other))),
                    _ => done.then(|| format!("{} is there", files::result_name(v, self.container))),
                };
                if let Some(why) = why {
                    // held by a claim alone, and said so: it goes on once the claim goes
                    if !done && self.noted.contains(v) {
                        continue;
                    }
                    if !self.stable(v, now) {
                        step.copying += 1;
                        continue;
                    }
                    if done {
                        self.claimed.entry(name.clone()).or_insert_with(|| v.clone());
                        self.left.insert(v.clone(), mark);
                    }
                    if self.noted.insert(v.clone()) {
                        step.notes.push(format!("{} is left out: {why}", file_name(v)));
                    }
                    continue;
                }
            }
            // every video that can still have a result, ready or not
            let rivals: Vec<Source> = videos
                .iter()
                .filter(|(x, n)| x == v || (n != name && self.claimed.get(n).map_or(true, |owner| owner == x)))
                .map(|(x, _)| Source { path: x.clone(), extras: vec![] })
                .collect();
            let mine: Vec<PathBuf> = extras
                .iter()
                .filter(|e| files::matches(v, e) && plan::video_of(&rivals, e, false).is_ok_and(|i| rivals[i].path == *v))
                .cloned()
                .collect();
            let mut all = vec![v.clone()];
            for e in &mine {
                all.push(e.clone());
                if e.extension().is_some_and(|x| x.eq_ignore_ascii_case("idx")) {
                    let sub = e.with_extension("sub");
                    all.extend(self.seen.keys().find(|p| files::same_path(p, &sub)).cloned());
                }
            }
            let stamp = Stamp(all.iter().map(|p| (p.clone(), self.seen[p].mark)).collect());
            if matches!(given, Some(Given::Failed(old)) if *old == stamp) {
                continue;
            }
            if !all.iter().all(|p| self.stable(p, now)) || !all.iter().all(|p| free(p)) {
                step.copying += 1;
                continue;
            }
            self.claimed.insert(name.clone(), v.clone());
            self.given.insert(v.clone(), Given::Out);
            step.ready.push(Ready { source: Source { path: v.clone(), extras: mine }, stamp });
        }
        // the writing tests can be slow too
        self.last = Some(now + clock.elapsed());
        step
    }

    pub fn ended(&mut self, r: &Ready, how: End) {
        let given = match how {
            End::Failed => Given::Failed(r.stamp.clone()),
            End::Again => Given::Back,
        };
        self.given.insert(r.source.path.clone(), given);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A watch of made-up listings, one every 5 s: (name, size) with the time following the size.
    struct Fake {
        watch: Watch,
        now: Instant,
    }

    impl Fake {
        fn new() -> Fake {
            Fake { watch: Watch::at("in".into(), "out".into(), Container::Mkv), now: Instant::now() }
        }

        fn after(&mut self, seconds: u64, files: &[(&str, u64)], out: &[&str], free: &dyn Fn(&Path) -> bool) -> Step {
            self.now += Duration::from_secs(seconds);
            let files = files.iter().map(|&(n, size)| Found { path: path(n), size, modified: None }).collect();
            let out = out.iter().map(|n| n.to_string()).collect();
            self.watch.step(Ok(Listing { files, out }), self.now, self.now, free)
        }

        fn step(&mut self, files: &[(&str, u64)], out: &[&str]) -> Step {
            self.after(5, files, out, &|_| true)
        }

        /// The third of three equal listings.
        fn settle(&mut self, files: &[(&str, u64)], out: &[&str]) -> Step {
            self.step(files, out);
            self.step(files, out);
            self.step(files, out)
        }
    }

    fn path(name: &str) -> PathBuf {
        Path::new("in").join(name)
    }

    fn names(step: &Step) -> Vec<String> {
        step.ready.iter().map(|r| file_name(&r.source.path)).collect()
    }

    fn extras(r: &Ready) -> Vec<String> {
        r.source.extras.iter().map(|e| file_name(e)).collect()
    }

    #[test]
    fn a_file_is_ready_on_the_third_stable_listing() {
        let mut f = Fake::new();
        for size in 1..6 {
            let s = f.step(&[("a.mkv", size)], &[]);
            assert_eq!((s.ready.len(), s.copying), (0, 1));
        }
        assert!(f.step(&[("a.mkv", 5)], &[]).ready.is_empty());
        let s = f.step(&[("a.mkv", 5)], &[]);
        assert_eq!((names(&s), s.copying), (vec!["a.mkv".to_string()], 0));
        // three listings close together are not 10 s
        let mut f = Fake::new();
        for _ in 0..4 {
            assert!(f.after(1, &[("a.mkv", 5)], &[], &|_| true).ready.is_empty());
        }
        // held open, and size 0
        let mut f = Fake::new();
        f.settle(&[("z.mkv", 0)], &[]);
        assert!(f.step(&[("z.mkv", 0)], &[]).ready.is_empty());
        let mut f = Fake::new();
        f.settle(&[], &[]);
        for _ in 0..4 {
            let s = f.after(5, &[("a.mkv", 5)], &[], &|_| false);
            assert_eq!((s.ready.len(), s.copying), (0, 1));
        }
        assert_eq!(f.step(&[("a.mkv", 5)], &[]).ready.len(), 1);
    }

    #[test]
    fn a_gap_or_an_unreadable_listing_restarts_the_count() {
        let a = &[("a.mkv", 5)];
        let mut f = Fake::new();
        f.step(a, &[]);
        f.step(a, &[]);
        assert!(f.after(16, a, &[], &|_| true).ready.is_empty());
        assert!(f.step(a, &[]).ready.is_empty());
        assert_eq!(f.step(a, &[]).ready.len(), 1);
        let mut f = Fake::new();
        f.step(a, &[]);
        f.step(a, &[]);
        let s = f.watch.step(Err("gone".into()), f.now, f.now, &|_| true);
        assert_eq!((s.ready.len(), s.copying, s.unreadable.as_deref()), (0, 0, Some("gone")));
        assert!(f.step(a, &[]).ready.is_empty());
        assert!(f.step(a, &[]).ready.is_empty());
        assert_eq!(f.step(a, &[]).ready.len(), 1);
    }

    #[test]
    fn a_slow_listing_becomes_ready_and_a_sleep_resets() {
        let mut f = Fake::new();
        let began = f.now;
        let mut slow = |wait: u64| {
            let began = f.now + Duration::from_secs(wait);
            f.now = began + Duration::from_secs(20);
            let files = vec![Found { path: path("a.mkv"), size: 5, modified: None }];
            f.watch.step(Ok(Listing { files, out: vec![] }), began, f.now, &|_| true)
        };
        assert!(slow(5).ready.is_empty());
        assert!(slow(5).ready.is_empty());
        assert_eq!(slow(5).ready.len(), 1);
        assert!(f.now > began + GAP);
        let mut f = Fake::new();
        let a = &[("a.mkv", 5)];
        f.step(a, &[]);
        f.step(a, &[]);
        assert!(f.after(16, a, &[], &|_| true).ready.is_empty());
        assert!(f.step(a, &[]).ready.is_empty());
        assert_eq!(f.step(a, &[]).ready.len(), 1);
    }

    #[test]
    fn a_claim_goes_with_its_video() {
        let mut f = Fake::new();
        let both = &[("a.mkv", 5), ("a.mp4", 5)];
        let s = f.settle(both, &[]);
        assert_eq!(names(&s), ["a.mkv"]);
        assert_eq!(s.notes, ["a.mp4 is left out: a.mkv gives the same result name"]);
        // noted once, and not counted as being copied, also after a sleep
        for wait in [5, 5, 20, 5] {
            let s = f.after(wait, both, &[], &|_| true);
            assert_eq!((s.ready.len(), s.copying, s.notes.len()), (0, 0, 0));
        }
        // given and gone from the folder: the claim holds until the watch hears how it ended
        assert!(f.settle(&[("a.mp4", 5)], &[]).ready.is_empty());
        f.watch.ended(&s.ready[0], End::Failed);
        assert_eq!(names(&f.step(&[("a.mp4", 5)], &[])), ["a.mp4"]);
        // one that had its result at the start: released only without it
        let mut f = Fake::new();
        f.step(&[("b.mkv", 5)], &["b.mkv"]);
        assert!(f.settle(&[("b.mp4", 5)], &["b.mkv"]).ready.is_empty());
        let mut f = Fake::new();
        f.step(&[("b.mkv", 5)], &["b.mkv"]);
        assert_eq!(names(&f.settle(&[("b.mp4", 5)], &[])), ["b.mp4"]);
    }

    #[test]
    fn what_has_a_result_is_counted_at_the_start_and_noted_later() {
        let mut f = Fake::new();
        let s = f.step(&[("a.mkv", 5)], &["A.MKV", "b.mkv"]);
        assert_eq!((s.already_done, s.copying, s.notes.len()), (1, 0, 0));
        let s = f.settle(&[("a.mkv", 5), ("b.mp4", 5)], &["a.mkv", "b.mkv"]);
        assert_eq!((s.ready.len(), s.already_done), (0, 1));
        assert_eq!(s.notes, ["b.mp4 is left out: b.mkv is there"]);
        assert!(f.step(&[("a.mkv", 5), ("b.mp4", 5)], &["a.mkv", "b.mkv"]).notes.is_empty());
        // the result moved away is not made again in this watch
        assert!(f.settle(&[("a.mkv", 5)], &[]).ready.is_empty());
        // there at the start and then changed: named once
        let s = f.settle(&[("a.mkv", 6)], &["a.mkv"]);
        assert_eq!((s.ready.len(), s.notes.len()), (0, 1));
        assert!(f.settle(&[("a.mkv", 7)], &["a.mkv"]).notes.is_empty());
    }

    #[test]
    fn two_videos_with_one_result_name() {
        let mut f = Fake::new();
        let files = &[("ep10.mkv", 5), ("ep2.mp4", 5), ("ep2.mkv", 5), ("ep2.srt", 5)];
        let s = f.settle(files, &[]);
        assert_eq!(names(&s), ["ep2.mkv", "ep10.mkv"]);
        assert_eq!(extras(&s.ready[0]), ["ep2.srt"]);
        assert_eq!(s.notes, ["ep2.mp4 is left out: ep2.mkv gives the same result name"]);
        let s = f.step(files, &[]);
        assert_eq!((s.ready.len(), s.copying, s.notes.len()), (0, 0, 0));
    }

    #[test]
    fn what_was_given_is_not_given_again() {
        let mut f = Fake::new();
        let a = &[("a.mkv", 5)];
        let r = f.settle(a, &[]).ready.remove(0);
        assert!(f.step(a, &[]).ready.is_empty());
        // removed and put back, the result made and deleted
        f.settle(&[], &["a.mkv"]);
        assert!(f.settle(a, &[]).ready.is_empty());
        assert!(f.settle(&[("a.mkv", 6)], &[]).ready.is_empty());
        // failed: again only with a new stamp
        f.watch.ended(&r, End::Failed);
        let s = f.settle(a, &[]);
        assert_eq!((s.ready.len(), s.copying), (0, 0));
        assert_eq!(f.step(&[("a.mkv", 7)], &[]).copying, 1);
        // its own result's name does not stop it
        f.step(&[("a.mkv", 7)], &["a.mkv"]);
        let r = f.step(&[("a.mkv", 7)], &["a.mkv"]).ready.remove(0);
        f.watch.ended(&r, End::Again);
        assert_eq!(names(&f.step(&[("a.mkv", 7)], &["a.mkv"])), ["a.mkv"]);
        assert!(f.step(&[("a.mkv", 7)], &[]).ready.is_empty());
    }

    #[test]
    fn extras_are_matched_over_every_video() {
        let mut f = Fake::new();
        let s = f.settle(&[("x.mkv", 5), ("stray.srt", 5), ("s.vpy", 5), ("s.avs", 5), ("notes.txt", 5), ("x.sub", 5)], &[]);
        assert_eq!(names(&s), ["x.mkv"]);
        assert!(s.ready[0].source.extras.is_empty());
        // the longest name wins although its video is not ready
        let mut f = Fake::new();
        for size in 1..3 {
            f.step(&[("Show.mkv", 5), ("Show - 01.mkv", size), ("Show - 01.srt", 5)], &[]);
        }
        let s = f.step(&[("Show.mkv", 5), ("Show - 01.mkv", 3), ("Show - 01.srt", 5)], &[]);
        assert_eq!((names(&s), s.copying), (vec!["Show.mkv".to_string()], 1));
        assert!(s.ready[0].source.extras.is_empty());
    }

    #[test]
    fn a_video_waits_for_its_extras() {
        let mut f = Fake::new();
        f.settle(&[], &[]);
        for size in 1..5 {
            let s = f.step(&[("a.mkv", 5), ("a.eng.srt", size)], &[]);
            assert_eq!((s.ready.len(), s.copying), (0, 1));
        }
        f.step(&[("a.mkv", 5), ("a.eng.srt", 4)], &[]);
        let s = f.step(&[("a.mkv", 5), ("a.eng.srt", 4)], &[]);
        assert_eq!(extras(&s.ready[0]), ["a.eng.srt"]);
        // .idx: its .sub too, which is not an extra itself
        let mut f = Fake::new();
        for size in 1..5 {
            assert!(f.step(&[("a.mkv", 5), ("a.idx", 5), ("a.SUB", size)], &[]).ready.is_empty());
        }
        f.step(&[("a.mkv", 5), ("a.idx", 5), ("a.SUB", 4)], &[]);
        let s = f.step(&[("a.mkv", 5), ("a.idx", 5), ("a.SUB", 4)], &[]);
        assert_eq!(extras(&s.ready[0]), ["a.idx"]);
        assert_eq!(s.ready[0].stamp.0.len(), 3);
    }

    #[test]
    fn how_a_watched_source_ends() {
        let done = || State::Done { output: PathBuf::from("a.mkv"), seconds: 1, note: String::new() };
        let failed = || State::Failed { error: "no".into() };
        assert!(matches!(settle(done(), || false, || false), (State::Done { .. }, None)));
        // a result made from a changed source stays listed, also with a folder gone
        assert!(matches!(settle(done(), || true, || false), (State::Failed { .. }, Some(End::Failed))));
        assert!(matches!(settle(failed(), || false, || true), (State::Failed { .. }, Some(End::Failed))));
        assert!(matches!(settle(failed(), || false, || false), (_, Some(End::Again))));
        assert!(matches!(settle(State::Cancelled, || true, || false), (State::Cancelled, None)));
    }

    #[test]
    fn a_real_folder() {
        let root = std::env::temp_dir().join(format!("synmux-watch-{}", std::process::id()));
        let (dir, out) = (root.join("in"), root.join("out"));
        std::fs::create_dir_all(dir.join("folder.mkv")).unwrap();
        std::fs::write(dir.join("a.mkv"), "video").unwrap();
        std::fs::write(dir.join("a.srt"), "text").unwrap();
        let mut o = Options { out_dir: out.to_string_lossy().into_owned(), ..Options::default() };
        assert!(Watch::new(&root.join("none"), &o).is_err());
        let mut watch = Watch::new(&dir, &o).unwrap();
        assert!(out.is_dir() && watch.readable());
        let listing = list(&dir, &out).unwrap();
        assert_eq!((listing.files.len(), listing.out.len()), (2, 0));
        let mut now = Instant::now();
        let mut ready = vec![];
        for _ in 0..3 {
            ready = watch.step(list(&dir, &out), now, now, &free).ready;
            now += Duration::from_secs(5);
        }
        let r = &ready[0];
        assert!(r.unchanged());
        let writing = std::fs::OpenOptions::new().append(true).open(dir.join("a.srt")).unwrap();
        assert_eq!(r.unchanged(), !cfg!(windows));
        assert!(!r.changed());
        assert_eq!(free(&dir.join("a.srt")), !cfg!(windows));
        drop(writing);
        assert!(r.unchanged());
        std::fs::write(dir.join("a.srt"), "longer text").unwrap();
        assert!(!r.unchanged() && r.changed());
        std::fs::remove_file(dir.join("a.srt")).unwrap();
        assert!(!r.unchanged() && !r.changed());

        o.out_dir = dir.to_string_lossy().into_owned();
        assert!(Watch::new(&dir, &o).is_err());
        o.out_dir = String::new();
        assert!(Watch::new(&dir, &o).is_err());
        o.out_dir = out.to_string_lossy().into_owned();
        o.mode = Mode::Extract;
        assert!(Watch::new(&dir, &o).is_err());
        std::fs::remove_dir_all(&out).unwrap();
        assert!(!watch.readable() && list(&dir, &out).is_err());
        std::fs::remove_dir_all(&root).unwrap();
    }
}
