// AV1 NVENC, scene by scene: the hard samples, the zones with their own quality, how a whole encode is judged and
// what the next pass changes. No process is started here.
use std::io::BufRead;

use crate::encode::split_args;
use crate::quality::SECONDS;

/// Whole encodes of a track, at most.
pub const PASSES: usize = 4;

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

// ---------- zones ----------

/// Seconds a zone has, and how many fit on a command line.
const SHORTEST: f64 = 2.0;
const LONGEST: f64 = 20.0;
const ZONES: usize = 300;

/// Frames `first .. first + len` with one quality.
#[derive(Clone, Debug, PartialEq)]
pub struct Zone {
    pub first: u64,
    pub len: u64,
    pub q: i32,
    /// The highest number that passed and the lowest that failed.
    good: Option<i32>,
    bad: Option<i32>,
}

impl Zone {
    fn of<'a>(&self, pictures: &'a [Picture]) -> &'a [Picture] {
        &pictures[self.first as usize..(self.first + self.len) as usize]
    }
}

/// The scenes between the cuts (ascending) as zones that cover frames 0..n, all at quality `q`.
pub fn zones(n: u64, cuts: &[u64], fps: f64, q: i32) -> Vec<Zone> {
    let f = |s: f64| ((s * fps).round() as u64).max(1);
    let (min, max) = (f(SHORTEST), f(LONGEST));
    let (mut lens, mut at): (Vec<u64>, u64) = (Vec::new(), 0);
    for c in cuts.iter().copied().filter(|c| *c < n).chain([n]) {
        if c >= at + min {
            lens.push(c - at);
            at = c;
        }
    }
    match lens.last_mut() {
        Some(last) => *last += n - at,
        None if n > 0 => lens.push(n),
        None => {}
    }
    let mut lens: Vec<u64> = lens
        .into_iter()
        .flat_map(|len| {
            let k = len.div_ceil(max);
            (0..k).map(move |i| len * (i + 1) / k - len * i / k)
        })
        .collect();
    while lens.len() > ZONES {
        let i = (0..lens.len()).min_by_key(|&i| lens[i]).unwrap_or(0);
        let left = i > 0 && (i + 1 == lens.len() || lens[i - 1] <= lens[i + 1]);
        let i = if left { i - 1 } else { i };
        let next = lens.remove(i + 1);
        lens[i] += next;
    }
    let mut first = 0;
    lens.into_iter()
        .map(|len| {
            let z = Zone { first, len, q, good: None, bad: None };
            first += len;
            z
        })
        .collect()
}

/// The encoder's arguments for the zones that are not at the main line's quality.
pub fn zone_args(zones: &[Zone], base: i32) -> Vec<String> {
    let mut runs: Vec<(u64, u64, i32)> = Vec::new(); // first and last frame
    for z in zones {
        let end = z.first + z.len - 1;
        match runs.last_mut() {
            Some(r) if r.2 == z.q => r.1 = end,
            _ => runs.push((z.first, end, z.q)),
        }
    }
    runs.into_iter()
        .filter(|r| r.2 != base)
        .flat_map(|(a, b, q)| ["--dynamic-rc".to_string(), format!("start={a},end={b},qvbr={q}")])
        .collect()
}

// ---------- the bitrate ceiling ----------

/// kb/s no second may pass: high, only against peaks a player cannot follow, and within AV1 level 5.x, which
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

// ---------- measuring ----------

/// How far below the source's own score a zone's mean may be, and all but the worst pictures of it.
const MEAN_DROP: f64 = 1.0;
const TAIL_DROP: f64 = 3.0;
/// The part of a zone's pictures (in %) that counts as the worst ones.
const TAIL: usize = 5;
/// Seconds in a row that may not drop by more than TAIL_DROP either.
const RUN: f64 = 0.5;
/// How much more banding than the source.
const BANDING: f64 = 0.5;

/// One picture's scores.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Picture {
    pub vmaf: f32,
    pub cambi: f32,
}

