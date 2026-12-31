// The kept part of a trimmed job and the pure logic for finding it. No process is started here.
use std::io::BufRead;

use crate::media::model::Kind;

/// The kept part of one source. Times are seconds after the container's start.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Range {
    /// Where the kept part starts: the picture at about the asked time, else that time itself.
    pub start: f64,
    pub end: f64,
    /// `end` is where the file ends.
    pub to_end: bool,
    /// Seconds from the picture before the one at `start - held` to it.
    pub gap: f64,
    /// How long the picture on screen at `start` has been there; 0: one starts there.
    pub held: f64,
    /// The number of the picture at `start`, for IVTC and a user's script.
    pub first: u64,
    /// The container's start.
    pub origin: f64,
    /// The container seeks exactly.
    pub seeks: bool,
}

impl Range {
    /// The seconds a track is expected to give; 0: unknown. `own`: its DURATION tag, an end or only a length
    /// (0: none), so it never limits what is kept.
    pub fn expected(&self, own: f64) -> f64 {
        if own > 0.0 && own < self.end {
            (own - self.start).max(0.0)
        } else {
            self.length()
        }
    }

    pub fn length(&self) -> f64 {
        self.end - self.start
    }

    /// The seek for `t` seconds into the range and what to take off the times it gives: (position, offset).
    pub fn seek(&self, fps: (u32, u32), t: f64) -> (f64, f64) {
        let held = if t == 0.0 { self.held } else { 0.0 };
        let base = self.start + t - held;
        let lead = (0.4 * fps.1 as f64 / fps.0 as f64).min(self.gap / 2.0).min(base).max(0.0);
        (base - lead, held + lead)
    }

    /// The pictures to keep; None: all there are.
    pub fn frames(&self, fps: (u32, u32)) -> Option<u64> {
        (!self.to_end).then(|| ((self.length() * fps.0 as f64 / fps.1 as f64).round() as u64).max(1))
    }

