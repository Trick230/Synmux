// The list's rules, without any GUI: which sources a Start runs, which video an extra file belongs
// to, and "Apply to all".
use std::path::Path;

use crate::media::files;
use crate::media::model::{Job, Kind, State, Track};

/// What a Start runs: the sources that are waiting, failed or cancelled; when every one is done,
/// all again. `None`: not readable (no job), never run.
pub fn runnable(states: &[Option<&State>]) -> Vec<usize> {
    let pick = |f: fn(&State) -> bool| -> Vec<usize> {
        states.iter().enumerate().filter(|(_, s)| s.is_some_and(f)).map(|(i, _)| i).collect()
    };
    let todo = pick(|s| matches!(s, State::Waiting | State::Failed { .. } | State::Cancelled));
    if todo.is_empty() {
        pick(|s| matches!(s, State::Done { .. }))
    } else {
        todo
    }
}

/// What a watch queues when it is turned on: as `runnable`, but never a source that is done.
pub fn watchable(states: &[Option<&State>]) -> Vec<usize> {
    let waits = |s: &State| matches!(s, State::Waiting | State::Failed { .. } | State::Cancelled);
    states.iter().enumerate().filter(|(_, s)| s.is_some_and(waits)).map(|(i, _)| i).collect()
}

/// What "Retry failed" queues.
pub fn failed(states: &[Option<&State>]) -> Vec<usize> {
    states.iter().enumerate().filter(|(_, s)| matches!(s, Some(State::Failed { .. }))).map(|(i, _)| i).collect()
}

/// Moves the picked rows one place up or down, as far as the end; their order stays. The pinned rows keep
/// their places and are passed over. A row passes only one it is `together` with.
pub fn step_rows<T>(rows: &mut Vec<T>, picked: impl Fn(&T) -> bool, pinned: impl Fn(&T) -> bool, together: impl Fn(&T, &T) -> bool, up: bool) {
    let (mut free, stay) = take_pinned(rows, pinned);
    if !up {
        free.reverse();
    }
    for i in 1..free.len() {
        if picked(&free[i]) && !picked(&free[i - 1]) && together(&free[i - 1], &free[i]) {
            free.swap(i - 1, i);
        }
    }
    if !up {
        free.reverse();
    }
    put_back(&mut free, stay);
    *rows = free;
}

/// A drag of the row at `from` onto the one at `to`: the picked rows go there together, below it when dragged
/// down and above it when dragged up. The pinned rows keep their places.
pub fn drop_rows<T>(rows: &mut Vec<T>, picked: impl Fn(&T) -> bool, pinned: impl Fn(&T) -> bool, from: usize, to: usize) {
    if from >= rows.len() || to >= rows.len() || picked(&rows[to]) {
        return;
    }
    // the place among the rows that neither move nor are pinned
    let end = to + usize::from(from < to);
    let on_pinned = pinned(&rows[to]);
    let mut at = rows[..end].iter().filter(|r| !picked(r) && !pinned(r)).count();
    let slots = rows[..to].iter().filter(|r| !pinned(r)).count();
    let (free, stay) = take_pinned(rows, pinned);
    let (moved, mut free): (Vec<T>, Vec<T>) = free.into_iter().partition(|r| picked(r));
    // onto a pinned row nothing has to give way to it, so the others move round it
    if on_pinned {
        at = if from < to { slots } else { slots.saturating_sub(moved.len()) }.min(free.len());
    }
    free.splice(at..at, moved);
    put_back(&mut free, stay);
    *rows = free;
}

/// The first row from `at` on that is not hidden, else the nearest one before it.
pub fn next_shown(hidden: &[bool], at: usize) -> Option<usize> {
    (at..hidden.len()).chain((0..at.min(hidden.len())).rev()).find(|&i| !hidden[i])
}