/// Every picture's scores from libvmaf's JSON log, read line by line: the log of a film is long. None when a
/// picture, one of its scores or the end is missing.
pub fn parse_pictures(log: impl BufRead) -> Option<Vec<Picture>> {
    let mut out = Vec::new();
    let mut now: Option<(Option<f32>, Option<f32>)> = None;
    let done = |now: Option<(Option<f32>, Option<f32>)>, out: &mut Vec<Picture>| {
        if let Some((vmaf, cambi)) = now {
            out.push(Picture { vmaf: vmaf?, cambi: cambi? });
        }
        Some(())
    };
    let number = |v: &str| v.parse::<f32>().ok().filter(|v| v.is_finite());
    for l in log.lines() {
        let l = l.ok()?;
        let Some((key, v)) = l.trim().strip_prefix('"').and_then(|l| l.split_once("\":")) else { continue };
        let v = v.trim().trim_end_matches(',');
        match key {
            "frameNum" => {
                done(now.take(), &mut out)?;
                if v.parse() != Ok(out.len()) {
                    return None;
                }
                now = Some((None, None));
            }
            "pooled_metrics" => {
                done(now.take(), &mut out)?;
                return (!out.is_empty()).then_some(out);
            }
            "vmaf" => now.as_mut()?.0 = number(v),
            "cambi" => now.as_mut()?.1 = number(v),
            _ => {}
        }
    }
    None
}

pub fn banding_ok(cambi: f64, source: f64) -> bool {
    cambi <= source + BANDING
}

/// What an encode loses against the source in one zone.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Loss {
    pub mean: f64,
    /// The drop that only the worst pictures exceed, or the mean one of the worst half second if that is more.
    pub tail: f64,
    /// How much banding was added.
    pub cambi: f64,
}

impl Loss {
    pub fn passes(&self) -> bool {
        self.mean <= MEAN_DROP && self.tail <= TAIL_DROP && banding_ok(self.cambi, 0.0)
    }

    /// How far the limits are exceeded, all together.
    fn excess(&self) -> f64 {
        (self.mean - MEAN_DROP).max(0.0) + (self.tail - TAIL_DROP).max(0.0) + (self.cambi - BANDING).max(0.0)
    }
}

/// How bad an encode is: the zones that fail, and by how much (weighted by their length).
pub fn failures(zones: &[Zone], seen: &[Loss]) -> (usize, u64) {
    let failed = || zones.iter().zip(seen).filter(|(_, l)| !l.passes());
    (failed().count(), failed().map(|(z, l)| l.excess() * z.len as f64).sum::<f64>().round() as u64)
}

/// `source` is measured against itself. Both have every picture of the track.
pub fn losses(zones: &[Zone], source: &[Picture], encode: &[Picture], fps: f64) -> Vec<Loss> {
    zones.iter().map(|z| loss(z.of(source), z.of(encode), fps)).collect()
}

fn loss(source: &[Picture], encode: &[Picture], fps: f64) -> Loss {
    let n = source.len() as f64;
    let mut drops: Vec<f32> = source.iter().zip(encode).map(|(s, e)| s.vmaf - e.vmaf).collect();
    let mean = drops.iter().map(|d| *d as f64).sum::<f64>() / n;
    let cambi = source.iter().zip(encode).map(|(s, e)| (e.cambi - s.cambi) as f64).sum::<f64>() / n;
    let len = ((fps * RUN).round() as usize).clamp(1, drops.len());
    let mut sum: f64 = drops[..len].iter().map(|d| *d as f64).sum();
    let mut run = sum;
    for i in len..drops.len() {
        sum += drops[i] as f64 - drops[i - len] as f64;
        run = run.max(sum);
    }
    let worst = drops.len() * TAIL / 100;
    let tail = *drops.select_nth_unstable_by(worst, |a, b| b.total_cmp(a)).1 as f64;
    Loss { mean, tail: tail.max(run / len as f64), cambi }
}

// ---------- passes ----------

/// No zone goes below this number.
const FLOOR: i32 = 12;

