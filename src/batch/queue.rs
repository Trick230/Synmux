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
    let mut seen: Vec<Key> = vec![];
    tracks
        .iter()
        .map(|t| {
            if t.file.is_some() {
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

/// "Apply to all": `to` keeps a track iff `from` keeps one with the same key; the flags, each audio track's own
/// format and each subtitle track's burn-in are copied (a track with no match keeps its own). External tracks of
/// `to` are left alone, but for a burn-in that a matching track takes over: only one track is burned.
pub fn apply_to_all(from: &Job, to: &mut Job) {
    let src = keys(&from.media.tracks);
    let kept: Vec<Key> = src.iter().zip(&from.media.tracks).filter(|(_, t)| t.keep).filter_map(|(k, _)| k.clone()).collect();
    let own = keys(&to.media.tracks);
    let mut burned = None;
    for (i, (k, t)) in own.into_iter().zip(to.media.tracks.iter_mut()).enumerate() {
        if let Some(k) = k {
            t.keep = kept.contains(&k);
            if let Some(f) = src.iter().position(|s| s.as_ref() == Some(&k)) {
                t.audio = from.media.tracks[f].audio;
                t.burn = from.media.tracks[f].burn;
                burned = burned.or(t.burn.then_some(i));
            }
        }
    }
    if let Some(n) = burned {
        for (i, t) in to.media.tracks.iter_mut().enumerate() {
            t.burn = i == n;
        }
    }
    to.keep_chapters = from.keep_chapters;
    to.keep_attachments = from.keep_attachments;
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
        }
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