/// Puts the rows of one key together, the groups in the order each first appears and the rows of each in the
/// order they had. The pinned rows keep their places.
pub fn regroup<T, K: PartialEq>(rows: &mut Vec<T>, key: impl Fn(&T) -> K, pinned: impl Fn(&T) -> bool) {
    let (free, stay) = take_pinned(rows, pinned);
    let mut groups: Vec<(K, Vec<T>)> = vec![];
    for r in free {
        let k = key(&r);
        match groups.iter_mut().find(|g| g.0 == k) {
            Some(g) => g.1.push(r),
            None => groups.push((k, vec![r])),
        }
    }
    rows.extend(groups.into_iter().flat_map(|g| g.1));
    put_back(rows, stay);
}

/// The other rows, and the pinned ones with their places.
fn take_pinned<T>(rows: &mut Vec<T>, pinned: impl Fn(&T) -> bool) -> (Vec<T>, Vec<(usize, T)>) {
    let (mut free, mut stay) = (vec![], vec![]);
    for (i, r) in rows.drain(..).enumerate() {
        if pinned(&r) {
            stay.push((i, r));
        } else {
            free.push(r);
        }
    }
    (free, stay)
}

fn put_back<T>(rows: &mut Vec<T>, stay: Vec<(usize, T)>) {
    for (i, r) in stay {
        rows.insert(i, r);
    }
}

/// Whether the file lies directly in `dir`.
pub fn lies_in(path: &Path, dir: &Path) -> bool {
    std::path::absolute(path).ok().as_deref().and_then(Path::parent).is_some_and(|p| files::same_path(p, dir))
}

/// Whether a listed source keeps a watch of `dir` from being turned on: one directly in it that is not done.
pub fn in_the_way<'a>(mut sources: impl Iterator<Item = (&'a Path, &'a State)>, dir: &Path) -> bool {
    sources.any(|(p, s)| !matches!(s, State::Done { .. }) && lies_in(p, dir))
}

pub(super) type Key = (Kind, String, usize);

/// Each own track's (kind, language, ordinal within that kind and language); None for external ones.
pub(super) fn keys(tracks: &[Track]) -> Vec<Option<Key>> {
    keys_of(tracks, false)
}

/// As `keys`, for the external tracks, counted among themselves; None for own ones.
pub(super) fn extra_keys(tracks: &[Track]) -> Vec<Option<Key>> {
    keys_of(tracks, true)
}

fn keys_of(tracks: &[Track], external: bool) -> Vec<Option<Key>> {
    let mut seen: Vec<Key> = vec![];
    tracks
        .iter()
        .map(|t| {
            if t.file.is_some() != external {
                return None;
            }
            let ordinal = match seen.iter_mut().find(|k| k.0 == t.kind && k.1 == t.lang) {
                Some(k) => {
                    k.2 += 1;
                    k.2
                }
                None => {
                    seen.push((t.kind, t.lang.clone(), 0));
                    0
                }
            };
            Some((t.kind, t.lang.clone(), ordinal))
        })
        .collect()
}

/// What matches a track of one job with one of another: own with own, external with external.
fn matches(tracks: &[Track]) -> Vec<(bool, Key)> {
    keys(tracks).into_iter().zip(extra_keys(tracks)).filter_map(|(own, extra)| own.map(|k| (false, k)).or(extra.map(|k| (true, k)))).collect()
}

/// `of`'s order for `to`; None when the two do not have the same tracks by key.
fn same_order(of: &Job, to: &Job) -> Option<Vec<usize>> {
    let (src, dst) = (matches(&of.media.tracks), matches(&to.media.tracks));
    if src.len() != dst.len() {
        return None;
    }
    let order: Vec<usize> = of.track_order().into_iter().map(|i| dst.iter().position(|k| *k == src[i])).collect::<Option<_>>()?;
    Some(if order.iter().enumerate().all(|(k, &i)| k == i) { Vec::new() } else { order })
}

