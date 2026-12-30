// One track encoded as several pieces at once: where to cut, how many at a time, the checksums that prove a
// piece has the right pictures, and the joining. No process is started here.
use std::io::{BufRead, Read, Write};

use crate::convert::encode::split_args;
use crate::media::model::VideoCodec;

/// Seconds a chunk may have, and what it aims for.
const MIN: f64 = 10.0;
const TARGET: f64 = 20.0;
const MAX: f64 = 40.0;

/// A shorter track (seconds) is one chunk.
pub const WORTH: f64 = TARGET * 1.5;

/// Chunks as (first frame, frames), covering 0..n. A boundary is the cut nearest to 20 s; with no cut in
/// reach it is put at the longest length.
pub fn plan(n: u64, cuts: &[u64], fps: f64) -> Vec<(u64, u64)> {
    let f = |s: f64| ((s * fps).round() as u64).max(1);
    let (min, target, max, worth) = (f(MIN), f(TARGET), f(MAX), f(WORTH));
    let (mut out, mut at) = (Vec::new(), 0);
    while n - at > worth {
        let (lo, hi) = (at + min, (at + max).min(n - min));
        let end = cuts.iter().copied().filter(|c| (lo..=hi).contains(c)).min_by_key(|c| c.abs_diff(at + target));
        let end = match end {
            Some(c) => c,
            None if n - at <= max => break,
            None => hi,
        };
        out.push((at, end - at));
        at = end;
    }
    if n > at {
        out.push((at, n - at));
    }
    out
}

/// The plan without the boundaries that cannot be used: `good[k]` is for the one chunk k starts at. A chunk may
/// become longer than the plan's longest. None: most of them are bad.
pub fn merge(plan: &[(u64, u64)], good: &[bool]) -> Option<Vec<(u64, u64)>> {
    let mut out: Vec<(u64, u64)> = Vec::new();
    for (k, &(first, len)) in plan.iter().enumerate() {
        match out.last_mut() {
            Some(last) if !good[k] => last.1 += len,
            _ => out.push((first, len)),
        }
    }
    ((plan.len() - out.len()) * 2 <= plan.len().saturating_sub(1)).then_some(out)
}

const GB: f64 = (1u64 << 30) as f64;

/// How many encoders run at once for a picture size and the free memory (bytes; None: unknown).
pub fn workers(width: u32, height: u32, free: Option<u64>) -> usize {
    let px = width as u64 * height as u64;
    let most = match px {
        0 => 1,
        1..=2_304_000 => 3,         // 1920x1200
        2_304_001..=3_686_400 => 2, // 2560x1440
        _ => 1,
    };
    let each = 2.5 * GB * px.max(1) as f64 / (1920.0 * 1080.0);
    let fit = ((free.unwrap_or(0) as f64 - 2.0 * GB).max(0.0) / each) as usize;
    most.min(fit).max(1)
}

/// The arguments that hold one of `workers` encoders to its part of the machine.
pub fn share(codec: VideoCodec, workers: usize, cores: usize) -> Vec<String> {
    if workers < 2 {
        return Vec::new();
    }
    let n = (cores / workers).max(1);
    let (flag, n) = match codec {
        VideoCodec::X264 => ("--threads", n.min(16)),
        VideoCodec::X265 => ("--pools", n),
        VideoCodec::SvtAv1 => ("--lp", 3),
        _ => return Vec::new(),
    };
    vec![flag.to_string(), n.to_string()]
}

/// Physical memory that is free now, in bytes.
#[cfg(windows)]
pub fn free_ram() -> Option<u64> {
    use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
    // SAFETY: a zeroed struct with its length set, as the API wants.
    unsafe {
        let mut m: MEMORYSTATUSEX = std::mem::zeroed();
        m.dwLength = std::mem::size_of::<MEMORYSTATUSEX>() as u32;
        (GlobalMemoryStatusEx(&mut m) != 0).then_some(m.ullAvailPhys)
    }
}

