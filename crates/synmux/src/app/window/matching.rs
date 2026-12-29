// The window's page that shows which outside files go with which video, and moves them: by drag, or by
// picking one up and then choosing where it goes. Nothing on disk is touched here.
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use gpui::{
    div, prelude::*, px, AnyElement, App, Context, Div, ElementId, Entity, KeyDownEvent, MouseButton, Render, Role, SharedString, Stateful,
    Window,
};
use synmux_core::batch::pairs::{self, How, Pair, Problem, Unused};
use synmux_core::media::files;
use synmux_core::media::model::{stem, Job, Kind, Taken, Track};

use super::view::{act, cross};
use super::{grouped, running, stale, text, Dialog, Entry, MainWindow, To, Work};
use crate::app::theme::{self, Colors};
use crate::app::widgets::{self, Btn, CheckBox, IconButton, ScrollView};

const GONE: &str = "That file is no longer there";
const LOCKED: &str = "That row cannot be changed now";
const HAS: &str = "That row already has that file";

const STATUS: f32 = 220.; // the width of the last column

/// The match page.
pub struct Matching {
    only: bool,         // only the rows to check are shown
    held: Option<Held>, // the file picked up to be moved
}

#[derive(Clone, PartialEq)]
struct Held {
    from: Option<u64>, // none: not used
    path: PathBuf,
}

/// Where a file is put.
#[derive(Clone, Debug, PartialEq)]
enum Target {
    Row(u64),
    Chip(u64, PathBuf),
    Unused,
}

/// A row as a move sees it.
struct Holding<'a> {
    id: u64,
    open: bool,
    coming: Vec<PathBuf>, // files on their way to it
    job: &'a mut Job,
    pairs: &'a mut Vec<Pair>,
}

/// A track on its way to another row, with what its file says when the user changed it.
type Carried = (Taken, Pair);

/// What a move did, and what is left for the window to do.
#[derive(Debug, Default, PartialEq)]
struct Moved {
    changed: Vec<u64>,
    off: Option<PathBuf>, // a file that left its row for "Not used"
    read: Option<u64>,    // the row an unused file is to be read onto
    replaces: Option<PathBuf>, // the file there whose place it takes once read
}

fn kind_of(path: &Path) -> Kind {
    if files::is_subtitle(path) {
        Kind::Subtitle
    } else {
        Kind::Audio
    }
}

impl Holding<'_> {
    fn at(&self, path: &Path) -> Option<usize> {
        self.job.media.tracks.iter().position(|t| t.file.as_deref() == Some(path))
    }

    fn has(&self, path: &Path) -> bool {
        self.at(path).is_some() || self.coming.iter().any(|p| p == path)
    }

    /// The track of that file and its pair, as put somewhere by hand.
    fn carried(&self, path: &Path) -> Option<Carried> {
        let at = self.at(path)?;
        let track = self.job.taken(at)?;
        let pair = self.pairs.iter().find(|p| p.path == path);
        let length = pair.map_or(0., |p| p.length);
        Some((track, Pair { path: path.to_path_buf(), how: How::Hand, length, fine: false }))
    }

    fn take(&mut self, path: &Path) {
        while let Some(at) = self.at(path) {
            self.job.remove_track(at);
        }
        self.pairs.retain(|p| p.path != path);
    }

    /// Adds a track; one row burns one subtitle at most.
    fn put(&mut self, (mut taken, pair): Carried) {
        taken.track.burn &= !self.job.media.tracks.iter().any(|t| t.burn);
        self.job.add_track(taken);
        self.pairs.push(pair);
    }

    /// Puts a track where that of `old` was.
    fn replace(&mut self, old: &Path, (mut taken, pair): Carried) {
        let Some(at) = self.at(old) else { return };
        taken.track.burn &= !self.job.media.tracks.iter().enumerate().any(|(i, t)| i != at && t.burn);
        self.job.put_track(at, taken);
        self.pairs.retain(|p| p.path != old);
        self.pairs.push(pair);
    }
}

/// Puts a track just read on a row, in the place of `old` when that is still there; true: it was.
pub(super) fn attach(job: &mut Job, pairs: &mut Vec<Pair>, old: Option<&Path>, track: Track, pair: Pair) -> bool {
    let at = old.and_then(|old| job.media.tracks.iter().position(|t| t.file.as_deref() == Some(old)));
    if let Some(at) = at {
        job.remove_track(at);
        pairs.retain(|p| Some(p.path.as_path()) != old);
    }
    job.add_track(track);
    pairs.retain(|p| p.path != pair.path);
    pairs.push(pair);
    at.is_some()
}

/// Moves a file from a row (none: from "Not used"). Everything is checked before anything changes.
fn move_file(rows: &mut [Holding], from: Option<u64>, path: &Path, to: &Target) -> Result<Moved, &'static str> {
    let find = |rows: &[Holding], id: u64| rows.iter().position(|r| r.id == id).filter(|&i| rows[i].open).ok_or(LOCKED);
    let source = match from {
        Some(id) => {
            let i = find(rows, id)?;
            Some((i, rows[i].carried(path).ok_or(GONE)?))
        }
        None => None,
    };
    let (id, other) = match to {
        Target::Unused => {
            let Some((i, _)) = source else { return Ok(Moved::default()) };
            rows[i].take(path);
            return Ok(Moved { changed: vec![rows[i].id], off: Some(path.to_path_buf()), ..Moved::default() });
        }
        Target::Row(id) => (*id, None),
        Target::Chip(id, other) => (*id, Some(other.as_path())),
    };
    if from == Some(id) {
        return Ok(Moved::default());
    }
    let j = find(rows, id)?;
    if rows[j].has(path) {
        return Err(HAS);
    }
    let kind = source.as_ref().map_or_else(|| kind_of(path), |(_, s)| s.0.track.kind);
    // a file of another kind is only a place in its row
    let other = other.filter(|o| rows[j].at(o).is_some_and(|k| rows[j].job.media.tracks[k].kind == kind));
    match (source, other) {
        (Some((i, ours)), Some(other)) => {
            if rows[i].has(other) {
                return Err(HAS);
            }
            let theirs = rows[j].carried(other).ok_or(GONE)?;
            rows[i].replace(path, theirs);
            rows[j].replace(other, ours);
            Ok(Moved { changed: vec![rows[i].id, id], ..Moved::default() })
        }
        (Some((i, ours)), None) => {
            rows[i].take(path);
            rows[j].put(ours);
            Ok(Moved { changed: vec![rows[i].id, id], ..Moved::default() })
        }
        // the other stays until this one is read
        (None, other) => Ok(Moved { read: Some(id), replaces: other.map(Path::to_path_buf), ..Moved::default() }),
    }
}