/// For a track `f` that is off by default in `job`: the one of its kind that was turned on, which is what turned it
/// off; `was_off`: whether that track was off before.
fn turned_on(job: &Job, f: usize, was_off: impl Fn(usize) -> bool) -> Option<usize> {
    let off = job.media.tracks.get(f).filter(|t| !t.default)?;
    (0..job.media.tracks.len()).find(|&j| job.media.tracks[j].kind == off.kind && job.media.tracks[j].default && was_off(j))
}

/// "Apply to all": `to` keeps a track of its own iff `from` keeps one with the same key; each matching track, own or
/// external, takes the keep, the audio format and the name and flags that were changed, and an own one the burn-in
/// (a track with no match keeps its own, but only one track is burned). External tracks of a kind and language are
/// left alone where the two rows have not as many of them, and a row that burns an external track keeps which of
/// them it keeps. The order goes where the keys are the same, and the missing attachments are added; not the
/// chapters file, not the trim.
pub fn apply_to_all(from: &Job, to: &mut Job) {
    let src = matches(&from.media.tracks);
    let dst = matches(&to.media.tracks);
    let count = |all: &[(bool, Key)], k: &Key| all.iter().filter(|x| x.0 && (&x.1 .0, &x.1 .1) == (&k.0, &k.1)).count();
    let taken = |k: &(bool, Key)| !k.0 || count(&src, &k.1) == count(&dst, &k.1);
    let burns_external = to.media.tracks.iter().any(|t| t.file.is_some() && t.burn);
    let mut burned = None;
    for (i, k) in dst.iter().enumerate() {
        let Some(f) = src.iter().position(|s| s == k).filter(|_| taken(k)) else {
            to.media.tracks[i].keep &= k.0;
            continue;
        };
        let new = &from.media.tracks[f];
        let t = &mut to.media.tracks[i];
        t.audio = new.audio;
        if !(k.0 && burns_external) {
            t.keep = new.keep;
        }
        // an external track keeps its own burn-in
        if !k.0 {
            t.burn = new.burn;
            burned = burned.or(new.burn.then_some(i));
        }
        if let Some((title, default, forced)) = from.edits.was.get(&f) {
            if &new.title != title {
                to.set_title(i, &new.title);
            }
            // turned off only because another was turned on: not where that one is missing
            let on = turned_on(from, f, |j| from.edits.was.get(&j).is_some_and(|w| !w.1));
            if new.default != *default && on.is_none_or(|j| dst.contains(&src[j]) && taken(&src[j])) {
                to.set_default(i, new.default);
            }
            if new.forced != *forced {
                to.set_forced(i, new.forced);
            }
        }
    }
    if let Some(n) = burned {
        for (i, t) in to.media.tracks.iter_mut().enumerate() {
            t.burn = i == n;
        }
    }
    if let Some(order) = same_order(from, to) {
        to.edits.order = order;
    }
    for p in &from.edits.attach {
        if !to.edits.attach.contains(p) {
            to.edits.attach.push(p.clone());
        }
    }
    to.keep_chapters = from.keep_chapters;
    to.keep_attachments = from.keep_attachments;
}