    /// What an encoded sound track keeps; `external`: a file of its own, whose zero stays as it is.
    pub fn cut(&self, external: bool) -> Cut {
        Cut { start: self.start, end: (!self.to_end).then_some(self.end), origin: (!external && !self.seeks).then_some(self.origin) }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Cut {
    pub start: f64,
    pub end: Option<f64>,
    /// The container's start, when the source's own track has to be read with -copyts.
    pub origin: Option<f64>,
}

impl Cut {
    /// `af` with the cut after its first filter, the aresample that fills the start.
    pub fn filters(&self, af: &str) -> String {
        let (first, rest) = af.find(',').map_or((af, ""), |i| af.split_at(i));
        let zero = self.origin.map_or_else(String::new, |o| format!("asetpts=PTS-{o:.6}/TB,"));
        let end = self.end.map_or_else(String::new, |e| format!(":end={e:.6}"));
        // a start before the file's zero (pictures an edit list hides): silence until there
        let delay = if self.start < 0.0 { format!(",adelay=delays={:.0}:all=1", -self.start * 1000.0) } else { String::new() };
        format!("{zero}{first},atrim=start={:.6}{end},asetpts=PTS-STARTPTS{delay}{rest}", self.start.max(0.0))
    }
}

/// The asked range held against the file's length: (start, end, whether the end is the file's).
pub fn check(asked: (f64, f64), duration: f64) -> Result<(f64, f64, bool), &'static str> {
    let (start, end) = asked;
    if !start.is_finite() || !end.is_finite() || start < 0.0 {
        return Err("Trim: the start and the end must be times in the file");
    }
    if end <= start {
        return Err("Trim: the end must come after the start");
    }
    if duration <= 0.0 {
        return Err("Trim needs a file of known length");
    }
    if start >= duration {
        return Err("Trim: the start is past the end of the file");
    }
    if end.min(duration) - start < 1.0 {
        return Err("Trim: keep at least 1 second");
    }
    // the header rounds the length to a hundredth
    Ok((start, end.min(duration), end >= duration - 0.01))
}

fn container(said: &str) -> Option<&str> {
    said.lines().find_map(|l| l.strip_prefix("Input #0, ")).and_then(|l| l.split(',').next())
}

/// Whether ffmpeg's "Input #0" line in `said` names a container that seeks exactly.
pub fn seeks_exactly(said: &str) -> bool {
    matches!(container(said), Some("matroska" | "mov" | "flv" | "asf" | "avi"))
}

/// Whether it names MP4 or MOV.
pub fn mp4(said: &str) -> bool {
    container(said) == Some("mov")
}

/// How late the file starts where that is a delay of what is in it, in MP4 and Matroska: the first time of others
/// (MPEG-TS) says nothing, and mkvmerge takes it off too.
pub fn late_start(said: &str) -> f64 {
    let start = if matches!(container(said), Some("mov" | "matroska")) { crate::media::probe::parse_ffmpeg(said).start } else { 0.0 };
    if start > 0.001 { start } else { 0.0 }
}

/// Whether it names one whose times may jump: there ffmpeg counts from the streams it uses, not from the container.
pub fn discontinuous(said: &str) -> bool {
    matches!(container(said), Some("mpegts" | "mpeg"))
}

/// One copied packet as ffmpeg's framecrc lists it.
#[derive(Clone, Debug, PartialEq)]
pub struct Packet {
    /// Seconds, when it is shown and for how long.
    pub time: f64,
    pub duration: f64,
    pub key: bool,
    pub size: u64,
    pub crc: String,
    /// Decoded, then thrown away: an encoder's delay.
    pub discard: bool,
    /// No presentation time; `time` is the decoding one (MPEG-4 with B pictures in AVI), see `shown`.
    pub untimed: bool,
    pub dts: f64,
}

/// Sound without the packets that are only an encoder's delay, unless there is nothing else.
pub fn unprimed(mut packets: Vec<Packet>, kind: Kind) -> Vec<Packet> {
    if kind == Kind::Audio && packets.iter().any(|p| !p.discard) {
        packets.retain(|p| !p.discard);
    }
    packets
}

pub fn parse_packets(text: impl BufRead) -> Vec<Packet> {
    let (mut tb, mut out) = (None, Vec::new());
    for l in text.lines().map_while(Result::ok) {
        if let Some(t) = l.strip_prefix("#tb 0:") {
            tb = t.trim().split_once('/').and_then(|(n, d)| Some(n.parse::<f64>().ok()? / d.parse::<f64>().ok()?));
        } else if !l.starts_with('#') {
            let f: Vec<&str> = l.split(',').map(str::trim).collect();
            let (Some(tb), Some(pts)) = (tb, f.get(2).and_then(|p| p.parse::<i64>().ok())) else { continue };
            let flags = f.iter().find_map(|x| x.strip_prefix("F=0x")).and_then(|x| u32::from_str_radix(x, 16).ok()).unwrap_or(1);
            let untimed = pts == i64::MIN;
            let time = if untimed { f.get(1).and_then(|d| d.parse::<i64>().ok()).filter(|&d| d != i64::MIN) } else { Some(pts) };
            if let Some(time) = time {
                let number = |k: usize| f.get(k).and_then(|x| x.parse::<u64>().ok()).unwrap_or(0);
                let dts = f.get(1).and_then(|d| d.parse::<i64>().ok()).filter(|&d| d != i64::MIN).unwrap_or(time);
                out.push(Packet { time: time as f64 * tb, duration: number(3) as f64 * tb, key: flags & 1 != 0, size: number(4), crc: f.get(5).unwrap_or(&"").to_string(), discard: flags & 4 != 0, untimed, dts: dts as f64 * tb });
            }
        }
    }
    out
}

/// ffmpeg's framecrc of copied packets: each picture's time (seconds) and whether it is a key one.
pub fn parse_times(text: impl BufRead) -> Vec<(f64, bool)> {
    // no time, or a picture that is not shown
    parse_packets(text).into_iter().filter(|p| !p.discard && !p.untimed).map(|p| (p.time, p.key)).collect()
}

/// Gives MPEG-2's and MPEG-4's untimed pictures the time they are shown at. Those are reference pictures, and each
/// is shown when the next reference picture is decoded; the last one a picture after it is decoded.
pub fn shown(packets: &mut [Packet], one: f64) {
    let mut next = None;
    for p in packets.iter_mut().rev() {
        let reference = p.untimed || p.time > p.dts + 1e-6;
        if p.untimed {
            p.time = next.unwrap_or(p.dts + one);
        }
        if reference {
            next = Some(p.dts);
        }
    }
}

/// The bitstream filter that leaves only the picture's own data, the same in every container; None: it already is.
pub fn bare(codec: &str) -> Option<&'static str> {
    match codec {
        "h264" => Some("h264_mp4toannexb,filter_units=remove_types=6|7|8|9|12"),
        "hevc" => Some("hevc_mp4toannexb,filter_units=remove_types=32|33|34|35|38|39|40"),
        "av1" => Some("filter_units=remove_types=1|2|5"),
        "mpeg2video" => Some("filter_units=remove_types=178|179|181|184"),
        // mkvmerge puts the headers in the first packet
        "mpeg4" => Some("remove_extra"),
        _ => None,
    }
}

