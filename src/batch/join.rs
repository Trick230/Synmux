// The rules of joining matching parts into one file without re-encoding. Pure: nothing is run.
use std::path::Path;

use crate::convert::retime;
use crate::media::model::{stem, Kind, Media, Track};

/// The name of the result: "FIRST (joined).mkv".
pub fn result_name(first: &Path) -> String {
    format!("{} (joined).mkv", stem(first))
}

fn kind_name(k: Kind) -> &'static str {
    match k {
        Kind::Video => "video",
        Kind::Audio => "audio",
        Kind::Subtitle => "subtitles",
    }
}

/// What differs between two video tracks, as "the part's, the first is the first's".
fn video_mismatch(a: &Track, b: &Track) -> Option<String> {
    let (Some(x), Some(y)) = (&a.video, &b.video) else { return None };
    let said = |part: String, first: String| Some(format!("{part}, the first is {first}"));
    let or_none = |s: &str| if s.is_empty() { "unnamed".to_string() } else { s.to_string() };
    if (x.width, x.height) != (y.width, y.height) {
        return said(format!("{}x{}", y.width, y.height), format!("{}x{}", x.width, x.height));
    }
    if x.profile != y.profile {
        return said(format!("profile {}", or_none(&y.profile)), or_none(&x.profile));
    }
    if x.pix_fmt != y.pix_fmt {
        return said(format!("pixel format {}", or_none(&y.pix_fmt)), or_none(&x.pix_fmt));
    }
    if x.fps != y.fps {
        let rate = |f: Option<(u32, u32)>| f.map_or("unknown".into(), |f| format!("{:.3}", f.0 as f64 / f.1 as f64));
        return said(format!("{} fps", rate(y.fps)), rate(x.fps));
    }
    if x.dar != y.dar {
        let shape = |d: Option<(u32, u32)>| d.map_or("square pixels".into(), |d| format!("{}:{}", d.0, d.1));
        return said(format!("aspect {}", shape(y.dar)), shape(x.dar));
    }
    if x.interlaced != y.interlaced {
        let scan = |i: bool| if i { "interlaced" } else { "progressive" }.to_string();
        return said(scan(y.interlaced), scan(x.interlaced));
    }
    if x.angle != y.angle {
        return said(format!("turned {} degrees", y.angle), x.angle.to_string());
    }
    let (c, d) = (&x.color, &y.color);
    if (c.primaries, c.transfer, c.matrix, c.full_range, c.rgb) != (d.primaries, d.transfer, d.matrix, d.full_range, d.rgb) {
        return Some("the colours are not the first's (primaries, transfer, matrix or range)".into());
    }
    if (x.dovi_profile, x.dovi_compat) != (y.dovi_profile, y.dovi_compat) {
        return Some("Dolby Vision is not as in the first".into());
    }
    None
}

/// Why `part` cannot be appended to `first`, from what probing said; None: it can. `first` against itself says
/// whether it can be joined at all. Subtitle styles are only compared by the join itself.
pub fn mismatch(first: &Media, part: &Media) -> Option<String> {
    if !part.tracks.iter().any(|t| t.kind == Kind::Video) {
        return Some("it has no video".into());
    }
    for t in &part.tracks {
        if t.codec == "script" {
            return Some("a script cannot be joined".into());
        }
        if t.file.is_some() {
            return Some("tracks added from other files cannot be joined".into());
        }
        if t.codec == "flac" {
            return Some("FLAC sound cannot be joined: mkvmerge does not support it".into());
        }
        if t.mkv_id.is_none() {
            return Some(format!("mkvmerge cannot read its {} track", t.codec));
        }
    }
    if part.tracks.len() != first.tracks.len() {
        return Some(format!("{} tracks, the first has {}", part.tracks.len(), first.tracks.len()));
    }
    for (n, (a, b)) in first.tracks.iter().zip(&part.tracks).enumerate() {
        let n = n + 1;
        if a.kind != b.kind {
            return Some(format!("track {n} is {}, the first has {} there", kind_name(b.kind), kind_name(a.kind)));
        }
        if a.codec != b.codec {
            return Some(format!("{} is {}, the first is {}", kind_name(b.kind), b.codec, a.codec));
        }
        if a.lang != "und" && b.lang != "und" && a.lang != b.lang {
            return Some(format!("track {n} is in {}, the first's in {}", b.lang, a.lang));
        }
        match a.kind {
            Kind::Video => {
                if let Some(why) = video_mismatch(a, b) {
                    return Some(why);
                }
            }
            Kind::Audio => {
                if a.hz != b.hz {
                    return Some(format!("sound at {} Hz, the first at {} Hz", b.hz, a.hz));
                }
                if a.channels != b.channels {
                    return Some(format!("sound with {} channels, the first has {}", b.channels, a.channels));
                }
            }
            Kind::Subtitle => {}
        }
    }
    None
}