#[cfg(target_os = "linux")]
pub fn free_ram() -> Option<u64> {
    let t = std::fs::read_to_string("/proc/meminfo").ok()?;
    let kb: u64 = t.lines().find_map(|l| l.strip_prefix("MemAvailable:"))?.split_whitespace().next()?.parse().ok()?;
    Some(kb * 1024)
}

#[cfg(target_os = "macos")]
#[allow(deprecated)] // libc's mach calls
pub fn free_ram() -> Option<u64> {
    // asked once: each call adds a reference to the port
    static HOST: std::sync::OnceLock<libc::mach_port_t> = std::sync::OnceLock::new();
    // SAFETY: a plain call.
    let host = *HOST.get_or_init(|| unsafe { libc::mach_host_self() });
    // SAFETY: a zeroed struct that the call fills, its size in integers as the count.
    unsafe {
        let mut m: libc::vm_statistics64 = std::mem::zeroed();
        let mut count = libc::HOST_VM_INFO64_COUNT;
        let info = (&mut m as *mut libc::vm_statistics64).cast();
        if libc::host_statistics64(host, libc::HOST_VM_INFO64, info, &mut count) != libc::KERN_SUCCESS {
            return None;
        }
        let page = u64::try_from(libc::sysconf(libc::_SC_PAGESIZE)).ok()?;
        Some((u64::from(m.free_count) + u64::from(m.inactive_count)) * page)
    }
}

// ---------- the user's extra arguments ----------

/// One of the long names (shortened ones too, as the encoders take them) or short flags is in the arguments.
pub fn uses(extra: &str, long: &[&str], short: &[&str]) -> bool {
    split_args(extra).iter().any(|a| {
        let name = a.split('=').next().unwrap_or(a);
        (name.len() > 3 && name.starts_with("--") && long.iter().any(|w| w.starts_with(name)))
            || (!a.starts_with("--") && short.iter().any(|s| a.starts_with(s)))
    })
}

/// Arguments that name frames of the whole file, or files that several encoders would share.
const WHOLE: &[&str] = &[
    "--pass", "--passes", "--stats", "--qpfile", "--zones", "--zonefile", "--force-key-frames", "--chunk-start", "--chunk-end", "--seek",
    "--frames", "--skip", "--fgs-table", "--dolby-vision-rpu", "--hdr10plus-json", "--dhdr10-info", "--csv", "--recon", "--dump-yuv",
    "--analysis-save", "--analysis-load",
];

/// The user's extra arguments only make sense for one encode of the whole file: no chunks, no samples.
pub fn needs_whole_file(codec: VideoCodec, extra: &str) -> bool {
    let short: &[&str] = match codec {
        VideoCodec::X264 => &["-p"],
        VideoCodec::X265 => &["-f", "-r"],
        VideoCodec::SvtAv1 => &["-n"],
        _ => &[],
    };
    uses(extra, WHOLE, short)
}

/// VCEEncC's own, for an encode of all pictures by one encoder after the other: a place in the video, or a file each would write.
const PLACES: &[&str] = &["--dynamic-rc", "--vpp-subburn", "--vpp-overlay", "--tcfile-in", "--timecode", "--option-file"];

/// The user's extra arguments only make sense for one VCEEncC. It takes no shortened names, and its `--pa` is not `--pass`.
pub fn needs_one_vceencc(extra: &str) -> bool {
    split_args(extra).iter().any(|a| {
        let name = a.split('=').next().unwrap_or(a);
        WHOLE.contains(&name) || PLACES.contains(&name)
    })
}

/// Arguments whose effect runs across the cuts (a bitrate, a buffer) or that count frames, but do samples no harm.
const ACROSS: &[&str] = &[
    "--bitrate", "--tbr", "--rc", "--mbr", "--vbv-maxrate", "--vbv-bufsize", "--nal-hrd", "--hrd", "--roi-map-file", "--nalu-file",
];