/// As `bare` for H.264, but only the pictures that others refer to, whatever the container says of them. The parameter
/// sets go last: they may change along the video, and telling the pictures apart takes the right ones.
pub const REFERENCES: &str = "h264_mp4toannexb,filter_units=remove_types=6|9|12,filter_units=discard=nonref,filter_units=remove_types=7|8";

/// Whether the packets start early enough to judge the time `asked`: a key picture at or before it.
pub fn reaches(packets: &[(f64, bool)], asked: f64) -> bool {
    packets.iter().any(|&(t, key)| key && t <= asked + 0.001)
}

/// Where a range asked to start at `asked` starts: (start, gap, held), as in `Range`. None: past the last picture.
pub fn place(packets: &[(f64, bool)], asked: f64, fps: (u32, u32)) -> Option<(f64, f64, f64)> {
    let one = fps.1 as f64 / fps.0 as f64;
    let gap = |at: f64| at - packets.iter().map(|p| p.0).filter(|&t| t < at - 0.0001).fold(f64::NEG_INFINITY, f64::max);
    let nearest = packets.iter().map(|p| p.0).min_by(|a, b| (a - asked).abs().total_cmp(&(b - asked).abs()))?;
    // the picture on screen then; None: before the first one, which fills the start as in an untrimmed job
    let shown = packets.iter().map(|p| p.0).filter(|&t| t <= asked + 0.0005).reduce(f64::max);
    let Some(shown) = shown else { return Some((asked, f64::INFINITY, 0.0)) };
    if (nearest - asked).abs() <= one + 1e-6 {
        Some((nearest, gap(nearest), 0.0))
    } else if packets.iter().any(|p| p.0 > asked) {
        Some((asked, gap(shown), asked - shown))
    } else {
        None
    }
}

/// The number of the picture `seconds` after the first one, moved back to a multiple of `group`.
pub fn number(seconds: f64, fps: (u32, u32), group: u64) -> u64 {
    let n = (seconds * fps.0 as f64 / fps.1 as f64).round().max(0.0) as u64;
    n / group.max(1) * group.max(1)
}