/// Sets the qualities for the pass after `pass` (from 1); `top` is the highest number allowed. False: nothing
/// changes, another pass would bring nothing. Numbers only go up after the first pass.
pub fn advance(zones: &mut [Zone], seen: &[Loss], pass: usize, top: i32) -> bool {
    let mut changed = false;
    for (z, l) in zones.iter_mut().zip(seen) {
        let q = z.q;
        if l.passes() {
            z.good = z.good.max(Some(q));
            if pass == 1 && l.cambi < 0.1 {
                let up = if l.mean < 0.2 {
                    4
                } else if l.mean < 0.4 {
                    2
                } else {
                    0
                };
                z.q = (q + up).min(top).max(q);
            }
        } else {
            let far = l.mean > 2.0 || l.tail > 2.0 * TAIL_DROP || z.bad.is_some();
            z.bad = Some(z.bad.map_or(q, |b| b.min(q)));
            z.good = z.good.filter(|g| *g < q); // the same number can pass once and fail in another encode
            z.q = z.good.unwrap_or((q - if far { 5 } else { 3 }).max(FLOOR).min(q));
        }
        changed |= z.q != q;
    }
    changed
}

/// Whether an encode (its `failures`, bytes) replaces the best one so far.
pub fn better(new: ((usize, u64), u64), best: ((usize, u64), u64)) -> bool {
    new < best
}

// ---------- notes ----------