/// The user's extra arguments rule chunks out.
pub fn one_piece(codec: VideoCodec, extra: &str) -> bool {
    needs_whole_file(codec, extra)
        || endless_gop(extra)
        || uses(extra, ACROSS, if codec == VideoCodec::X264 { &["-B"] } else { &[] })
        || (codec == VideoCodec::SvtAv1 && uses(extra, &["--config"], &["-c"]))
}

/// The user asked for key frames only where the encoder must put them.
pub fn endless_gop(extra: &str) -> bool {
    let args = split_args(extra);
    args.iter().enumerate().any(|(i, a)| {
        let next = || args.get(i + 1).map_or("", |s| s.as_str());
        let v = match a.split_once('=') {
            Some(("--keyint", v)) => v,
            _ if a == "--keyint" || a == "-I" => next(),
            _ => match a.strip_prefix("-I") {
                Some(v) => v,
                None => return false,
            },
        };
        v.starts_with("inf") || v == "-1" || v == "0"
    })
}

// ---------- what the scan says ----------

/// ffmpeg's framecrc: "stream, dts, pts, duration, size, 0xcrc" per picture. None when any line is not that.
pub fn parse_crc(text: &str) -> Option<Vec<(u64, u32)>> {
    text.lines()
        .filter(|l| !l.starts_with('#') && !l.trim().is_empty())
        .map(|l| {
            let f: Vec<&str> = l.split(',').map(str::trim).collect();
            if f.len() != 6 || f[0] != "0" {
                return None;
            }
            Some((f[4].parse().ok()?, u32::from_str_radix(f[5].strip_prefix("0x")?, 16).ok()?))
        })
        .collect()
}

/// The chunk's checksums are exactly the scan's for frames `first .. first + len`.
pub fn same_pictures(scan: &[(u64, u32)], first: u64, len: u64, chunk: &str) -> bool {
    let want = scan.get(first as usize..(first + len) as usize);
    want.is_some() && parse_crc(chunk).as_deref() == want
}

/// What the metadata filter printed: the time of the first source picture and those of the scene changes.
pub fn parse_cuts(text: impl BufRead) -> (f64, Vec<f64>) {
    let (mut first, mut cuts) = (None, Vec::new());
    for l in text.lines().map_while(Result::ok) {
        if let Some(t) = l.strip_prefix("lavfi.scd.time=") {
            cuts.extend(t.trim().parse::<f64>().ok());
        } else if first.is_none() && l.starts_with("frame:") {
            first = l.split("pts_time:").nth(1).and_then(|t| t.trim().parse().ok());
        }
    }
    (first.unwrap_or(0.0), cuts)
}

/// How far (in frames) the source's pictures lie from the constant-rate grid they are put on.
pub fn phase(first: f64, fps: f64) -> f64 {
    first * fps - (first * fps).round()
}

/// Cut times as frame numbers.
pub fn cut_frames(cuts: &[f64], phase: f64, fps: f64) -> Vec<u64> {
    let mut v: Vec<u64> = cuts.iter().map(|t| (t * fps - phase).round().max(0.0) as u64).collect();
    v.sort_unstable();
    v.dedup();
    v
}

/// How much of a frame before its first picture a chunk is sought: far from that picture's time and from the
/// one before it, and under the half frame at which the constant rate would show a picture twice.
pub const LEAD: f64 = 0.4;

/// Where to seek for a chunk. None: the start of the file.
pub fn seek_to(first: u64, phase: f64, fps: f64) -> Option<f64> {
    (first > 0).then(|| ((first as f64 + phase - LEAD) / fps).max(0.0))
}

// ---------- joining ----------