fn name_of(path: &Path) -> String {
    path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
}

/// The distinct videos that lack a kind, from (video, open, has one) for each entry. None: there are not as
/// many of them as `files`, or one takes no change now.
fn lacking<'a>(rows: &[(&'a Path, bool, bool)], files: usize) -> Option<Vec<&'a Path>> {
    let mut videos: HashMap<&Path, (bool, bool)> = HashMap::new();
    for &(video, open, has) in rows {
        let v = videos.entry(video).or_insert((true, false));
        (v.0, v.1) = (v.0 && open, v.1 || has);
    }
    videos.retain(|_, v| !v.1);
    (files > 0 && videos.len() == files && videos.values().all(|v| v.0)).then(|| videos.into_keys().collect())
}

/// Gives the files of one kind to the videos that lack it, both in natural order.
fn in_order(rows: &[(&Path, bool, bool)], files: &[PathBuf]) -> Option<Vec<(PathBuf, PathBuf)>> {
    let order = |a: &Path, b: &Path| files::natural_cmp(&name_of(a), &name_of(b)).then_with(|| a.cmp(b));
    let mut videos = lacking(rows, files.len())?;
    videos.sort_by(|a, b| order(a, b));
    let mut files = files.to_vec();
    files.sort_by(|a, b| order(a, b));
    Some(videos.into_iter().map(Path::to_path_buf).zip(files).collect())
}

/// What `lacking` takes, for a kind. None: a video could not be read or is still being read.
fn order_rows<'a>(l: &'a [Entry], coming: &[(To, PathBuf)], kind: Kind) -> Option<Vec<(&'a Path, bool, bool)>> {
    l.iter()
        .filter(|e| e.watched.is_none())
        .map(|e| {
            let has = e.job.as_ref()?.media.tracks.iter().any(|t| t.file.is_some() && t.kind == kind)
                || coming.iter().any(|(to, p)| to.takes(e) && kind_of(p) == kind);
            Some((e.path.as_path(), open(e), has))
        })
        .collect()
}

/// A file's name in `max` characters at most, cut so that the start of its title, its episode number and its extension
/// stay. A leading "[Group]" goes first.
fn cut(name: &str, max: usize) -> String {
    let max = max.max(12);
    if name.chars().count() <= max {
        return name.to_string();
    }
    let rest = name.strip_prefix('[').and_then(|r| r.split_once(']')).and_then(|r| r.1.strip_prefix(' ')).unwrap_or(name);
    let chars: Vec<char> = rest.chars().collect();
    let n = chars.len();
    if n <= max {
        return rest.to_string();
    }
    let part = |from: usize, to: usize| chars[from..to].iter().collect::<String>();
    let tail = max / 2;
    let head = max - 1 - tail;
    let middle = || format!("{}\u{2026}{}", part(0, head), part(n - tail, n));
    let Some((start, end)) = pairs::episode_at(&stem(Path::new(rest))) else { return middle() };
    if end <= head || start >= n - tail {
        return middle();
    }
    let ext = chars.iter().rposition(|&c| c == '.').map_or(0, |i| n - i).min(6);
    let number = part(start, end.min(start + max - 2 - ext));
    let lead = max - 2 - ext - number.chars().count();
    format!("{}\u{2026}{number}\u{2026}{}", part(0, lead.min(start)).trim_end_matches([' ', '-', '.', '_']), part(n - ext, n))
}

/// What is to be checked in each listed row; `missing`: the files are all in.
pub(super) fn judge(l: &[Entry], missing: bool) -> Vec<Vec<Problem>> {
    let several = l.iter().any(|e| e.path != l[0].path);
    let judged: Vec<Option<pairs::Checked>> = l
        .iter()
        .map(|e| {
            let job = e.job.as_ref().filter(|_| e.watched.is_none())?;
            Some(pairs::Checked { profile: e.profile.as_deref(), video_len: job.media.duration, tracks: &job.media.tracks, pairs: &e.pairs })
        })
        .collect();
    let mut found = pairs::to_check(&judged, several, missing);
    for (e, found) in l.iter().zip(&mut found) {
        found.retain(|p| !e.lacks.contains(p));
    }
    found
}

/// What is to be checked in one of a row's files.
fn flagged(job: &Job, pair: &Pair, several: bool) -> Vec<Problem> {
    let one = pairs::Checked { profile: None, video_len: job.media.duration, tracks: &job.media.tracks, pairs: std::slice::from_ref(pair) };
    pairs::to_check(&[Some(one)], several, false).pop().unwrap_or_default()
}

/// What a row says of its files; true: it is to be checked. `each`: its
/// files' kinds, with what is to be checked in each.
fn status(pairs: &[Pair], found: &[Problem], each: &[(Kind, Vec<Problem>)]) -> (String, bool) {
    if found.is_empty() {
        return (text::matched(pairs), false);
    }
    if each.len() < 2 {
        return (text::problems(found), true);
    }
    // with more than one file, which of them
    let mut parts: Vec<String> = vec![];
    for (kind, found) in each {
        let kind = if *kind == Kind::Audio { "audio" } else { "subtitle" };
        for p in found {
            let colon = if matches!(p, Problem::Unsure(_)) { ":" } else { "" };
            let said = format!("{kind}{colon} {}", text::problems(std::slice::from_ref(p)));
            if !parts.contains(&said) {
                parts.push(said);
            }
        }
    }
    let missing: Vec<Problem> = found.iter().filter(|p| matches!(p, Problem::Missing(..))).cloned().collect();
    if !missing.is_empty() {
        parts.push(text::problems(&missing));
    }
    (parts.join(", "), true)
}