/// The packets (time, size) inside the range, with times from its start.
pub fn within(packets: Vec<(f64, u64)>, r: &Range) -> Vec<(f64, u64)> {
    let inside = packets.into_iter().map(|(t, size)| (t - r.origin - r.start, size));
    inside.filter(|&(t, _)| t >= -0.001 && (r.to_end || t < r.length() - 0.001)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const FPS: (u32, u32) = (25, 1);

    fn range() -> Range {
        Range { start: 10.0, end: 14.0, to_end: false, gap: 0.04, held: 0.0, first: 0, origin: 5.0, seeks: true }
    }

    #[test]
    fn the_asked_range_is_held_against_the_length() {
        assert_eq!(check((2.0, 8.0), 30.0), Ok((2.0, 8.0, false)));
        assert_eq!(check((2.0, 99.0), 30.0), Ok((2.0, 30.0, true)));
        assert_eq!(check((0.0, 29.995), 30.0), Ok((0.0, 29.995, true)));
        for bad in [(f64::NAN, 2.0), (0.0, f64::INFINITY), (-1.0, 2.0), (3.0, 3.0), (30.0, 40.0), (5.0, 5.5), (29.5, 40.0)] {
            assert!(check(bad, 30.0).is_err(), "{bad:?}");
        }
        assert!(check((0.0, 5.0), 0.0).is_err());
    }

    #[test]
    fn lead_frames_and_the_tracks_own_end() {
        let r = range();
        let near = |got: (f64, f64), at: f64, off: f64| assert!((got.0 - at).abs() < 1e-9 && (got.1 - off).abs() < 1e-9, "{got:?}");
        near(r.seek(FPS, 0.0), 9.984, 0.016);
        near(Range { gap: 0.02, ..r }.seek(FPS, 0.0), 9.99, 0.01);
        near(Range { start: 0.0, ..r }.seek(FPS, 0.0), 0.0, 0.0);
        near(Range { start: 0.0, ..r }.seek(FPS, 2.0), 1.984, 0.016);
        near(Range { held: 3.0, ..r }.seek(FPS, 0.0), 6.984, 3.016);
        assert_eq!(r.frames(FPS), Some(100));
        assert_eq!((r.expected(0.0), r.expected(20.0), r.expected(12.0), r.expected(7.0)), (4.0, 4.0, 2.0, 0.0));
        assert_eq!(number(9.9, (30000, 1001), 5), 295);
        assert_eq!(number(10.0, FPS, 1), 250);
    }

    #[test]
    fn sound_is_cut_after_its_first_filter() {
        assert_eq!(range().cut(false).origin, None);
        let cut = Range { seeks: false, ..range() }.cut(false);
        assert_eq!(
            cut.filters("aresample=async=1:first_pts=0,volume=2dB"),
            "asetpts=PTS-5.000000/TB,aresample=async=1:first_pts=0,atrim=start=10.000000:end=14.000000,asetpts=PTS-STARTPTS,volume=2dB"
        );
        let own = Range { to_end: true, ..range() }.cut(true);
        assert_eq!(own.filters("aresample=async=1"), "aresample=async=1,atrim=start=10.000000,asetpts=PTS-STARTPTS");
    }

    #[test]
    fn containers_that_seek_exactly() {
        for (name, exact) in [("matroska,webm", true), ("mov,mp4,m4a,3gp,3g2,mj2", true), ("avi", true), ("mpegts", false), ("mpeg", false), ("ogg", false), ("h264", false)] {
            assert_eq!(seeks_exactly(&format!("Input #0, {name}, from 'a':\n")), exact, "{name}");
        }
        assert!(!seeks_exactly(""));
    }

    #[test]
    fn packets_give_the_picture_and_the_gap_before_it() {
        let text = "#software: x\n#tb 0: 1/1000\n#media_type 0: video\n\
            0, 0, 1000, 40, 10, 0x1\n0, 40, 1120, 40, 10, 0x1, F=0x0\n0, 80, 1040, 40, 10, 0x1, F=0x0, S=1, 4\n\
            0, 120, 1080, 40, 10, 0x1, F=0x4\n0, 160, -9223372036854775808, 40, 10, 0x1\n";
        let p = parse_times(text.as_bytes());
        assert_eq!(p, [(1.0, true), (1.12, false), (1.04, false)]);
        assert!(reaches(&p, 1.0) && !reaches(&p, 0.9));
        let at = |asked| place(&p, asked, FPS).map(|x| (x.0, (x.2 * 1000.0).round()));
        assert_eq!(at(1.1), Some((1.12, 0.0)));
        // before the first picture, held over, and past the last one
        assert_eq!(at(0.5), Some((0.5, 0.0)));
        let held = [(1.0, true), (5.0, false)];
        assert_eq!(place(&held, 3.0, FPS), Some((3.0, f64::INFINITY, 2.0)));
        assert_eq!(place(&held, 5.03, FPS), Some((5.0, 4.0, 0.0)));
        assert_eq!(place(&held, 5.1, FPS), None);
        assert_eq!(place(&[], 0.0, FPS), None);
    }

    #[test]
    fn untimed_reference_pictures_are_shown_at_the_next_ones_decoding_time() {
        // I B P B as AVI lists them, then with the times a PS gives some
        for text in [
            "0, 0, -9223372036854775808, 1, 9, 0x1\n0, 1, 1, 1, 9, 0x1, F=0x0\n0, 2, -9223372036854775808, 1, 9, 0x1, F=0x0\n0, 3, 3, 1, 9, 0x1, F=0x0\n",
            "0, 0, 1, 1, 9, 0x1\n0, 1, 1, 1, 9, 0x1, F=0x0\n0, 2, -9223372036854775808, 1, 9, 0x1, F=0x0\n0, 3, 3, 1, 9, 0x1, F=0x0\n",
        ] {
            let mut p = parse_packets(format!("#tb 0: 1/1\n{text}").as_bytes());
            shown(&mut p, 1.0);
            assert_eq!(p[1..].iter().map(|p| p.time).collect::<Vec<_>>(), [1.0, 3.0, 3.0]);
        }
        let hidden = Range { start: -1.3, ..range() }.cut(true);
        assert_eq!(hidden.filters("aresample=async=1"), "aresample=async=1,atrim=start=0.000000:end=14.000000,asetpts=PTS-STARTPTS,adelay=delays=1300:all=1");
    }

    #[test]
    fn packets_outside_the_range_are_not_counted() {
        let p = vec![(14.9, 1), (15.0, 2), (18.96, 3), (19.0, 4)];
        let got = within(p, &range());
        assert_eq!(got.iter().map(|x| x.1).collect::<Vec<_>>(), [2, 3]);
        assert!(got[0].0.abs() < 1e-9);
    }
}
