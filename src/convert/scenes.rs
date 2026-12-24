// NVENC with Auto quality: the hard samples, the bitrate ceiling and the average cap of the one whole encode.
// No process is started here.
use std::io::BufRead;

use crate::convert::encode::split_args;
use crate::convert::quality::SECONDS;

// ---------- where the samples are taken ----------

const HEAVY: usize = 3;
const USUAL: usize = 2;
/// Seconds between the starts of two heavy samples.
const APART: usize = 20;

/// ffmpeg's framecrc of copied packets: time (seconds) and size of each. None when it is not that.
pub fn parse_packets(text: impl BufRead) -> Option<Vec<(f64, u64)>> {
    let (mut tb, mut out) = (None, Vec::new());
    for l in text.lines() {
        let l = l.ok()?;
        if let Some(t) = l.strip_prefix("#tb 0:") {
            let (n, d) = t.trim().split_once('/')?;
            tb = Some(n.parse::<f64>().ok()? / d.parse::<f64>().ok()?);
        } else if !l.starts_with('#') && !l.trim().is_empty() {
            // stream, dts, pts, duration, size, checksum and, for some packets, flags and side data
            let f: Vec<&str> = l.split(',').map(str::trim).collect();
            if f.len() < 6 || f[0] != "0" {
                return None;
            }
            out.push((f[2].parse::<i64>().ok()? as f64 * tb?, f[4].parse().ok()?));
        }
    }
    (!out.is_empty()).then_some(out)
}

/// Seconds the packets cover: first to last time plus about one packet's interval. None when that is not usable
/// (one packet, no finite or positive span).
pub fn packet_span(packets: &[(f64, u64)]) -> Option<f64> {
    let times = packets.iter().map(|p| p.0).filter(|t| t.is_finite());
    let (lo, hi) = times.clone().fold((f64::MAX, f64::MIN), |(lo, hi), t| (lo.min(t), hi.max(t)));
    let n = times.count();
    let span = (hi - lo) * n as f64 / n.saturating_sub(1).max(1) as f64;
    (n > 1 && span.is_finite() && span > 0.0).then_some(span)
}

/// Where the samples start (seconds), the heaviest first: the hardest places, then two usual ones. Fewer in a
/// short file; empty when the packets say nothing.
pub fn samples(packets: &[(f64, u64)], dur: f64) -> Vec<f64> {
    let len = SECONDS as usize;
    let lo = dur * 0.02;
    let n = (dur * 0.96) as usize;
    if n < len || n > 1_000_000 {
        return Vec::new();
    }
    let mut seconds = vec![0u64; n];
    for &(t, size) in packets {
        if t >= lo {
            if let Some(s) = seconds.get_mut((t - lo) as usize) {
                *s += size;
            }
        }
    }
    let mut all: Vec<(u64, usize)> = seconds.windows(len).map(|w| w.iter().sum()).zip(0..).filter(|w| w.0 > 0).collect();
    if all.is_empty() {
        return Vec::new();
    }
    let mut picked: Vec<usize> = Vec::new();
    let mut pick = |all: &[(u64, usize)], most: usize, apart: usize| {
        for &(_, at) in all {
            if picked.len() < most && picked.iter().all(|p| p.abs_diff(at) >= apart) {
                picked.push(at);
            }
        }
        picked.len()
    };
    all.sort_by_key(|&(size, at)| (std::cmp::Reverse(size), at));
    let heavy = pick(&all, HEAVY, APART);
    let median = all[all.len() / 2].0;
    all.sort_by_key(|&(size, at)| (size.abs_diff(median), at));
    pick(&all, heavy + USUAL, len);
    picked.into_iter().map(|at| lo + at as f64).collect()
}

// ---------- the bitrate limits ----------

/// kb/s no second may pass: high, only against peaks a player cannot follow, and within level 5.x, which
/// hardware decoders play. The user's own number wins.
pub fn max_bitrate(width: u32, height: u32, extra: &str) -> u32 {
    let args = split_args(extra);
    let own = args.iter().enumerate().rev().find_map(|(i, a)| match a.split_once('=') {
        Some(("--max-bitrate" | "--maxbitrate", v)) => Some(v),
        None if a == "--max-bitrate" || a == "--maxbitrate" => args.get(i + 1).map(|s| s.as_str()),
        _ => None,
    });
    own.and_then(|v| v.parse().ok()).unwrap_or(match width as u64 * height as u64 {
        1..=2_304_000 => 40_000, // 1920x1200
        _ => 60_000,
    })
}