/// The parameter sets (H.264, HEVC) or sequence header (AV1) ahead of the first picture; `head` is the start
/// of the encoder's output. Pieces can only follow each other when these are the same.
pub fn headers(codec: VideoCodec, head: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    if codec == VideoCodec::SvtAv1 {
        let mut d = head.get(44..).unwrap_or(&[]); // the IVF header and the first frame's
        while let Some(&h) = d.first() {
            let (kind, mut at) = ((h >> 3) & 15, 1 + usize::from(h & 4 != 0));
            let (mut size, mut shift) = (0usize, 0);
            loop {
                let Some(&b) = d.get(at).filter(|_| h & 2 != 0 && shift < 35) else { return out };
                at += 1;
                size |= ((b & 127) as usize) << shift;
                shift += 7;
                if b & 128 == 0 {
                    break;
                }
            }
            let Some(body) = d.get(at..at + size) else { return out };
            match kind {
                1 => out.extend_from_slice(body),
                2 | 5 => {} // temporal delimiter, metadata
                _ => return out,
            }
            d = &d[at + size..];
        }
        return out;
    }
    let starts: Vec<usize> = (3..head.len()).filter(|&i| head[i - 3..i] == [0, 0, 1]).collect();
    for (k, &s) in starts.iter().enumerate() {
        let (set, picture) = if codec == VideoCodec::X264 {
            let t = head[s] & 31;
            (t == 7 || t == 8, (1..=5).contains(&t))
        } else {
            let t = (head[s] >> 1) & 63;
            ((32..=34).contains(&t), t < 32)
        };
        if picture {
            break;
        }
        if set {
            let mut nal = &head[s..starts.get(k + 1).map_or(head.len(), |e| e - 3)];
            while let [rest @ .., 0] = nal {
                nal = rest;
            }
            out.extend_from_slice(&[0, 0, 1]);
            out.extend_from_slice(nal);
        }
    }
    out
}