/// What the page says when nothing is to check. `bare`: videos read that have no extra files; `some`: others
/// have; `all`: every video is read and no file is left over.
fn verdict(total: usize, bare: usize, some: bool, all: bool) -> String {
    if all && bare == 0 {
        return format!("All {total} file{} matched", if total == 1 { " is" } else { "s are" });
    }
    if bare > 0 && some {
        return format!("Nothing to check \u{b7} {bare} video{} no extra files", if bare == 1 { " has" } else { "s have" });
    }
    "Nothing to check".into()
}

/// An entry as a move sees it may be changed.
fn open(e: &Entry) -> bool {
    e.job.is_some() && !running(e) && e.watched.is_none() && !e.held
}

fn holdings<'a>(l: &'a mut [Entry], coming: &[(To, PathBuf)]) -> Vec<Holding<'a>> {
    l.iter_mut()
        .filter_map(|e| {
            let (id, open) = (e.id, open(e));
            let coming = coming.iter().filter(|(to, _)| to.takes(e)).map(|c| c.1.clone()).collect();
            let job = e.job.as_mut()?;
            Some(Holding { id, open, coming, job, pairs: &mut e.pairs })
        })
        .collect()
}

/// A file under the pointer, or said by a tooltip.
struct Label(SharedString);

impl Render for Label {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let c = theme::colors(cx);
        div().px(px(8.)).py(px(4.)).rounded(px(theme::RADIUS)).border_1().border_color(c.accent).bg(c.ctl).text_color(c.text).text_size(px(12.)).child(self.0.clone())
    }
}

#[derive(Clone)]
struct FileDrag {
    held: Held,
    name: SharedString,
}

/// Makes an element work as a button, by mouse and keys.
pub(super) fn pressable(
    d: Stateful<Div>,
    key: ElementId,
    c: Colors,
    this: &Entity<MainWindow>,
    window: &mut Window,
    cx: &mut App,
    f: impl Fn(&mut MainWindow, &mut Window, &mut Context<MainWindow>) + 'static,
) -> Stateful<Div> {
    let focus = window.use_keyed_state(key, cx, |_, cx| cx.focus_handle().tab_stop(true)).read(cx).clone();
    let ring = focus.is_focused(window) && widgets::keyboard(cx);
    let click = Rc::new(act(this, f));
    let press = click.clone();
    d.track_focus(&focus)
        .relative()
        .role(Role::Button)
        .on_mouse_down(MouseButton::Left, |_, _, cx| widgets::set_keyboard(false, cx))
        .on_click(move |e, window, cx| {
            // or what is around it would take the click too
            cx.stop_propagation();
            if !e.is_keyboard() {
                click(window, cx);
            }
        })
        .on_key_down(move |e: &KeyDownEvent, window, cx| {
            widgets::set_keyboard(true, cx);
            if matches!(e.keystroke.key.as_str(), "enter" | "space") {
                press(window, cx);
                cx.stop_propagation();
            }
        })
        .when(ring, |d| d.child(div().absolute().inset_0().rounded(px(theme::RADIUS)).border_2().border_color(c.accent)))
}

/// One row of the page.
struct Line {
    id: u64,
    video: PathBuf,
    profile: Option<String>,
    open: bool,
    own: [bool; 2],                       // the video has audio, subtitle tracks of its own
    files: Vec<(Kind, PathBuf, String, bool)>, // the outside files, with their languages; true: to check
    read: bool,                          // the video is read
    coming: Vec<Kind>,                    // files being read for it
    says: String,
    warn: bool,
}

impl MainWindow {
    pub(super) fn open_matching(&mut self, only: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.settings = false;
        self.profile_row = None;
        self.message.clear();
        self.matching = Some(Matching { only, held: None });
        window.focus(&self.focus, cx);
        cx.notify();
    }

    fn close_matching(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.matching = None;
        self.message.clear();
        window.focus(&self.focus, cx);
        cx.notify();
    }

    /// Esc: lets go of the file, else leaves the page.
    pub(super) fn matching_escape(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match &mut self.matching {
            Some(m) if m.held.is_some() => {
                m.held = None;
                cx.notify();
            }
            _ => self.close_matching(window, cx),
        }
    }

    /// The extra files waiting to be read or being read.
    fn coming(&self) -> Vec<(To, PathBuf)> {
        let waiting = self.work.iter().filter_map(|w| match w {
            Work::Extra { to, extra } => Some((to.clone(), extra.path.clone())),
            _ => None,
        });
        waiting.chain(self.reading.iter().map(|(to, x)| (to.clone(), x.path.clone()))).collect()
    }

    /// A click or a key on a file: picks it up, lets go of it, or puts the held one there.
    fn pick(&mut self, file: Held, cx: &mut Context<Self>) {
        let Some(m) = &mut self.matching else { return };
        match m.held.clone() {
            Some(held) if held == file => m.held = None,
            Some(held) if held.from.is_none() && file.from.is_none() => m.held = Some(file),
            Some(held) => {
                let to = file.from.map_or(Target::Unused, |id| Target::Chip(id, file.path));
                self.move_to(held, to, cx);
            }
            None => m.held = Some(file),
        }
        cx.notify();
    }

    /// The held file goes where a row or "Not used" was chosen.
    fn place(&mut self, to: Target, cx: &mut Context<Self>) {
        if let Some(held) = self.matching.as_ref().and_then(|m| m.held.clone()) {
            self.move_to(held, to, cx);
        }
    }