/// Whether the parts' HDR figures differ: the result is made, with the first's in its headers.
pub fn hdr_differs(first: &Media, part: &Media) -> bool {
    first.tracks.iter().zip(&part.tracks).any(|(a, b)| match (&a.video, &b.video) {
        (Some(x), Some(y)) => (&x.color.mastering, x.color.cll, x.hdr10plus) != (&y.color.mastering, y.color.cll, y.hdr10plus),
        _ => false,
    })
}

/// Where a part's tracks end, in its own times.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Ends {
    pub picture: f64,
    /// The latest sound end and one sound packet's length.
    pub sound: Option<(f64, f64)>,
    /// The latest end of all tracks, subtitles included.
    pub last: f64,
}

/// Where, in the previous part's times, the next part's first picture belongs: at the picture's end, unless the
/// sound would overlap the next part's by more than one packet. `lead`: how long before its first picture the next
/// part's sound starts; a packet or less (encoder priming) does not count.
pub fn seam(prev: &Ends, lead: f64) -> f64 {
    match prev.sound.map(|(end, packet)| (end + if lead > packet + 0.001 { lead } else { 0.0 }, packet)) {
        Some((end, packet)) if end - prev.picture > packet + 0.001 => end,
        _ => prev.picture,
    }
}

/// How far the next part is pulled back from where mkvmerge appends it (at the previous part's last end), for its
/// first picture to land at `seam(prev, lead)`. `first` and `earliest`: the next part's first picture and timestamp.
pub fn pull(prev: &Ends, first: f64, earliest: f64, lead: f64) -> f64 {
    prev.last + (first - earliest) - seam(prev, lead)
}