/// What the result says about the qualities. `failed`: scenes below the target, None: not checked. `stopped`:
/// why the checking ended early.
pub fn note(qualities: &[i32], passes: usize, failed: Option<usize>, stopped: Option<&str>) -> String {
    let (lo, hi) = (qualities.iter().min().unwrap_or(&0), qualities.iter().max().unwrap_or(&0));
    let range = if lo == hi { lo.to_string() } else { format!("{lo}-{hi}") };
    let es = if passes == 1 { "" } else { "es" };
    let checked = match failed {
        None => "scenes not checked".to_string(),
        Some(0) => format!("{passes} pass{es}, every scene checked"),
        Some(1) => format!("{passes} pass{es}, 1 scene below the target"),
        Some(n) => format!("{passes} pass{es}, {n} scenes below the target"),
    };
    let why = stopped.map(|w| format!(" ({w})")).unwrap_or_default();
    format!("Auto quality: QVBR {range}, {checked}{why}")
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

    const FPS: f64 = 24000.0 / 1001.0;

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

    fn covers(n: u64, cuts: &[u64]) -> Vec<u64> {
        let z = zones(n, cuts, FPS, 24);
        let mut at = 0;
        for x in &z {
            assert_eq!(x.first, at, "gap or overlap");
            assert!(x.len > 0 && x.q == 24);
            at += x.len;
        }
        assert_eq!(at, n);
        assert!(z.len() <= ZONES);
        z.iter().map(|x| x.len).collect()
    }

    #[test]
    fn zones_cover_the_track() {
        assert!(covers(0, &[]).is_empty());
        assert_eq!(covers(10, &[5]), [10]);
        assert_eq!(covers(970, &[0, 200, 220, 500, 950, 970, 2000]), [200, 300, 470], "short scenes are merged");
        assert_eq!(covers(960, &[]), [480, 480]);
        assert_eq!(covers(1000, &[]), [333, 333, 334], "long ones split");
        let every: Vec<u64> = (0..40_000).collect();
        assert!(covers(34_567, &every).iter().all(|l| *l >= 48));
        assert_eq!(covers(400_000, &every).len(), ZONES);
        for n in (1..6000).step_by(37) {
            for l in covers(n, &[0, 40, 300, 301, 700, 2900, 5000]) {
                assert!(l <= 480 && (l >= 48 || n < 48), "{n}: {l}");
            }
        }
    }

    #[test]
    fn zones_on_the_command_line() {
        let mut z = zones(1000, &[200, 400, 600, 800], FPS, 24);
        assert!(zone_args(&z, 24).is_empty());
        for (z, q) in z.iter_mut().zip([20, 20, 24, 27, 18]) {
            z.q = q;
        }
        assert_eq!(
            zone_args(&z, 24).join(" "),
            "--dynamic-rc start=0,end=399,qvbr=20 --dynamic-rc start=600,end=799,qvbr=27 --dynamic-rc start=800,end=999,qvbr=18"
        );
        let mut many = zones(900_000, &[], 25.0, 24);
        assert_eq!(many.len(), ZONES);
        for (i, z) in many.iter_mut().enumerate() {
            z.q = 12 + (i % 2) as i32;
        }
        assert!(zone_args(&many, 24).join(" ").len() < 25_000, "fits a Windows command line");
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

    const LOG: &str = r#"{
  "version": "3.0.0",
  "fps": 60.12,
  "frames": [
    {
      "frameNum": 0,
      "metrics": {
        "integer_adm2": 0.99,
        "cambi": 0.250000,
        "vmaf": 97.5
      }
    },
    {
      "frameNum": 1,
      "metrics": {
        "vmaf": 96.000000,
        "cambi": 1.5
      }
    }
  ],
  "pooled_metrics": {
    "vmaf": {
      "min": 96.0
    }
  }
}
"#;

    #[test]
    fn scores_of_every_picture() {
        let p = parse_pictures(LOG.as_bytes()).unwrap();
        assert_eq!(p, [Picture { vmaf: 97.5, cambi: 0.25 }, Picture { vmaf: 96.0, cambi: 1.5 }]);
        assert_eq!(parse_pictures(LOG.replace("cambi", "other").as_bytes()), None, "a missing score is no score");
        assert_eq!(parse_pictures(LOG.replace("1.5\n", "nan\n").as_bytes()), None);
        assert_eq!(parse_pictures(LOG.replace("\"frameNum\": 1", "\"frameNum\": 2").as_bytes()), None);
        assert_eq!(parse_pictures(LOG.split("\"pooled").next().unwrap().as_bytes()), None, "cut short");
        assert_eq!(parse_pictures("{}".as_bytes()), None);
    }

    fn pictures(scores: &[(f32, f32)]) -> Vec<Picture> {
        scores.iter().map(|&(vmaf, cambi)| Picture { vmaf, cambi }).collect()
    }

    #[test]
    fn a_zone_passes_on_mean_tail_and_banding() {
        let source = pictures(&[(97.0, 1.0); 100]);
        let of = |e: &[(f32, f32)]| loss(&source, &pictures(e), 25.0);
        assert_eq!(of(&[(96.0, 1.5); 100]), Loss { mean: 1.0, tail: 1.0, cambi: 0.5 });
        assert!(of(&[(96.0, 1.5); 100]).passes());
        assert!(!of(&[(95.75, 1.0); 100]).passes(), "mean");
        assert!(!of(&[(97.0, 1.75); 100]).passes(), "banding");
        let mut e = [(97.0, 1.0); 100];
        for i in [5, 25, 45, 65, 85] {
            e[i] = (87.0, 1.0);
        }
        assert!(of(&e).passes(), "five of a hundred, far apart");
        e[95] = (87.0, 1.0);
        let l = of(&e);
        assert!(l.mean < 1.0 && l.tail == 10.0 && !l.passes(), "ruined pictures do not hide in the mean");
        let mut e = [(97.0, 1.0); 100];
        e[40..46].fill((87.0, 1.0));
        let l = losses(&zones(100, &[50], 25.0, 24), &source, &pictures(&e), 25.0);
        assert!(l.len() == 2 && !l[0].passes() && l[1].passes());
    }

    #[test]
    fn a_ruined_second_fails_a_long_zone() {
        let source = pictures(&[(97.0, 1.0); 480]);
        for at in [0, 200, 456] {
            let mut e = [(97.0, 1.0); 480];
            e[at..at + 24].fill((87.0, 1.0));
            let l = loss(&source, &pictures(&e), FPS);
            assert!(l.mean < 1.0 && l.tail == 10.0 && !l.passes(), "{l:?}");
        }
        let few = pictures(&[(96.5, 1.0); 3]);
        assert_eq!(loss(&source[..3], &few, FPS).tail, 0.5, "shorter than the window");
    }

    const CLEAN: Loss = Loss { mean: 0.1, tail: 0.5, cambi: 0.0 };
    const FINE: Loss = Loss { mean: 0.7, tail: 2.0, cambi: 0.2 };
    const BAD: Loss = Loss { mean: 1.5, tail: 2.0, cambi: 0.0 };
    const AWFUL: Loss = Loss { mean: 2.5, tail: 6.0, cambi: 0.0 };

    fn one(q: i32) -> Vec<Zone> {
        zones(100, &[], 25.0, q)
    }

    #[test]
    fn the_first_pass_decides_what_goes_up() {
        for (l, q, want) in [
            (CLEAN, 20, 24),
            (Loss { mean: 0.3, ..CLEAN }, 20, 22),
            (Loss { cambi: 0.1, ..CLEAN }, 20, 20),
            (FINE, 20, 20),
            (CLEAN, 25, 27), // the range's end
            (CLEAN, 27, 27),
            (BAD, 20, 17),
            (AWFUL, 20, 15),
            (Loss { mean: 0.5, tail: 7.0, cambi: 0.0 }, 20, 15),
            (AWFUL, 14, 12), // the floor
            (BAD, 12, 12),
        ] {
            let mut z = one(q);
            assert_eq!(advance(&mut z, &[l], 1, 27), want != q);
            assert_eq!(z[0].q, want, "{l:?} at {q}");
            for pass in 2..PASSES {
                let mut z = one(q);
                advance(&mut z, &[l], pass, 27);
                assert!(z[0].q <= q, "later passes never raise");
            }
        }
    }

    #[test]
    fn a_failed_raise_returns_to_the_good_number() {
        let mut z = one(20);
        assert!(advance(&mut z, &[CLEAN], 1, 27));
        assert!(advance(&mut z, &[BAD], 2, 27));
        assert_eq!((z[0].q, z[0].good, z[0].bad), (20, Some(20), Some(24)));
        assert!(!advance(&mut z, &[FINE], 3, 27), "the end");
        assert!(advance(&mut z, &[BAD], 3, 27), "it fails after all: no longer known good");
        assert_eq!((z[0].q, z[0].good), (15, None));
        let mut z = one(24);
        assert!(advance(&mut z, &[BAD], 1, 27) && z[0].q == 21);
        assert!(advance(&mut z, &[BAD], 2, 27) && z[0].q == 16, "a second failure goes further");
    }

    #[test]
    fn the_best_encode() {
        assert!(better(((0, 0), 900), ((1, 5), 100)) && !better(((1, 5), 100), ((0, 0), 900)), "failed scenes first");
        assert!(better(((1, 5), 900), ((1, 6), 100)), "then how much they fail");
        assert!(better(((1, 5), 99), ((1, 5), 100)) && !better(((1, 5), 100), ((1, 5), 100)), "then the size");
    }

    #[test]
    fn a_scene_that_never_passes_keeps_the_closest_encode() {
        let z = one(24);
        let passes = [(3.0, 100), (1.8, 200), (1.3, 300), (1.05, 400)];
        let mut best = None;
        for (mean, size) in passes {
            let new = (failures(&z, &[Loss { mean, tail: mean, cambi: 0.0 }]), size);
            if best.map_or(true, |b| better(new, b)) {
                best = Some(new);
            }
        }
        assert_eq!(best, Some(((1, 5), 400)));
        assert_eq!(failures(&z, &[FINE]), (0, 0));
        assert_eq!(failures(&z, &[Loss { mean: 1.5, tail: 4.0, cambi: 0.75 }]), (1, 175));
    }

    #[test]
    fn notes() {
        assert_eq!(note(&[18, 27, 24], 3, Some(0), None), "Auto quality: QVBR 18-27, 3 passes, every scene checked");
        assert_eq!(note(&[12, 24], 4, Some(2), None), "Auto quality: QVBR 12-24, 4 passes, 2 scenes below the target");
        assert_eq!(note(&[24, 24], 1, Some(1), Some("why")), "Auto quality: QVBR 24, 1 pass, 1 scene below the target (why)");
        assert_eq!(note(&[24], 1, None, Some("no score")), "Auto quality: QVBR 24, scenes not checked (no score)");
        assert_eq!(size_note(849, 1000), None);
        assert_eq!(size_note(850, 1000).unwrap(), "Only 15% smaller than the source video; keeping the original may be better");
        assert_eq!(size_note(1200, 1000).unwrap(), "Not smaller than the source video; keeping the original may be better");
        assert_eq!(size_note(10, 0), None);
    }
}