    fn move_to(&mut self, file: Held, to: Target, cx: &mut Context<Self>) {
        if let Some(m) = &mut self.matching {
            m.held = None;
        }
        cx.notify();
        if file.from.is_none() && !self.unused.iter().any(|u| u.path == file.path) {
            self.message = GONE.into();
            return;
        }
        let (coming, live) = (self.coming(), self.live());
        let (done, used) = {
            let mut l = self.list.lock().unwrap();
            let done = move_file(&mut holdings(&mut l, &coming), file.from, &file.path, &to);
            let mut used = false;
            if let Ok(done) = &done {
                for e in l.iter_mut() {
                    if done.changed.contains(&e.id) {
                        e.lacks.retain(|p| !matches!(p, Problem::Missing(k, _) if *k == kind_of(&file.path)));
                        stale(e, live);
                    }
                    // no run takes it before the file is queued
                    e.held |= done.read == Some(e.id);
                }
                used = done.off.as_ref().is_some_and(|p| l.iter().any(|e| e.has(p)));
            }
            (done, used)
        };
        match done {
            Err(why) => self.message = why.into(),
            Ok(done) => {
                self.message.clear();
                if let Some(path) = done.off.filter(|p| !used && !self.unused.iter().any(|u| u.path == *p)) {
                    self.unused.push(Unused { path, hand: true });
                }
                if let Some(id) = done.read {
                    if let Some(old) = done.replaces {
                        self.replacing.push((id, file.path.clone(), old));
                    }
                    self.add_tracks(id, vec![file.path]);
                    self.pump(cx);
                }
            }
        }
    }

    /// "It's right": nothing more is asked of the row's flagged files, nor of what it lacks.
    fn mark_right(&mut self, id: u64, cx: &mut Context<Self>) {
        // only what the page shows
        let all = !self.busy();
        let mut l = self.list.lock().unwrap();
        let several = l.iter().any(|e| e.path != l[0].path);
        let lacks = judge(&l, all).into_iter().zip(l.iter()).find(|(_, e)| e.id == id).map(|(found, _)| found).unwrap_or_default();
        let Some(e) = l.iter_mut().find(|e| e.id == id && open(e)) else { return };
        let Some(job) = &e.job else { return };
        for p in e.pairs.iter_mut() {
            p.fine |= !flagged(job, p, several).is_empty();
        }
        e.lacks.extend(lacks.into_iter().filter(|p| matches!(p, Problem::Missing(..))));
        drop(l);
        cx.notify();
    }

    fn unused_of(&self, kind: Kind) -> Vec<PathBuf> {
        self.unused.iter().filter(|u| kind_of(&u.path) == kind).map(|u| u.path.clone()).collect()
    }

    fn pair_in_order(&mut self, kind: Kind, cx: &mut Context<Self>) {
        let (coming, files) = (self.coming(), self.unused_of(kind));
        let plan = {
            let mut l = self.list.lock().unwrap();
            let Some(plan) = order_rows(&l, &coming, kind).and_then(|rows| in_order(&rows, &files)) else { return };
            for e in l.iter_mut() {
                e.held |= plan.iter().any(|p| p.0 == e.path);
            }
            plan
        };
        for (video, path) in plan {
            if let Some(i) = self.unused.iter().position(|u| u.path == path) {
                self.borrowed.push(self.unused.remove(i));
            }
            // every copy of the video takes it
            self.queue_extra(video, path, How::Order, cx);
        }
        self.pump(cx);
        cx.notify();
    }

    fn remove_unused(&mut self, path: &Path, cx: &mut Context<Self>) {
        self.unused.retain(|u| u.path != path);
        cx.notify();
    }

    fn lines(&self, l: &[Entry], problems: &[Vec<Problem>]) -> Vec<Line> {
        let coming = self.coming();
        let several = l.iter().any(|e| e.path != l[0].path);
        l.iter()
            .zip(problems)
            .map(|(e, found)| {
                let tracks = e.job.as_ref().map_or(&[][..], |j| &j.media.tracks[..]);
                let own = [Kind::Audio, Kind::Subtitle].map(|k| tracks.iter().any(|t| t.file.is_none() && t.kind == k));
                let mut files = vec![];
                let mut each = vec![];
                for t in tracks {
                    let Some(path) = &t.file else { continue };
                    let pair = e.pairs.iter().find(|p| p.path == *path).filter(|_| !found.is_empty());
                    let wrong = e.job.as_ref().zip(pair).map_or_else(Vec::new, |(job, p)| flagged(job, p, several));
                    files.push((t.kind, path.clone(), t.lang.clone(), !wrong.is_empty()));
                    each.push((t.kind, wrong));
                }
                let (mut says, warn) = status(&e.pairs, found, &each);
                if e.job.is_none() {
                    says = e.error.as_deref().map_or("not read yet", |err| err.lines().next().unwrap_or("")).to_string();
                }
                Line {
                    id: e.id,
                    video: e.path.clone(),
                    profile: e.profile.clone(),
                    open: open(e),
                    own,
                    files,
                    read: e.job.is_some(),
                    coming: coming.iter().filter(|(to, _)| to.takes(e)).map(|c| kind_of(&c.1)).collect(),
                    says,
                    warn,
                }
            })
            .collect()
    }