pub fn max_bitrate_args(max_bitrate: u32) -> Vec<String> {
    let n = max_bitrate.to_string();
    vec!["--max-bitrate".into(), n.clone(), "--vbv-bufsize".into(), n]
}

/// kb/s the whole encode may average. 3900 at 1080p is about 700 MB of video per 24 min, which leaves room for
/// the audio and the encoder's overshoot (8 % measured) below 800 MB. It grows with the picture size, and never
/// goes above the source video's own average. An unknown size (0 pixels) counts as 1080p.
pub fn average_cap(width: u32, height: u32, source_bytes: u64, dur: f64) -> u32 {
    const FULL_HD: f64 = 1920.0 * 1080.0;
    let pixels = match width as f64 * height as f64 {
        p if p > 0.0 => p,
        _ => FULL_HD,
    };
    let mut cap = (3900.0 * (pixels / FULL_HD).powf(0.75)).round();
    if source_bytes > 0 && dur > 0.0 {
        cap = cap.min((source_bytes as f64 * 8.0 / 1000.0 / dur).round());
    }
    cap.clamp(1.0, u32::MAX as f64) as u32
}

pub fn cap_args(cap: u32, quality: i32) -> Vec<String> {
    vec!["--vbr".into(), cap.to_string(), "--vbr-quality".into(), quality.to_string()]
}

// ---------- measuring ----------

/// How much more banding than the source.
const BANDING: f64 = 0.5;

pub fn banding_ok(cambi: f64, source: f64) -> bool {
    cambi <= source + BANDING
}