/// One chapter file of the parts' (mkvextract's XML, where the part's zero lands in the result): every atom in one
/// edition, without the UIDs, which parts may share. None: there is no chapter.
pub fn merge_chapters(parts: &[(String, f64)]) -> Option<String> {
    let mut atoms = String::new();
    for (xml, base) in parts {
        let Some(moved) = retime::chapters(xml, -base, f64::INFINITY) else { continue };
        let mut depth = 0;
        for line in moved.lines() {
            let t = line.trim();
            depth += usize::from(t == "<ChapterAtom>");
            if depth > 0 && !t.starts_with("<ChapterUID>") {
                atoms += line;
                atoms.push('\n');
            }
            depth -= usize::from(t == "</ChapterAtom>" && depth > 0);
        }
    }
    (!atoms.is_empty()).then(|| format!("<?xml version=\"1.0\"?>\n<Chapters>\n  <EditionEntry>\n{atoms}  </EditionEntry>\n</Chapters>\n"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::media::model::VideoInfo;

    fn track(kind: Kind, codec: &str) -> Track {
        let video = (kind == Kind::Video).then(|| VideoInfo { width: 1920, height: 1080, fps: Some((24000, 1001)), ..Default::default() });
        Track { kind, index: 0, mkv_id: Some(0), file: None, codec: codec.into(), lang: "und".into(), title: String::new(), channels: 2, hz: 48000, bits16: false, default: false, forced: false, video, duration: 0.0, keep: true, audio: None, burn: false }
    }

    fn media(tracks: Vec<Track>) -> Media {
        Media { path: "a.mkv".into(), matroska: true, duration: 4.0, start: 0.0, tracks, attachments: 0, chapters: 0 }
    }

    #[test]
    fn what_does_not_match_is_said() {
        let first = media(vec![track(Kind::Video, "h264"), track(Kind::Audio, "aac")]);
        assert_eq!(mismatch(&first, &first), None);
        let with = |change: &dyn Fn(&mut Media)| {
            let mut part = first.clone();
            change(&mut part);
            mismatch(&first, &part).unwrap()
        };
        fn video(m: &mut Media) -> &mut VideoInfo {
            m.tracks[0].video.as_mut().unwrap()
        }
        assert_eq!(with(&|m| (video(m).width, video(m).height) = (1280, 720)), "1280x720, the first is 1920x1080");
        assert_eq!(with(&|m| video(m).fps = Some((25, 1))), "25.000 fps, the first is 23.976");
        assert_eq!(with(&|m| video(m).pix_fmt = "yuv420p10le".into()), "pixel format yuv420p10le, the first is unnamed");
        assert!(with(&|m| video(m).color.transfer = Some(16)).starts_with("the colours"));
        assert!(with(&|m| video(m).dovi_profile = Some(8)).starts_with("Dolby Vision"));
        assert_eq!(with(&|m| video(m).angle = 90), "turned 90 degrees, the first is 0");
        assert_eq!(with(&|m| m.tracks[1].codec = "ac3".into()), "audio is ac3, the first is aac");
        assert_eq!(with(&|m| m.tracks[1].channels = 6), "sound with 6 channels, the first has 2");
        assert_eq!(with(&|m| m.tracks[1].kind = Kind::Subtitle), "track 2 is subtitles, the first has audio there");
        assert_eq!(with(&|m| m.tracks.truncate(1)), "1 tracks, the first has 2");
        assert!(with(&|m| m.tracks[1].codec = "flac".into()).starts_with("FLAC"));
        assert!(with(&|m| m.tracks[1].mkv_id = None).starts_with("mkvmerge cannot read"));
        // a language only one of them names is no mismatch
        let mut named = first.clone();
        named.tracks[1].lang = "eng".into();
        named.tracks[1].title = "Commentary".into();
        assert_eq!(mismatch(&first, &named), None);
    }

    #[test]
    fn sound_of_a_packet_is_pulled_over_and_longer_is_not() {
        let ends = |sound: f64| Ends { picture: 4.0, sound: Some((sound, 0.021)), last: sound.max(4.0) };
        assert_eq!(seam(&ends(4.015), 0.0), 4.0);
        assert_eq!(seam(&ends(3.0), 0.0), 4.0);
        assert_eq!(seam(&ends(4.5), 0.0), 4.5);
        // the next part's sound starting before its picture, and a priming packet
        assert_eq!(seam(&ends(4.0), 0.8), 4.8);
        assert_eq!(seam(&ends(4.015), 0.021), 4.0);
        assert!((pull(&ends(4.015), 0.0, -0.021, 0.021) - 0.036).abs() < 1e-9);
        // a subtitle past the end is pulled over too
        let past = Ends { last: 6.0, ..ends(4.0) };
        assert_eq!(pull(&past, 0.0, 0.0, 0.0), 2.0);
        assert_eq!(result_name(Path::new("d/Show 1.ts")), "Show 1 (joined).mkv");
    }

    #[test]
    fn chapters_are_moved_into_one_edition() {
        let xml = |uid: u32, name: &str| {
            format!("<?xml version=\"1.0\"?>\n<Chapters>\n  <EditionEntry>\n    <EditionUID>{uid}</EditionUID>\n    <ChapterAtom>\n      <ChapterTimeStart>00:00:00.000000000</ChapterTimeStart>\n      <ChapterUID>{uid}</ChapterUID>\n      <ChapterDisplay>\n        <ChapterString>{name}</ChapterString>\n      </ChapterDisplay>\n    </ChapterAtom>\n  </EditionEntry>\n</Chapters>\n")
        };
        let out = merge_chapters(&[(xml(1, "One"), 0.0), (xml(1, "Two"), 3.962)]).unwrap();
        assert_eq!((out.matches("<EditionEntry>").count(), out.matches("<ChapterAtom>").count()), (1, 2), "{out}");
        assert!(!out.contains("UID"), "{out}");
        assert!(out.find("00:00:00.000000000").unwrap() < out.find("00:00:03.962000000").unwrap(), "{out}");
        assert!(out.contains("One") && out.contains("Two"));
        assert_eq!(merge_chapters(&[]), None);
    }
}