    /// The page's top row and what is under it.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn matching_page(
        &self,
        m: &Matching,
        problems: &[Vec<Problem>],
        c: Colors,
        this: &Entity<Self>,
        window: &mut Window,
        cx: &mut App,
    ) -> (Div, ScrollView, Stateful<Div>) {
        let l = self.list.lock().unwrap();
        let lines = self.lines(&l, problems);
        let headed = grouped(&l);
        let coming = self.coming();
        let orders = [(Kind::Audio, "Pair audio in order"), (Kind::Subtitle, "Pair subtitles in order")]
            .map(|(kind, label)| {
                let n = self.unused_of(kind).len();
                order_rows(&l, &coming, kind).and_then(|rows| lacking(&rows, n)).map(|_| (kind, label))
            });
        drop(l);
        // a held file that has gone is not held any more
        let held = m.held.as_ref().filter(|h| match h.from {
            Some(id) => lines.iter().any(|r| r.id == id && r.files.iter().any(|f| f.1 == h.path)),
            None => self.unused.iter().any(|u| u.path == h.path),
        });
        let total = lines.len();
        let check = lines.iter().filter(|r| r.warn).count();
        // about as many characters as a chip has room for
        let margin = crate::app::frame::insets(window);
        let room = (f32::from(window.viewport_size().width - margin.left - margin.right) - STATUS - 80.) / 3.;
        let max = ((room - 50.) / 6.5).max(16.) as usize;

        let toggle = this.downgrade();
        let said = held.map_or_else(
            || "Drag a file to another video, or click it and then the place.".to_string(),
            |h| format!("Moving {}: choose a row, a file of the same kind to swap, or Not used. Esc lets go.", name_of(&h.path)),
        );
        let top = div()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(8.))
            .child(Btn::new("match-back", "Back").on_click(act(this, |t, w, cx| t.close_matching(w, cx))))
            .child("Match files")
            .child(
                div()
                    .id("match-held")
                    .role(Role::Status)
                    .flex_1()
                    .min_w(px(0.))
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_ellipsis()
                    .text_color(if held.is_some() { c.accent } else { c.dim })
                    .aria_label(SharedString::from(said.clone()))
                    .child(said),
            )
            .child(CheckBox::new("match-only", format!("Only to check ({check})"), m.only).on_change(move |on, _, cx| {
                toggle
                    .update(cx, |t, cx| {
                        if let Some(m) = &mut t.matching {
                            m.only = on;
                            cx.notify();
                        }
                    })
                    .ok();
            }))
            .child(Btn::new("match-add", "Add files").on_click(act(this, |t, w, cx| t.browse(Dialog::Files, w, cx))));

        let bare = lines.iter().filter(|r| r.read && r.files.is_empty() && r.coming.is_empty()).count();
        let some = lines.iter().any(|r| !r.files.is_empty());
        let read = lines.iter().all(|r| r.read) && self.unused.is_empty() && !self.busy();
        let all = (check == 0 && total > 0).then(|| verdict(total, bare, some, read));

        let cell = || div().flex_1().min_w(px(0.)).flex().flex_col().items_start().gap(px(2.));
        let captions = div()
            .flex()
            .flex_row()
            .gap(px(8.))
            .px(px(8.))
            .py(px(4.))
            .text_size(px(12.))
            .text_color(c.dim)
            .child(cell().child("Video"))
            .child(cell().child("Audio"))
            .child(cell().child("Subtitles"))
            .child(div().flex_none().w(px(STATUS)).child("Status"));

        // the same rows with a file held: none may move under the pointer
        let only = m.only && check > 0;
        let shown: Vec<&Line> = lines.iter().filter(|r| !only || r.warn).collect();
        let count = shown.len();
        let mut rows: Vec<AnyElement> = vec![];
        let mut last: Option<&Option<String>> = None;
        for (pos, r) in shown.iter().enumerate() {
            if headed && last != Some(&r.profile) {
                last = Some(&r.profile);
                rows.push(
                    div()
                        .px(px(8.))
                        .py(px(4.))
                        .text_size(px(12.))
                        .text_color(c.dim)
                        .border_t_1()
                        .border_color(c.panel_line)
                        .child(r.profile.clone().unwrap_or_else(|| "No profile".into()))
                        .into_any_element(),
                );
            }
            rows.push(self.match_row(r, held, pos, count, max, c, this, window, cx));
        }
        let list = div()
            .id("match-rows")
            .flex()
            .flex_col()
            .rounded(px(theme::RADIUS))
            .border_1()
            .border_color(c.edit_line)
            .bg(c.edit)
            .role(Role::List)
            .aria_label("Matches")
            .child(captions)
            .children(rows);

        // ---- the files no video took
        let unused = self.unused.len();
        let title = format!("Not used ({unused})");
        let mut head = div().id("match-unused-title").px(px(4.)).rounded(px(theme::RADIUS)).child(title.clone());
        if held.is_some_and(|h| h.from.is_some()) {
            head = pressable(head.aria_label(SharedString::from(format!("Move to {title}"))), "match-unused-title".into(), c, this, window, cx, |t, _, cx| {
                t.place(Target::Unused, cx)
            });
        }
        let chips: Vec<AnyElement> = self
            .unused
            .iter()
            .enumerate()
            .map(|(i, u)| {
                let kind = if kind_of(&u.path) == Kind::Audio { "audio" } else { "subtitle" };
                let file = Held { from: None, path: u.path.clone() };
                let chip = chip(file, kind, false, held, true, max, c, this, window, cx);
                let path = u.path.clone();
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .child(chip)
                    .child(
                        IconButton::new(("match-remove", i), format!("Remove {} from the list", name_of(&u.path)))
                            .glyph(cross(c.dim))
                            .on_click(act(this, move |t, w, cx| {
                                t.remove_unused(&path, cx);
                                w.focus(&t.focus, cx);
                            })),
                    )
                    .into_any_element()
            })
            .collect();
        let drop_on = this.downgrade();
        let pick = c.pick;
        let not_used = div()
            .id("match-unused")
            .flex()
            .flex_col()
            .flex_none()
            .gap(px(6.))
            .p(px(8.))
            .rounded(px(theme::RADIUS))
            .border_1()
            .border_color(c.edit_line)
            .drag_over::<FileDrag>(move |s, _, _, _| s.bg(pick))
            .on_drop(move |d: &FileDrag, _, cx| {
                drop_on.update(cx, |t, cx| t.move_to(d.held.clone(), Target::Unused, cx)).ok();
            })
            .child(
                div().flex().flex_row().items_center().gap(px(8.)).child(head).child(div().flex_1()).children(orders.into_iter().flatten().map(|(kind, label)| {
                    Btn::new(label, label).on_click(act(this, move |t, w, cx| {
                        t.pair_in_order(kind, cx);
                        w.focus(&t.focus, cx);
                    }))
                })),
            )
            .child(div().id("match-unused-files").max_h(px(96.)).overflow_y_scroll().child(div().flex().flex_row().flex_wrap().gap(px(6.)).children(chips)));

        let page = ScrollView::new("match-page")
            .fill(16., 12.)
            .children(all.map(|all| div().flex_none().child(all)))
            .when(count > 0, |p| p.child(list));
        (top, page, not_used)
    }

    #[allow(clippy::too_many_arguments)]
    fn match_row(
        &self,
        r: &Line,
        held: Option<&Held>,
        pos: usize,
        count: usize,
        max: usize,
        c: Colors,
        this: &Entity<Self>,
        window: &mut Window,
        cx: &mut App,
    ) -> AnyElement {
        let id = r.id;
        let video = name_of(&r.video);
        let full: SharedString = r.video.display().to_string().into();
        let files: String = r.files.iter().map(|f| format!(", {}", name_of(&f.1))).collect();
        let label = format!("{video}{files}, {}", r.says);
        let cell = || div().flex_1().min_w(px(0.)).flex().flex_col().items_start().gap(px(2.));
        let mut cells = vec![cell().child(
            div()
                .id(("match-video", id as usize))
                .max_w_full()
                .overflow_hidden()
                .whitespace_nowrap()
                .text_ellipsis()
                .tooltip(move |_, cx| cx.new(|_| Label(full.clone())).into())
                .child(cut(&video, max + 8)),
        )];
        for (column, kind) in [Kind::Audio, Kind::Subtitle].into_iter().enumerate() {
            let chips: Vec<AnyElement> = r
                .files
                .iter()
                .filter(|f| f.0 == kind)
                .map(|f| chip(Held { from: Some(id), path: f.1.clone() }, &f.2, f.3, held, r.open, max, c, this, window, cx))
                .collect();
            let reading = r.coming.contains(&kind);
            let none = chips.is_empty() && !reading;
            cells.push(
                cell()
                    .children(chips)
                    .when(reading, |d| d.child(div().text_color(c.dim).child("Reading...")))
                    .when(none, |d| d.child(div().text_color(c.dim).child(if r.own[column] { "in the video" } else { "\u{2014}" }))),
            );
        }
        // a place for the held file, unless it is its own row
        let target = held.is_some_and(|h| h.from != Some(id)) && r.open;
        // not on a place for the held file: its click would move the file too
        let right = (r.warn && r.open && !target).then(|| {
            let button = div()
                .id(("match-right", id as usize))
                .px(px(6.))
                .py(px(2.))
                .rounded(px(theme::RADIUS))
                .border_1()
                .border_color(c.edit_line)
                .bg(c.ctl)
                .hover(|s| s.bg(c.ctl_hover))
                .aria_label("It's right")
                .child("It's right");
            pressable(button, ElementId::from(("match-right-focus", id as usize)), c, this, window, cx, move |t, w, cx| {
                t.mark_right(id, cx);
                w.focus(&t.focus, cx);
            })
        });
        let (drop_on, pick) = (this.downgrade(), c.pick);
        let mut row = div()
            .id(("match-row", id as usize))
            .flex()
            .flex_row()
            .items_center()
            .gap(px(8.))
            .px(px(8.))
            .py(px(3.))
            .border_t_1()
            .border_color(c.panel_line)
            .text_size(px(12.))
            .role(Role::ListItem)
            .aria_label(SharedString::from(label))
            .aria_position_in_set(pos + 1)
            .aria_size_of_set(count)
            .drag_over::<FileDrag>(move |s, _, _, _| s.bg(pick))
            .on_drop(move |d: &FileDrag, _, cx| {
                drop_on.update(cx, |t, cx| t.move_to(d.held.clone(), Target::Row(id), cx)).ok();
            })
            .children(cells)
            .child(
                div()
                    .flex_none()
                    .w(px(STATUS))
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(8.))
                    .child(div().flex_1().min_w(px(0.)).text_color(if r.warn { c.warn } else { c.dim }).child(r.says.clone()))
                    .children(right),
            );
        if target {
            let key = ElementId::from(SharedString::from(format!("match-target-{id}")));
            row = pressable(row.hover(|s| s.bg(c.ctl_hover)), key, c, this, window, cx, move |t, _, cx| t.place(Target::Row(id), cx));
        }
        row.into_any_element()
    }
}