/// Says so when the new video track (bytes) is hardly smaller than the source's.
pub fn size_note(new: u64, source: u64) -> Option<String> {
    let (new, source) = (new as u128, source as u128);
    if source == 0 || new * 100 < source * 85 {
        return None;
    }
    let what = if new >= source { "Not smaller".to_string() } else { format!("Only {}% smaller", (source - new) * 100 / source) };
    Some(format!("{what} than the source video; keeping the original may be better"))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 25 packets a second with `size(second)` bytes a second.
    fn packets(seconds: u64, size: impl Fn(u64) -> u64) -> Vec<(f64, u64)> {
        (0..seconds * 25).map(|i| (i as f64 / 25.0, size(i / 25) / 25)).collect()
    }

    #[test]
    fn packet_lines() {
        let t = "#software: Lavf\n#tb 0: 1/1000\n#extradata 0: 41, 0x1234\n0, -83, 0, 41, 5000, 0x0a1b2c3d\n\
                 0, -42, 125, 41, 70, 0xffffffff, F=0x0\n0, 0, 250, 41, 30, 0x00000001, F=0x0, S=1, 8, 0x1\n";
        assert_eq!(parse_packets(t.as_bytes()).unwrap(), [(0.0, 5000), (0.125, 70), (0.25, 30)]);
        for bad in ["", "#tb 0: 1/1000\n", "0, 0, 0, 1, 5, 0x1\n", "#tb 0: 1/1000\n0, 0, x, 1, 5, 0x1\n", "#tb 0: 1/1000\n0, 0, 0\n"] {
            assert_eq!(parse_packets(bad.as_bytes()), None, "{bad}");
        }
    }

    #[test]
    fn samples_are_the_heavy_places_and_usual_ones() {
        let size = |s: u64| match s {
            0..=5 => 900_000, // outside 2..98 %
            100..=104 => 500_000,
            110..=112 => 450_000, // too close to the one before
            300..=302 => 400_000,
            600..=602 => 300_000,
            s if s % 2 == 0 => 50_000,
            _ => 1_000,
        };
        let s = samples(&packets(1000, size), 1000.0);
        assert_eq!(s.len(), 5);
        assert!((100.0..=102.0).contains(&s[0]), "{s:?}");
        assert_eq!(s[1..3], [300.0, 600.0]);
        assert!(s.iter().all(|t| *t >= 20.0 && t + SECONDS <= 980.0));
        for t in &s[3..] {
            let sum: u64 = (0..3).map(|i| size(*t as u64 + i)).sum();
            assert!(sum < 110_000, "a usual place: {t}");
        }
        for (i, a) in s.iter().enumerate() {
            assert!(s[..i].iter().all(|b| (a - b).abs() >= SECONDS), "{s:?}");
        }
    }

    #[test]
    fn samples_of_short_files() {
        let s = samples(&packets(12, |_| 1000), 12.0);
        assert!(!s.is_empty() && s.len() <= 3 && s.iter().all(|t| *t >= 0.24 && t + SECONDS <= 11.76), "{s:?}");
        assert!(samples(&packets(2, |_| 1000), 2.0).is_empty());
        assert!(samples(&[], 100.0).is_empty());
        assert!(samples(&[(-9.2e15, 10), (f64::NAN, 10), (1e30, 10)], 100.0).is_empty(), "no usable times");
        assert!(samples(&[(5.0, 10)], 1e15).is_empty());
    }

    #[test]
    fn bitrate_ceiling() {
        assert_eq!(max_bitrate(1920, 1080, ""), 40_000);
        assert_eq!(max_bitrate(1920, 1200, ""), 40_000);
        assert_eq!(max_bitrate(2560, 1440, ""), 60_000);
        assert_eq!(max_bitrate(3840, 2160, ""), 60_000);
        assert_eq!(max_bitrate(0, 0, ""), 60_000);
        assert_eq!(max_bitrate(1920, 1080, "--maxbitrate 9000"), 9_000);
        assert_eq!(max_bitrate(1920, 1080, "--max-bitrate 9000 --max-bitrate=15000"), 15_000);
        assert_eq!(max_bitrate(1920, 1080, "--ref 4 --max-bitrate 9000 --vbv-bufsize 5"), 9_000);
        assert_eq!(max_bitrate(1920, 1080, "--max-bitrate"), 40_000);
        assert_eq!(max_bitrate_args(40_000).join(" "), "--max-bitrate 40000 --vbv-bufsize 40000");
    }

    #[test]
    fn the_source_rate_comes_from_the_packets() {
        let p = packets(300, |_| 625_000); // 5000 kb/s for 5 min, in a file that claims 24 min
        let (bytes, span) = (p.iter().map(|x| x.1).sum::<u64>(), packet_span(&p).unwrap());
        assert!((span - 300.0).abs() < 0.01, "{span}");
        assert_eq!(average_cap(1920, 1080, bytes, span), 3900);
        assert_eq!(average_cap(1920, 1080, bytes, 1440.0), 1042, "the claimed length would say less");
        assert_eq!(packet_span(&[(1.0, 5)]), None);
        assert_eq!(packet_span(&[]), None);
        assert_eq!(packet_span(&[(2.0, 5), (2.0, 5)]), None);
        assert_eq!(packet_span(&[(f64::NAN, 5), (3.0, 5)]), None);
    }

    #[test]
    fn average_caps() {
        assert_eq!(average_cap(1920, 1080, 0, 0.0), 3900);
        assert_eq!(average_cap(0, 0, 0, 1000.0), 3900, "unknown size counts as 1080p");
        assert_eq!(average_cap(0, 1080, 0, 1000.0), 3900);
        assert!((11030..=11031).contains(&average_cap(3840, 2160, 0, 0.0)));
        assert!((2122..=2124).contains(&average_cap(1280, 720, 0, 0.0)));
        assert_eq!(average_cap(1920, 1080, 1_000_000_000, 1000.0), 3900, "the source is above the cap");
        assert_eq!(average_cap(1920, 1080, 100_000_000, 1000.0), 800, "never above the source's own");
        assert_eq!(average_cap(1920, 1080, 100_000_000, 0.0), 3900, "unknown length");
        assert_eq!(average_cap(1920, 1080, 1, 1e9), 1);
        assert_eq!(cap_args(3900, 20).join(" "), "--vbr 3900 --vbr-quality 20");
    }

    #[test]
    fn size_notes() {
        assert_eq!(size_note(849, 1000), None);
        assert_eq!(size_note(850, 1000).unwrap(), "Only 15% smaller than the source video; keeping the original may be better");
        assert_eq!(size_note(1200, 1000).unwrap(), "Not smaller than the source video; keeping the original may be better");
        assert_eq!(size_note(10, 0), None);
    }
}