/// With several selected: what changed from `before` to `after` (the main job, with the same tracks) goes to the
/// matching tracks of `to`. Keys are those of before the change. Attachments added or removed go too, and so
/// does keeping the source's chapters or attachments.
pub fn apply_changes(before: &Job, after: &Job, to: &mut Job) {
    if after.keep_chapters != before.keep_chapters {
        to.keep_chapters = after.keep_chapters;
    }
    if after.keep_attachments != before.keep_attachments {
        to.keep_attachments = after.keep_attachments;
    }
    let src = matches(&before.media.tracks);
    let dst = matches(&to.media.tracks);
    for (i, k) in dst.iter().enumerate() {
        let Some(f) = src.iter().position(|s| s == k) else { continue };
        let (old, Some(new)) = (&before.media.tracks[f], after.media.tracks.get(f)) else { continue };
        if new.keep != old.keep {
            to.media.tracks[i].keep = new.keep;
        }
        if new.audio != old.audio {
            to.media.tracks[i].audio = new.audio;
        }
        // only an external track's language can be changed
        if k.0 && new.lang != old.lang {
            to.media.tracks[i].lang = new.lang.clone();
        }
        if new.burn != old.burn {
            if new.burn {
                to.media.tracks.iter_mut().for_each(|t| t.burn = false);
            }
            to.media.tracks[i].burn = new.burn;
        }
        if new.title != old.title {
            to.set_title(i, &new.title);
        }
        // as in "Apply to all"
        let on = turned_on(after, f, |j| before.media.tracks.get(j).is_some_and(|t| !t.default));
        if new.default != old.default && on.is_none_or(|j| src.get(j).is_some_and(|k| dst.contains(k))) {
            to.set_default(i, new.default);
        }
        if new.forced != old.forced {
            to.set_forced(i, new.forced);
        }
    }
    if after.track_order() != before.track_order() {
        // by the keys as they are now: a matched external track has taken the new language
        if let Some(order) = same_order(after, to) {
            to.edits.order = order;
        }
    }
    to.edits.attach.retain(|p| after.edits.attach.contains(p) || !before.edits.attach.contains(p));
    for p in &after.edits.attach {
        if !before.edits.attach.contains(p) && !to.edits.attach.contains(p) {
            to.edits.attach.push(p.clone());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use std::time::Instant;
    use crate::media::model::{AudioCodec, AudioPick, Media, RateMode};

    fn track(kind: Kind, lang: &str, keep: bool, file: Option<&str>) -> Track {
        Track {
            kind,
            index: 0,
            mkv_id: None,
            file: file.map(PathBuf::from),
            codec: String::new(),
            lang: lang.into(),
            title: String::new(),
            channels: 0,
            hz: 0,
            bits16: false,
            default: false,
            forced: false,
            video: None,
            duration: 0.0,
            keep,
            audio: None,
            burn: false,
        }
    }

    fn job(tracks: Vec<Track>, chapters: bool) -> Job {
        Job {
            media: Media {
                path: PathBuf::from("a.mkv"),
                matroska: true,
                duration: 0.,
                start: 0.,
                tracks,
                attachments: 0,
                chapters: 0,
            },
            keep_chapters: chapters,
            keep_attachments: chapters,
            trim: None,
            edits: Default::default(),
        }
    }

    #[test]
    fn track_edits_go_to_the_matching_tracks_of_another_job() {
        let tracks = |second: &str| {
            vec![
                track(Kind::Video, "und", true, None),
                track(Kind::Audio, "jpn", true, None),
                track(Kind::Audio, second, true, None),
                track(Kind::Subtitle, "eng", true, Some("x.srt")),
            ]
        };
        let before = job(tracks("eng"), true);
        let mut after = before.clone();
        after.set_title(1, "Original");
        after.set_forced(3, true);
        after.media.tracks[3].lang = "por".into();
        after.move_track(2, 1);
        after.edits.attach = vec!["f.ttf".into()];
        after.edits.chapters = Some("c.txt".into());
        after.trim = Some((1.0, 2.0));
        let mut to = job(tracks("eng"), true);
        to.set_title(2, "Kept");
        to.edits.attach = vec!["g.ttf".into()];
        apply_changes(&before, &after, &mut to);
        assert_eq!((to.media.tracks[1].title.as_str(), to.media.tracks[2].title.as_str()), ("Original", "Kept"));
        assert_eq!((to.media.tracks[3].forced, to.media.tracks[3].lang.as_str()), (true, "por"));
        assert_eq!(to.track_order(), [0, 2, 1, 3]);
        assert_eq!(to.edits.attach, [PathBuf::from("g.ttf"), PathBuf::from("f.ttf")]);
        assert_eq!((to.edits.chapters.clone(), to.trim), (None, None));

        // other tracks: no order, and nothing for a track with no match
        let mut other = job(tracks("ger"), true);
        apply_changes(&before, &after, &mut other);
        assert!(other.edits.order.is_empty() && other.media.tracks[2].title.is_empty());
        assert_eq!(other.media.tracks[1].title, "Original");

        // "Apply to all" carries the same, and leaves chapters file and trim alone
        let mut all = job(tracks("eng"), true);
        all.media.tracks[3].lang = "por".into();
        apply_to_all(&after, &mut all);
        assert_eq!((all.media.tracks[1].title.as_str(), all.media.tracks[3].forced), ("Original", true));
        assert_eq!(all.track_order(), [0, 2, 1, 3]);
        assert_eq!(all.edits.attach, after.edits.attach);
        assert_eq!((all.edits.chapters.clone(), all.trim), (None, None));
    }

    #[test]
    fn apply_to_all_is_careful_with_what_it_cannot_match() {
        let ext = |lang| track(Kind::Subtitle, lang, true, Some("x.srt"));
        let audio = |lang| track(Kind::Audio, lang, true, None);
        let mut from = job(vec![audio("jpn"), audio("eng"), ext("por"), ext("por"), ext("ger")], true);
        from.media.tracks[0].default = true;
        from.media.tracks[2].keep = false;
        from.media.tracks[4].keep = false;
        from.edits.attach = vec!["f.ttf".into()];
        from.set_default(1, true);
        // no eng audio to turn on: jpn stays the default; one por external against two: skipped
        let mut to = job(vec![audio("jpn"), ext("por"), ext("ger")], true);
        to.media.tracks[0].default = true;
        to.edits.attach = vec!["g.ttf".into()];
        apply_to_all(&from, &mut to);
        assert!(to.media.tracks[0].default);
        assert_eq!(to.media.tracks.iter().map(|t| t.keep).collect::<Vec<_>>(), [true, true, false]);
        assert_eq!(to.edits.attach, [PathBuf::from("g.ttf"), PathBuf::from("f.ttf")]);
        // a row that burns an external keeps which of them it keeps
        let mut burns = job(vec![audio("jpn"), ext("ger")], true);
        burns.media.tracks[1].burn = true;
        apply_to_all(&from, &mut burns);
        assert!(burns.media.tracks[1].keep && burns.media.tracks[1].burn);
        // several selected: the same default rule
        let mut before = from.clone();
        before.media.tracks[0].default = true;
        before.media.tracks[1].default = false;
        let mut lone = job(vec![audio("jpn")], true);
        lone.media.tracks[0].default = true;
        apply_changes(&before, &from, &mut lone);
        assert!(lone.media.tracks[0].default);
    }

    #[test]
    fn start_runs_what_is_not_done() {
        let done = State::Done { output: PathBuf::new(), seconds: 1, note: String::new() };
        let failed = State::Failed { error: String::new() };
        let s = [Some(&done), Some(&State::Waiting), None, Some(&failed), Some(&State::Cancelled)];
        assert_eq!(runnable(&s), vec![1, 3, 4]);
    }

    #[test]
    fn start_runs_all_again_when_every_one_is_done() {
        let done = State::Done { output: PathBuf::new(), seconds: 1, note: String::new() };
        assert_eq!(runnable(&[Some(&done), None, Some(&done)]), vec![0, 2]);
        assert!(runnable(&[None]).is_empty());
        assert!(runnable(&[]).is_empty());
    }

    #[test]
    fn a_watch_queues_what_is_not_done() {
        let done = State::Done { output: PathBuf::new(), seconds: 1, note: String::new() };
        let failed = State::Failed { error: String::new() };
        assert_eq!(watchable(&[Some(&done), Some(&State::Waiting), None, Some(&failed), Some(&State::Cancelled)]), [1, 3, 4]);
        assert!(watchable(&[Some(&done)]).is_empty());
    }

    #[test]
    fn a_source_of_the_folder_keeps_a_watch_off() {
        let done = State::Done { output: PathBuf::new(), seconds: 1, note: String::new() };
        let dir = std::path::absolute("in").unwrap();
        let (own, deeper) = (dir.join("a.mkv"), dir.join("sub").join("a.mkv"));
        assert!(lies_in(&own, &dir) && lies_in(Path::new("in/a.mkv"), &dir) && !lies_in(&deeper, &dir));
        let blocks = |path: &Path, state: &State| in_the_way([(path, state)].into_iter(), &dir);
        assert!(blocks(&own, &State::Waiting) && blocks(&own, &State::Cancelled));
        assert!(!blocks(&own, &done) && !blocks(&deeper, &State::Waiting));
    }

    #[test]
    fn a_running_source_is_not_run_again() {
        let running = State::Running { stage: String::new(), progress: 0., fps: 0., left: None, started: Instant::now() };
        assert!(runnable(&[Some(&running)]).is_empty());
    }

    #[test]
    fn apply_to_all_follows_kind_language_and_ordinal() {
        let mut from = job(
            vec![
                track(Kind::Video, "und", true, None),
                track(Kind::Audio, "jpn", true, None),
                track(Kind::Audio, "jpn", false, None),
                track(Kind::Subtitle, "eng", true, None),
            ],
            false,
        );
        let own = |codec, number| AudioPick { codec, rate: Some(RateMode::Cbr), number, bits: 0 };
        from.media.tracks[1].audio = Some(own(AudioCodec::Opus, 128));
        from.media.tracks[2].audio = Some(own(AudioCodec::Aac, 192));
        let mut to = job(
            vec![
                track(Kind::Video, "und", false, None),
                track(Kind::Audio, "eng", true, None),
                track(Kind::Audio, "jpn", false, None),
                track(Kind::Audio, "jpn", true, None),
                track(Kind::Audio, "jpn", true, None),
                track(Kind::Subtitle, "eng", false, Some("x.srt")),
                track(Kind::Subtitle, "eng", false, None),
            ],
            true,
        );
        to.media.tracks[1].audio = Some(own(AudioCodec::Aac, 96));
        to.media.tracks[4].audio = Some(own(AudioCodec::Aac, 96));
        apply_to_all(&from, &mut to);
        let keep: Vec<bool> = to.media.tracks.iter().map(|t| t.keep).collect();
        // video kept; eng audio absent in `from`; first jpn kept, second not, third has no match;
        // the external subtitle is left alone; the own eng subtitle is kept
        assert_eq!(keep, vec![true, false, true, false, false, false, true]);
        // own formats follow the matching track; a track with no match keeps its own
        let got: Vec<_> = to.media.tracks.iter().map(|t| t.audio).collect();
        let (opus, aac96) = (Some(own(AudioCodec::Opus, 128)), Some(own(AudioCodec::Aac, 96)));
        assert_eq!(got, vec![None, aac96, opus, Some(own(AudioCodec::Aac, 192)), aac96, None, None]);
        assert!(!to.keep_chapters && !to.keep_attachments);
    }

    #[test]
    fn apply_to_all_carries_the_one_burned_track() {
        let subs = |burned: &[usize]| {
            let mut j = job(
                vec![
                    track(Kind::Subtitle, "eng", true, Some("x.srt")),
                    track(Kind::Subtitle, "eng", true, None),
                    track(Kind::Subtitle, "por", true, None),
                ],
                false,
            );
            burned.iter().for_each(|&i| j.media.tracks[i].burn = true);
            j
        };
        let burned = |j: &Job| j.media.tracks.iter().map(|t| t.burn).collect::<Vec<_>>();
        // the matching track is burned and the external one gives way
        let mut to = subs(&[0]);
        apply_to_all(&subs(&[2]), &mut to);
        assert_eq!(burned(&to), [false, false, true]);
        // nothing matching is burned: the matches follow, the external one keeps its own
        let mut to = subs(&[0]);
        apply_to_all(&subs(&[]), &mut to);
        assert_eq!(burned(&to), [true, false, false]);
        let mut to = subs(&[1]);
        apply_to_all(&subs(&[0]), &mut to);
        assert_eq!(burned(&to), [false, false, false]);
        // a track with no match keeps its own
        let mut from = subs(&[]);
        from.media.tracks.truncate(2);
        let mut to = subs(&[2]);
        apply_to_all(&from, &mut to);
        assert_eq!(burned(&to), [false, false, true]);
    }

    /// The rows are letters; the capital ones are picked, `#` is pinned.
    fn stepped(rows: &str, up: bool) -> String {
        let mut r: Vec<char> = rows.chars().collect();
        step_rows(&mut r, |c| c.is_uppercase(), |c| *c == '#', |_, _| true, up);
        r.into_iter().collect()
    }

    /// The key of a row is its letter, either case; `#` is pinned.
    fn regrouped(rows: &str) -> String {
        let mut r: Vec<char> = rows.chars().collect();
        regroup(&mut r, |c| c.to_ascii_lowercase(), |c| *c == '#');
        r.into_iter().collect()
    }

    #[test]
    fn rows_are_grouped_by_key_in_order_of_first_appearance() {
        assert_eq!(regrouped("abAcBa"), "aAabBc");
        assert_eq!(regrouped("aAabBc"), "aAabBc");
        assert_eq!(regrouped("a#bA#B"), "a#Ab#B");
        assert_eq!(regrouped("#ba#"), "#ba#");
        assert_eq!(regrouped(""), "");
    }

    #[test]
    fn the_next_row_shown_is_below_or_else_above() {
        let hidden = [false, true, true, false, true];
        assert_eq!(next_shown(&hidden, 0), Some(0));
        assert_eq!(next_shown(&hidden, 1), Some(3));
        assert_eq!(next_shown(&hidden, 4), Some(3));
        assert_eq!(next_shown(&hidden, 5), Some(3));
        assert_eq!(next_shown(&[true, true], 1), None);
    }

    #[test]
    fn a_step_stays_inside_its_group() {
        let step = |rows: &str, up| {
            let mut r: Vec<char> = rows.chars().collect();
            let group = |c: &char| c.to_ascii_lowercase();
            step_rows(&mut r, |c| c.is_uppercase(), |c| *c == '#', |a, b| group(a) == group(b), up);
            r.into_iter().collect::<String>()
        };
        assert_eq!(step("aaBbb", true), "aaBbb");
        assert_eq!(step("aaBbb", false), "aabBb");
        assert_eq!(step("aAbb", false), "aAbb");
    }

    fn dropped(rows: &str, from: usize, to: usize) -> String {
        let mut r: Vec<char> = rows.chars().collect();
        drop_rows(&mut r, |c| c.is_uppercase(), |c| *c == '#', from, to);
        r.into_iter().collect()
    }

    #[test]
    fn picked_rows_step_and_stop_at_the_ends() {
        assert_eq!(stepped("abCd", true), "aCbd");
        assert_eq!(stepped("abCd", false), "abdC");
        assert_eq!(stepped("aBcD", true), "BaDc");
        assert_eq!(stepped("ABc", true), "ABc");
        assert_eq!(stepped("ABcD", true), "ABDc");
        assert_eq!(stepped("aBC", false), "aBC");
    }

    #[test]
    fn a_pinned_row_keeps_its_place() {
        assert_eq!(stepped("a#B", true), "B#a");
        assert_eq!(stepped("A#b", false), "b#A");
        assert_eq!(stepped("#A", true), "#A");
        assert_eq!(dropped("a#bC", 3, 0), "C#ab");
        assert_eq!(dropped("A#bc", 0, 1), "b#Ac");
        assert_eq!(dropped("a#bC", 3, 1), "C#ab");
    }

    #[test]
    fn a_drop_takes_the_picked_rows_together() {
        assert_eq!(dropped("Abcd", 0, 2), "bcAd");
        assert_eq!(dropped("abcD", 3, 1), "aDbc");
        assert_eq!(dropped("AbCd", 0, 3), "bdAC");
        assert_eq!(dropped("AbCd", 2, 1), "ACbd");
        assert_eq!(dropped("ABcd", 0, 1), "ABcd");
    }
}