/// A file as the page shows it: its name and `note`, to be dragged, or picked up and put.
#[allow(clippy::too_many_arguments)]
fn chip(
    file: Held,
    note: &str,
    warn: bool,
    held: Option<&Held>,
    free: bool,
    max: usize,
    c: Colors,
    this: &Entity<MainWindow>,
    window: &mut Window,
    cx: &mut App,
) -> AnyElement {
    let name = name_of(&file.path);
    let key = ElementId::from(SharedString::from(format!("match-file-{:?}-{}", file.from, file.path.display())));
    let full: SharedString = file.path.display().to_string().into();
    let on = held == Some(&file);
    let pick = c.pick;
    let chip = div()
        .id(key.clone())
        .max_w_full()
        .flex()
        .flex_row()
        .items_center()
        .gap(px(6.))
        .px(px(6.))
        .py(px(2.))
        .rounded(px(theme::RADIUS))
        .border_1()
        .border_color(if on { c.accent } else if warn { c.warn } else { c.edit_line })
        .bg(if on { c.pick } else { c.ctl })
        .text_size(px(12.))
        .aria_label(SharedString::from(format!("{name}, {note}")))
        .tooltip(move |_, cx| cx.new(|_| Label(full.clone())).into())
        .child(div().min_w(px(0.)).overflow_hidden().whitespace_nowrap().text_ellipsis().when(warn, |d| d.text_color(c.warn)).child(cut(&name, max)))
        .child(div().flex_none().text_color(c.dim).child(note.to_string()));
    if !free {
        return chip.text_color(c.dim).into_any_element();
    }
    let drag = FileDrag { held: file.clone(), name: name.into() };
    let (drop_on, to) = (this.downgrade(), file.clone());
    let chip = chip
        .on_drag(drag, |drag, _, _, cx| cx.new(|_| Label(drag.name.clone())))
        .drag_over::<FileDrag>(move |s, _, _, _| s.bg(pick))
        .on_drop(move |d: &FileDrag, _, cx| {
            let target = to.from.map_or(Target::Unused, |id| Target::Chip(id, to.path.clone()));
            if d.held != to {
                drop_on.update(cx, |t, cx| t.move_to(d.held.clone(), target, cx)).ok();
            }
        });
    pressable(chip, key, c, this, window, cx, move |t, _, cx| t.pick(file.clone(), cx)).into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;
    use synmux_core::media::model::Media;

    type Row = (Job, Vec<Pair>);

    fn track(path: &str) -> Track {
        let (kind, file) = (kind_of(Path::new(path)), Some(PathBuf::from(path)));
        Track { kind, index: 0, mkv_id: None, file, codec: String::new(), lang: "por".into(), title: String::new(), channels: 0, hz: 0, bits16: false, default: false, forced: false, video: None, duration: 0.0, keep: true, audio: None, burn: false }
    }

    fn row(files: &[&str]) -> Row {
        let pair = |p: &&str| Pair { path: p.into(), how: How::Name, length: 7.0, fine: true };
        let tracks = files.iter().map(|p| track(p)).collect();
        let media = Media { path: "v.mkv".into(), matroska: true, duration: 7.0, start: 0.0, tracks, attachments: 0, chapters: 0 };
        let job = Job { media, keep_chapters: true, keep_attachments: true, trim: None, edits: Default::default() };
        (job, files.iter().map(pair).collect())
    }

    /// Rows with the ids 0, 1...; `shut` takes no change.
    fn apply(rows: &mut [Row], shut: Option<u64>, from: Option<u64>, path: &str, to: Target) -> Result<Moved, &'static str> {
        let mut held: Vec<Holding> = rows
            .iter_mut()
            .enumerate()
            .map(|(i, (job, pairs))| Holding { id: i as u64, open: shut != Some(i as u64), coming: vec![], job, pairs })
            .collect();
        move_file(&mut held, from, Path::new(path), &to)
    }

    fn files(r: &Row) -> Vec<String> {
        let of: Vec<String> = r.0.media.tracks.iter().map(|t| t.file.as_ref().unwrap().display().to_string()).collect();
        let mut paired: Vec<String> = r.1.iter().map(|p| p.path.display().to_string()).collect();
        let mut sorted = of.clone();
        sorted.sort();
        paired.sort();
        assert_eq!(sorted, paired, "tracks and pairs agree");
        of
    }

    fn chip(id: u64, path: &str) -> Target {
        Target::Chip(id, path.into())
    }

    #[test]
    fn moves_swaps_and_takes_off() {
        let mut rows = [row(&["a.ac3", "a.srt"]), row(&["b.srt"]), row(&[])];
        rows[0].0.media.tracks[1].keep = false;
        rows[0].0.set_title(1, "Mine");
        // a swap keeps the places and the tracks whole
        let done = apply(&mut rows, None, Some(0), "a.srt", chip(1, "b.srt")).unwrap();
        assert_eq!(done.changed, [0, 1]);
        assert_eq!(files(&rows[0]), ["a.ac3", "b.srt"]);
        assert_eq!(files(&rows[1]), ["a.srt"]);
        assert!(!rows[1].0.media.tracks[0].keep && rows[1].0.media.tracks[0].title == "Mine");
        assert_eq!((rows[1].0.edits.was.len(), rows[0].0.edits.was.len()), (1, 0), "what its file says goes with it");
        assert_eq!((rows[1].1[0].how, rows[1].1[0].fine, rows[1].1[0].length), (How::Hand, false, 7.0));
        // a file of another kind is only a place in its row
        apply(&mut rows, None, Some(1), "a.srt", chip(0, "a.ac3")).unwrap();
        assert_eq!(files(&rows[0]), ["a.ac3", "b.srt", "a.srt"]);
        assert!(files(&rows[1]).is_empty());
        apply(&mut rows, None, Some(0), "a.srt", Target::Row(2)).unwrap();
        assert_eq!(files(&rows[2]), ["a.srt"]);
        let done = apply(&mut rows, None, Some(2), "a.srt", Target::Unused).unwrap();
        assert_eq!(done.off, Some("a.srt".into()));
        assert!(files(&rows[2]).is_empty());
        // from "Not used": read, and the one swapped out stays until then
        assert_eq!(apply(&mut rows, None, None, "c.srt", Target::Row(2)).unwrap(), Moved { read: Some(2), ..Moved::default() });
        let done = apply(&mut rows, None, None, "c.srt", chip(0, "b.srt")).unwrap();
        assert_eq!(done, Moved { read: Some(0), replaces: Some("b.srt".into()), ..Moved::default() });
        assert_eq!(files(&rows[0]), ["a.ac3", "b.srt"]);
        let (job, pairs) = &mut rows[0];
        let new = Pair { path: "c.srt".into(), how: How::Hand, length: 7.0, fine: false };
        assert!(attach(job, pairs, Some(Path::new("b.srt")), track("c.srt"), new));
        assert_eq!(files(&rows[0]), ["a.ac3", "c.srt"]);
    }

    #[test]
    fn what_a_move_refuses() {
        let mut rows = [row(&["a.srt", "s.srt"]), row(&["b.srt", "s.srt"]), row(&[])];
        for (from, path, to, why) in [
            (Some(0), "s.srt", Target::Row(1), HAS),
            (Some(0), "a.srt", chip(1, "s.srt"), HAS),
            (Some(0), "s.srt", chip(1, "b.srt"), HAS),
            (Some(0), "a.srt", Target::Row(2), LOCKED),
            (Some(2), "a.srt", Target::Row(0), LOCKED),
            (Some(0), "a.srt", Target::Row(9), LOCKED),
            (Some(1), "a.srt", Target::Row(0), GONE),
        ] {
            assert_eq!(apply(&mut rows, Some(2), from, path, to.clone()), Err(why), "{path} {to:?}");
        }
        assert_eq!(files(&rows[0]), ["a.srt", "s.srt"]);
        assert_eq!(files(&rows[1]), ["b.srt", "s.srt"]);
        assert_eq!(apply(&mut rows, None, Some(0), "a.srt", Target::Row(0)), Ok(Moved::default()));
    }

    #[test]
    fn one_row_burns_one_subtitle() {
        let mut rows = [row(&["a.srt"]), row(&["b.srt"])];
        rows[0].0.media.tracks[0].burn = true;
        rows[1].0.media.tracks[0].burn = true;
        apply(&mut rows, None, Some(0), "a.srt", Target::Row(1)).unwrap();
        assert_eq!(rows[1].0.media.tracks.iter().filter(|t| t.burn).count(), 1);
    }

    #[test]
    fn no_file_is_lost_or_duplicated() {
        let all: Vec<String> = (0..12).map(|i| format!("{i}.{}", if i % 2 == 0 { "srt" } else { "ac3" })).collect();
        let mut rows: Vec<Row> = all[..10].chunks(2).map(|f| row(&f.iter().map(String::as_str).collect::<Vec<_>>())).collect();
        rows.push(row(&[]));
        let mut unused: Vec<String> = all[10..].to_vec();
        let mut seed = 1u64;
        let mut random = |n: usize| {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            (seed >> 33) as usize % n
        };
        for _ in 0..5000 {
            let path = all[random(all.len())].clone();
            let from = rows.iter().position(|r| files(r).contains(&path)).map(|i| i as u64);
            let id = random(rows.len()) as u64;
            let to = match random(4) {
                0 => Target::Unused,
                1 => Target::Row(id),
                _ => files(&rows[id as usize]).first().map_or(Target::Row(id), |f| chip(id, f)),
            };
            let Ok(done) = apply(&mut rows, Some(3), from, &path, to) else { continue };
            if let Some(off) = done.off {
                unused.push(off.display().to_string());
            }
            // a read that fails changes nothing
            if let Some(id) = done.read.filter(|_| random(3) > 0) {
                unused.retain(|u| *u != path);
                let (job, pairs) = &mut rows[id as usize];
                let pair = Pair { path: path.clone().into(), how: How::Hand, length: 7.0, fine: false };
                if attach(job, pairs, done.replaces.as_deref(), track(&path), pair) {
                    unused.push(done.replaces.unwrap().display().to_string());
                }
            }
            let mut now: Vec<String> = rows.iter().flat_map(files).chain(unused.clone()).collect();
            now.sort();
            let mut want = all.clone();
            want.sort();
            assert_eq!(now, want);
        }
    }

    #[test]
    fn pairing_in_order() {
        let paths = |n: &[&str]| n.iter().map(PathBuf::from).collect::<Vec<_>>();
        let [a, b, c, d] = ["ep10.mkv", "ep1.mkv", "ep2.mkv", "ep3.mkv"].map(Path::new);
        let rows = [(a, true, false), (b, true, false), (c, true, false), (d, true, true), (b, true, false)];
        let got = in_order(&rows, &paths(&["s10.srt", "s2.srt", "s1.srt"]));
        let want = [("ep1.mkv", "s1.srt"), ("ep2.mkv", "s2.srt"), ("ep10.mkv", "s10.srt")];
        assert_eq!(got, Some(want.map(|(v, f)| (v.into(), f.into())).to_vec()));
        assert_eq!(in_order(&rows, &paths(&["a.srt"])), None);
        assert_eq!(in_order(&rows, &[]), None);
        assert_eq!(in_order(&[(a, false, false)], &paths(&["a.srt"])), None);
    }

    #[test]
    fn names_are_cut_around_the_episode() {
        assert_eq!(cut("Show - 03.srt", 20), "Show - 03.srt");
        assert_eq!(cut("[Grp] Show - 03 (1080p).mkv", 21), "Show - 03 (1080p).mkv");
        assert_eq!(cut("[Grp] Kaze no Uta - 07 (1080p).mkv", 16), "Kaze no\u{2026}07\u{2026}.mkv");
        // no number: the middle goes
        assert_eq!(cut("[Grp]Show - 03 [1080p] [ABCD1234].mkv", 40), "[Grp]Show - 03 [1080p] [ABCD1234].mkv");
        assert_eq!(cut("[Grp][Title][03] [1080p].mkv", 40), "[Grp][Title][03] [1080p].mkv");
        assert_eq!(cut("abcdefghijklmnopqrstuvwxyz.srt", 13), "abcdef\u{2026}yz.srt");
        for name in [
            "A very long show name that goes on - 03.por.srt",
            "[Group] A very long show name - 03 [1080p][ABCD1234].mkv",
            "Show S01E03 The one with the very long episode title.srt",
        ] {
            for max in [16, 24, 32] {
                let got = cut(name, max);
                assert!(got.contains("03"), "{got}");
                assert!(got.chars().count() <= max, "{got}");
                assert!(got.ends_with(&name[name.len() - 3..]), "{got}");
            }
        }
    }

    #[test]
    fn what_a_row_says() {
        let pair = |how, fine| Pair { path: "a.srt".into(), how, length: 0., fine };
        assert_eq!(status(&[], &[], &[]), (String::new(), false));
        assert_eq!(status(&[pair(How::Name, false), pair(How::Name, false)], &[], &[]).0, "same name");
        assert_eq!(status(&[pair(How::Episode, false), pair(How::Doubtful, true)], &[], &[]).0, "same episode, by hand");
        assert_eq!(status(&[], &[Problem::Unsure(How::Doubtful)], &[]), ("names differ".into(), true));
        let missing = [Problem::Missing(Kind::Subtitle, "por".into())];
        assert_eq!(status(&[], &missing, &[]), ("missing subtitle (por)".into(), true));
        let each = [(Kind::Audio, vec![Problem::Length(190.)]), (Kind::Subtitle, vec![Problem::Unsure(How::Doubtful)])];
        let found = [Problem::Length(190.), Problem::Unsure(How::Doubtful)];
        assert_eq!(status(&[], &found, &each).0, "audio 3:10 longer, subtitle: names differ");
    }

    #[test]
    fn what_the_page_says_with_nothing_to_check() {
        assert_eq!(verdict(50, 0, true, true), "All 50 files are matched");
        assert_eq!(verdict(50, 0, true, false), "Nothing to check");
        assert_eq!(verdict(50, 2, true, true), "Nothing to check \u{b7} 2 videos have no extra files");
        assert_eq!(verdict(50, 50, false, true), "Nothing to check");
    }
}