/// Reads until `b` is full or the input ends; returns how much there was.
fn fill(r: &mut impl Read, b: &mut [u8]) -> std::io::Result<usize> {
    let mut n = 0;
    while n < b.len() {
        match r.read(&mut b[n..]) {
            Ok(0) => break,
            Ok(k) => n += k,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
    Ok(n)
}

/// Why chunks could not be joined.
#[derive(Debug)]
pub enum JoinError {
    Io(std::io::Error),
    Format(String),
}

impl From<std::io::Error> for JoinError {
    fn from(e: std::io::Error) -> JoinError {
        JoinError::Io(e)
    }
}

impl From<&str> for JoinError {
    fn from(s: &str) -> JoinError {
        JoinError::Format(s.into())
    }
}

/// Writes one chunk's IVF behind the others. `head` is the first chunk's header, set by the first call, which
/// also writes it with `total` frames. The chunk must have frames 0..len; they become first..first + len.
pub fn append_ivf(
    r: &mut impl Read,
    w: &mut impl Write,
    first: u64,
    len: u64,
    total: u64,
    head: &mut Option<[u8; 32]>,
) -> Result<(), JoinError> {
    let mut h = [0u8; 32];
    if fill(r, &mut h)? != 32 || h[..4] != *b"DKIF" || h[6..8] != [32, 0] {
        return Err("not an IVF file".into());
    }
    match head {
        // signature, version, codec, size and timebase
        Some(f) if f[..24] != h[..24] => return Err("the chunks' headers differ".into()),
        Some(_) => {}
        None => {
            h[24..28].copy_from_slice(&u32::try_from(total).map_err(|_| "too many frames")?.to_le_bytes());
            w.write_all(&h)?;
            *head = Some(h);
        }
    }
    let mut n = 0u64;
    loop {
        let mut f = [0u8; 12];
        match fill(r, &mut f)? {
            0 => break,
            12 => {}
            _ => return Err("truncated IVF".into()),
        }
        let size = u32::from_le_bytes([f[0], f[1], f[2], f[3]]) as u64;
        let pts = u64::from_le_bytes([f[4], f[5], f[6], f[7], f[8], f[9], f[10], f[11]]);
        if size == 0 || pts != n || n >= len {
            return Err("unexpected frame in the IVF".into());
        }
        f[4..].copy_from_slice(&(first + n).to_le_bytes());
        w.write_all(&f)?;
        if std::io::copy(&mut r.by_ref().take(size), w)? != size {
            return Err("truncated IVF".into());
        }
        n += 1;
    }
    if n != len {
        return Err(JoinError::Format(format!("{n} of {len} frames in the IVF")));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::media::model::VideoCodec as VC;

    const FPS: f64 = 24000.0 / 1001.0;

    fn check(n: u64, cuts: &[u64], fps: f64) -> Vec<(u64, u64)> {
        let p = plan(n, cuts, fps);
        let mut at = 0;
        for &(first, len) in &p {
            assert_eq!(first, at, "gap or overlap");
            assert!(len > 0 && len <= (MAX * fps).round() as u64);
            assert!(p.len() == 1 || len >= (MIN * fps).round() as u64, "short chunk: {p:?}");
            at += len;
        }
        assert_eq!(at, n);
        p
    }

    #[test]
    fn chunks_cover_the_track_exactly() {
        assert_eq!(check(0, &[], 25.0), []);
        assert_eq!(check(1, &[], 25.0), [(0, 1)]);
        assert_eq!(check(700, &[350], 25.0), [(0, 700)], "a short file is one chunk");
        assert_eq!(check(3000, &[], 25.0), [(0, 1000), (1000, 1000), (2000, 1000)], "no cuts: forced at the longest");
        assert_eq!(check(1500, &[100, 480, 530, 900], 25.0), [(0, 480), (480, 420), (900, 600)]);
        let every: Vec<u64> = (0..40_000).collect();
        assert!(check(34_567, &every, FPS).iter().all(|c| c.1 < (25.0 * FPS) as u64 * 2));
        for n in (1..6000).step_by(37) {
            check(n, &[], FPS);
            check(n, &[0, 250, 251, 700, 1300, 1301, 2900, 5000, 9999], FPS);
            check(n, &every, 1.0);
        }
    }

    #[test]
    fn bad_boundaries_are_merged() {
        let p = [(0, 500), (500, 500), (1000, 300), (1300, 700), (2000, 400)];
        assert_eq!(merge(&p, &[true; 5]).unwrap(), p);
        assert_eq!(merge(&p, &[true, true, false, true, true]).unwrap(), [(0, 500), (500, 800), (1300, 700), (2000, 400)]);
        assert_eq!(merge(&p, &[true, false, false, true, true]).unwrap(), [(0, 1300), (1300, 700), (2000, 400)]);
        assert_eq!(merge(&p, &[true, false, false, false, true]), None);
        assert_eq!(merge(&p[..2], &[true, false]), None);
        assert_eq!(merge(&p[..1], &[true]).unwrap(), p[..1]);
    }

    #[test]
    fn workers_by_size_and_memory() {
        let gb = |g: u64| Some(g << 30);
        assert_eq!(workers(1920, 1080, gb(12)), 3);
        assert_eq!(workers(1920, 1080, gb(8)), 2);
        assert_eq!(workers(1920, 1080, gb(3)), 1);
        assert_eq!(workers(1920, 1200, gb(64)), 3);
        assert_eq!(workers(2560, 1440, gb(64)), 2);
        assert_eq!(workers(2560, 1440, gb(8)), 1);
        assert_eq!(workers(3840, 2160, gb(64)), 1);
        assert_eq!(workers(1920, 1080, None), 1);
        assert_eq!(workers(0, 0, gb(64)), 1);
        assert_eq!(share(VC::X264, 2, 48), ["--threads", "16"]);
        assert_eq!(share(VC::X265, 3, 24), ["--pools", "8"]);
        assert_eq!(share(VC::SvtAv1, 2, 24), ["--lp", "3"]);
        assert!(share(VC::X265, 1, 24).is_empty() && share(VC::NvencAv1, 2, 24).is_empty());
    }

    #[test]
    fn arguments_that_need_the_whole_file() {
        for s in ["--pass 1", "--stats=x.log", "--qpfile f", "--zones 0,9,q=3", "--frames 10", "--pas 2", "-p 1", "-p1"] {
            assert!(needs_whole_file(VC::X264, s), "{s}");
        }
        assert!(needs_whole_file(VC::X265, "--dolby-vision-rpu=\"a b.bin\""));
        for s in ["--vpp-subburn filename=a.ass", "--dynamic-rc start=100,end=200,qvbr=20", "--timecode", "--seek 10"] {
            assert!(needs_one_vceencc(s), "{s}");
        }
        assert!(!needs_one_vceencc("--pa --vbr 5000 --vpp-deband"));
        assert!(needs_whole_file(VC::SvtAv1, "--force-key-frames 10f") && needs_whole_file(VC::SvtAv1, "-n 5"));
        for s in ["", "--tune grain", "--keyint 240", "--aq-mode 3 --ref 5", "--frame-threads 2", "-p slow"] {
            assert!(!needs_whole_file(VC::X265, s), "{s}");
        }
        for s in ["--keyint infinite", "--keyint=-1", "--keyint 0", "-I -1", "-Iinfinite"] {
            assert!(endless_gop(s), "{s}");
        }
        assert!(!endless_gop("--keyint 240 --bframes 0") && !endless_gop("-I 250 --psy-rd 0"));
    }

    #[test]
    fn arguments_that_rule_out_chunks_only() {
        for s in ["--vbv-maxrate 9000", "--vbv-bufsize=9000", "--nal-hrd vbr", "--bitrate 900", "-B 900"] {
            assert!(one_piece(VC::X264, s) && !needs_whole_file(VC::X264, s), "{s}");
        }
        for s in ["--hrd", "--nalu-file x.txt", "--bitrate=900"] {
            assert!(one_piece(VC::X265, s) && !needs_whole_file(VC::X265, s), "{s}");
        }
        for s in ["--tbr 900", "--rc 1", "--mbr 900", "--roi-map-file r", "-c a.cfg", "--config=a.cfg"] {
            assert!(one_piece(VC::SvtAv1, s) && !needs_whole_file(VC::SvtAv1, s), "{s}");
        }
        assert!(one_piece(VC::X264, "--pass 1") && one_piece(VC::X265, "--keyint -1"));
        for s in ["", "--rc-lookahead 40 --crf 14", "--hist-scenecut", "--bframes 6"] {
            assert!(!one_piece(VC::X265, s), "{s}");
        }
    }

    const CRC: &str = "#software: Lavf\n#tb 0: 1001/24000\n0,          0,          0,        1,  3110400, 0x0a1b2c3d\n\
                       0,          1,          1,        1,  3110400, 0xffffffff\n";

    #[test]
    fn checksums_decide() {
        let scan = vec![(3110400, 1), (3110400, 0x0a1b2c3d), (3110400, 0xffffffff), (3110400, 2)];
        assert_eq!(parse_crc(CRC).unwrap(), scan[1..3]);
        assert!(same_pictures(&scan, 1, 2, CRC));
        assert!(!same_pictures(&scan, 0, 2, CRC), "shifted by one");
        assert!(!same_pictures(&scan, 1, 3, CRC), "one missing");
        assert!(!same_pictures(&scan, 3, 2, CRC), "past the end");
        assert!(!same_pictures(&scan, 1, 2, &CRC.replace("0xff", "0xfe")));
        assert!(!same_pictures(&scan, 1, 2, &CRC[..CRC.len() - 14]), "cut short");
        assert_eq!(parse_crc("garbage"), None);
    }

    #[test]
    fn cuts_become_frames() {
        let text = "frame:0    pts:83      pts_time:0.083\nlavfi.scd.mafd=0.000\nlavfi.scd.score=0.000\n\
                    frame:1    pts:125     pts_time:0.125\nlavfi.scd.mafd=40.1\nlavfi.scd.score=40.1\nlavfi.scd.time=0.125\n\
                    lavfi.scd.time=10.052\nlavfi.scd.time=x\n";
        let (first, cuts) = parse_cuts(text.as_bytes());
        assert_eq!((first, cuts.as_slice()), (0.083, [0.125, 10.052].as_slice()));
        assert_eq!(cut_frames(&cuts, phase(first, FPS), FPS), [3, 241]);
        assert_eq!(parse_cuts("".as_bytes()), (0.0, vec![]));
        assert!((phase(0.0125, 24.0) - 0.3).abs() < 1e-9 && (phase(0.03, 24.0) + 0.28).abs() < 1e-9);
        assert_eq!(seek_to(0, 0.2, 25.0), None);
        assert!((seek_to(500, 0.0, 25.0).unwrap() - 19.984).abs() < 1e-9);
    }

    #[test]
    fn parameter_sets() {
        let avc = [0, 0, 0, 1, 0x67, 1, 2, 0, 0, 0, 1, 0x68, 3, 0, 0, 1, 6, 9, 0, 0, 1, 0x65, 8, 0, 0, 1, 0x67, 7];
        assert_eq!(headers(VC::X264, &avc), [0, 0, 1, 0x67, 1, 2, 0, 0, 1, 0x68, 3]);
        let hevc = [0, 0, 1, 0x40, 1, 5, 0, 0, 1, 0x42, 1, 6, 0, 0, 1, 0x44, 1, 7, 0, 0, 1, 0x26, 1, 8];
        assert_eq!(headers(VC::X265, &hevc), hevc[..18]);
        let mut av1 = vec![0u8; 44];
        av1.extend([0x12, 0, 0x0a, 3, 7, 8, 9, 0x32, 1, 5]);
        assert_eq!(headers(VC::SvtAv1, &av1), [7, 8, 9]);
        assert!(headers(VC::SvtAv1, &av1[..40]).is_empty() && headers(VC::X264, &[]).is_empty());
    }

    fn ivf(width: u8, frames: &[&[u8]]) -> Vec<u8> {
        let mut v = b"DKIF\0\0\x20\0AV01".to_vec();
        v.extend([width, 0, 9, 0, 24, 0, 0, 0, 1, 0, 0, 0, frames.len() as u8, 0, 0, 0, 0, 0, 0, 0]);
        for (i, f) in frames.iter().enumerate() {
            v.extend((f.len() as u32).to_le_bytes());
            v.extend((i as u64).to_le_bytes());
            v.extend(*f);
        }
        v
    }

    #[test]
    fn ivf_join() {
        let (a, b) = (ivf(8, &[b"one", b"two"]), ivf(8, &[b"three"]));
        let (mut out, mut head) = (Vec::new(), None);
        append_ivf(&mut a.as_slice(), &mut out, 0, 2, 3, &mut head).unwrap();
        append_ivf(&mut b.as_slice(), &mut out, 2, 1, 3, &mut head).unwrap();
        assert_eq!(out, ivf(8, &[b"one", b"two", b"three"]));

        let fails = |d: &[u8], len: u64| append_ivf(&mut { d }, &mut Vec::new(), 2, len, 3, &mut head.clone()).is_err();
        assert!(!fails(&b, 1));
        assert!(fails(&b, 2) && fails(&a, 1), "frame count");
        assert!(fails(&b[..b.len() - 1], 1) && fails(&b[..40], 1) && fails(&b[..20], 1), "truncated");
        assert!(fails(&ivf(16, &[b"three"]), 1), "another size");
        let mut odd = b.clone();
        odd[36] = 1;
        assert!(fails(&odd, 1), "pts");
        assert!(fails(b"not an ivf file, but long enough to be one", 1));

        struct Full;
        impl Write for Full {
            fn write(&mut self, _: &[u8]) -> std::io::Result<usize> {
                Err(std::io::ErrorKind::StorageFull.into())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        assert!(matches!(append_ivf(&mut b.as_slice(), &mut Full, 0, 1, 1, &mut None), Err(JoinError::Io(_))));
        assert!(matches!(append_ivf(&mut &b[..20], &mut Full, 0, 1, 1, &mut None), Err(JoinError::Format(_))));
    }
}
