// The list's rules, without any GUI: which sources a Start runs, which video an extra file belongs
// to, and "Apply to all".
use std::path::{Path, PathBuf};

use crate::media::files;
use crate::media::model::{stem, Job, Kind, State, Track};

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

/// Whether the file lies directly in `dir`.
pub fn lies_in(path: &Path, dir: &Path) -> bool {
    std::path::absolute(path).ok().as_deref().and_then(Path::parent).is_some_and(|p| files::same_path(p, dir))
}

/// Whether a listed source keeps a watch of `dir` from being turned on: one directly in it that is not done.
pub fn in_the_way<'a>(mut sources: impl Iterator<Item = (&'a Path, &'a State)>, dir: &Path) -> bool {
    sources.any(|(p, s)| !matches!(s, State::Done { .. }) && lies_in(p, dir))
}

/// The listed video an extra file (audio or subtitles) goes with: the longest name that matches.
pub fn best_match(videos: &[PathBuf], extra: &Path) -> Option<usize> {
    videos.iter().enumerate().filter(|(_, v)| files::matches(v, extra)).max_by_key(|(_, v)| stem(v).len()).map(|(i, _)| i)
}

type Key = (Kind, String, usize);

/// Each own track's (kind, language, ordinal within that kind and language); None for external ones.
fn keys(tracks: &[Track]) -> Vec<Option<Key>> {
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
    fn the_longest_matching_name_wins() {
        let videos = [PathBuf::from("d/Show.mkv"), PathBuf::from("d/Show - 01.mkv"), PathBuf::from("d/Show - 02.mkv")];
        assert_eq!(best_match(&videos, Path::new("d/Show - 01.eng.srt")), Some(1));
        assert_eq!(best_match(&videos, Path::new("d/Other.eng.srt")), None);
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
}
