// Automatic quality: which samples are encoded, how they are scored and how the number is searched. No process
// is started here.
use std::ffi::OsString;

use crate::convert::chunk::uses;
use crate::convert::encode::split_args;
use crate::media::model::{Color, Content, VideoCodec};

pub const SAMPLES: usize = 5;
pub const SECONDS: f64 = 3.0;

/// How far below its ceiling a sample may score.
const MARGIN: f64 = 1.0;

/// The qualities (best, worst) the search may choose from: a wrong score can do no more harm than this.
pub fn range(codec: VideoCodec, content: Content) -> (i32, i32) {
    let (lo, hi) = match codec {
        VideoCodec::X264 => (12, 17),
        VideoCodec::X265 => (11, 15),
        VideoCodec::SvtAv1 => (12, 22),
        VideoCodec::NvencH264 => (21, 28),
        c if c.ffmpeg_hw() => (16, 28), // unmeasured: wide, the search decides
        _ => (20, 27),
    };
    (lo, match content {
        Content::Anime => hi,
        Content::Film => hi + 1,
        Content::Grain => hi - 1,
    })
}

/// The highest number in lo..=hi that passes; `lo` when none does.
pub fn search<E>(lo: i32, hi: i32, mut passes: impl FnMut(i32) -> Result<bool, E>) -> Result<i32, E> {
    let (mut best, mut top) = (lo, hi);
    while best < top {
        let mid = (best + top + 1) / 2;
        if passes(mid)? {
            best = mid;
        } else {
            top = mid - 1;
        }
    }
    Ok(best)
}

/// The most numbers `search` can try.
pub fn steps(lo: i32, hi: i32) -> u32 {
    let n = (hi - lo + 1).max(1) as u32;
    u32::BITS - (n - 1).leading_zeros()
}

/// Why the quality cannot be found by measuring; None: it can. `dur` in seconds, 0: unknown.
pub fn skip_reason(codec: VideoCodec, color: &Color, dur: f64, extra: &str) -> Option<&'static str> {
    if matches!(color.transfer, Some(16) | Some(18)) {
        return Some("HDR");
    }
    if dur <= 0.0 {
        return Some("unknown length");
    }
    if dur < 10.0 {
        return Some("too short");
    }
    if own_rate(codec, extra) {
        return Some("set by the extra arguments");
    }
    None
}

/// Whether one of ffmpeg's options is there, with or without its stream (`-b:v`, `-b:v:0`): -quality is not -q.
pub fn uses_ffmpeg(extra: &str, options: &[&str]) -> bool {
    split_args(extra).iter().any(|a| options.contains(&a.split(':').next().unwrap_or(a)))
}

/// Whose options the extra arguments of an AMD or Intel encode are: VCEEncC's and QSVEncC's have two dashes.
#[derive(Debug, PartialEq)]
pub enum Style {
    Rigaya,
    Ffmpeg,
    Neither,
}

pub fn extra_style(extra: &str) -> Style {
    let args = split_args(extra);
    // `-1` is a value
    let has = |dashes: &str| args.iter().any(|a| a.strip_prefix(dashes).is_some_and(|r| r.starts_with(|c: char| c.is_ascii_alphabetic())));
    if has("--") {
        Style::Rigaya
    } else if has("-") {
        Style::Ffmpeg
    } else {
        Style::Neither
    }
}

/// Whether VCEEncC's or QSVEncC's rate mode is among the extra arguments.
pub fn rigaya_rate(extra: &str) -> bool {
    uses(extra, &["--cqp", "--icq", "--la-icq", "--cbr", "--vbr", "--qvbr", "--avbr", "--la", "--cbrhq", "--vbrhq", "--la-hrd", "--vcm"], &[])
}

/// Whether the extra arguments set the rate themselves.
pub fn own_rate(codec: VideoCodec, extra: &str) -> bool {
    if codec.ffmpeg_hw() {
        return uses_ffmpeg(
            extra,
            &["-rc", "-qp_i", "-qp_p", "-qp_b", "-qvbr_quality_level", "-global_quality", "-q", "-qscale", "-b", "-maxrate", "-look_ahead"],
        ) || rigaya_rate(extra)
            || uses(extra, &["--dynamic-rc", "--qvbr-quality", "--qvbr-q", "--max-bitrate"], &[]);
    }
    const RATE: &[&str] = &[
        "--crf", "--qp", "--bitrate", "--lossless", "--rc", "--tbr", "--cqp", "--cbr", "--vbr", "--qvbr", "--vbr-quality", "--cbrhq", "--vbrhq",
    ];
    uses(extra, RATE, &["-q", "-B"])
        || (codec == VideoCodec::SvtAv1 && uses(extra, &["--config"], &["-c"]))
        || (codec.nvenc() && uses(extra, &["--dynamic-rc"], &[]))
}

/// Where the samples start (seconds), spread over 10..90 % of the length.
pub fn starts(dur: f64) -> [f64; SAMPLES] {
    let (a, b) = (dur * 0.1, dur * 0.9 - SECONDS);
    std::array::from_fn(|i| a + (b - a) * i as f64 / (SAMPLES - 1) as f64)
}

pub fn sample_frames(fps: f64) -> u64 {
    ((SECONDS * fps).round() as u64).max(1)
}

/// `ceiling` is the source's score against itself: identical pictures do not always score 100.
pub fn good(score: f64, ceiling: f64) -> bool {
    score >= ceiling - MARGIN
}

/// What the encoder calls its quality number.
pub fn scale_name(codec: VideoCodec) -> &'static str {
    match codec {
        c if c.nvenc() => "QVBR",
        VideoCodec::AmfAv1 | VideoCodec::AmfHevc | VideoCodec::AmfH264 => "QP",
        c if c.apple() => "quality",
        c if c.ffmpeg_hw() => "ICQ",
        _ => "CRF",
    }
}

/// ffmpeg scoring `sample` (None: the source itself) against the source pictures on stdin. The log is a name
/// in the working folder: a path would need escaping. `strict`: scores are not cut off at 100, which hides losses
/// in motion, and banding is measured too.
pub fn score_args(sample: Option<&str>, size: (u32, u32), fps: (u32, u32), threads: usize, strict: bool, log: &str) -> Vec<OsString> {
    let model = if size.0.min(size.1) > 1440 { "vmaf_4k_v0.6.1" } else { "vmaf_v0.6.1" };
    // Pictures pair by number: the same clock on both sides, and not FRAME_RATE, which a raw stream may state
    // differently. The tags are made equal so that ffmpeg converts neither side.
    let same = format!("settb=AVTB,setpts=N*{}/{}/TB,setparams=range=tv:colorspace=bt709", fps.1, fps.0);
    // the quotes keep the backslash for the filter's own options, where it keeps the colon
    let model = if strict { format!("'version={model}\\:disable_clip=true':feature=name=cambi") } else { format!("version={model}") };
    let vmaf = format!("libvmaf=shortest=1:log_fmt=json:log_path={log}:pool=harmonic_mean:n_threads={threads}:model={model}");
    let mut a = vec!["-hide_banner", "-loglevel", "error", "-nostdin"];
    let graph = match sample {
        Some(s) => {
            a.extend(["-i", s]);
            format!("[0:v]{same}[d];[1:v]{same}[r];[d][r]{vmaf}")
        }
        None => format!("[0:v]{same},split[d][r];[d][r]{vmaf}"),
    };
    a.extend(["-f", "yuv4mpegpipe", "-i", "pipe:0", "-filter_complex", &graph, "-f", "null", "-"]);
    a.into_iter().map(OsString::from).collect()
}

/// The number of pictures compared, their harmonic mean and, if measured, their mean banding, from libvmaf's JSON log.
pub fn parse_score(json: &str) -> Option<(u64, f64, Option<f64>)> {
    let v: serde_json::Value = serde_json::from_str(json).ok()?;
    let n = v["frames"].as_array()?.len() as u64;
    let s = v["pooled_metrics"]["vmaf"]["harmonic_mean"].as_f64()?;
    let cambi = v["pooled_metrics"]["cambi"]["mean"].as_f64();
    (n > 0 && s.is_finite()).then_some((n, s, cambi))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn find(lo: i32, hi: i32, last_good: i32) -> (i32, u32) {
        let mut n = 0;
        let q = search(lo, hi, |q| {
            assert!(q > lo && q <= hi);
            n += 1;
            Ok::<bool, ()>(q <= last_good)
        });
        (q.unwrap(), n)
    }

    #[test]
    fn the_search_finds_the_last_good_number() {
        assert_eq!(find(12, 22, 99).0, 22, "all pass");
        assert_eq!(find(12, 22, 0).0, 12, "none pass");
        for (lo, hi) in [(12, 17), (11, 15), (12, 22), (16, 28), (5, 5)] {
            for good in lo..=hi {
                let (q, n) = find(lo, hi, good);
                assert_eq!(q, good);
                assert!(n <= steps(lo, hi));
            }
        }
        assert_eq!(search(1, 9, |_| Err::<bool, _>("broken")), Err("broken"));
    }

    #[test]
    fn ranges_follow_the_content() {
        assert_eq!(range(VideoCodec::X264, Content::Anime), (12, 17));
        assert_eq!(range(VideoCodec::X265, Content::Film), (11, 16));
        assert_eq!(range(VideoCodec::SvtAv1, Content::Grain), (12, 21));
        assert_eq!(range(VideoCodec::NvencAv1, Content::Anime), (20, 27));
        assert_eq!(range(VideoCodec::NvencHevc, Content::Anime), (20, 27));
        assert_eq!(range(VideoCodec::NvencH264, Content::Anime), (21, 28));
        assert_eq!(range(VideoCodec::AmfAv1, Content::Anime), (16, 28));
        assert_eq!(range(VideoCodec::QsvH264, Content::Anime), (16, 28));
    }

    #[test]
    fn the_hardware_encoders_scales_and_own_rates() {
        use VideoCodec as V;
        for (codec, name) in [(V::NvencHevc, "QVBR"), (V::NvencH264, "QVBR"), (V::AmfHevc, "QP"), (V::QsvAv1, "ICQ"), (V::VtHevc, "quality"), (V::X265, "CRF")] {
            assert_eq!(scale_name(codec), name);
        }
        for codec in [V::AmfAv1, V::AmfHevc, V::AmfH264, V::QsvAv1, V::QsvHevc, V::QsvH264, V::VtH264, V::VtHevc] {
            for s in ["-rc cbr", "-qp_i 20", "-qp_p 20", "-qp_b 20", "-qvbr_quality_level 20", "-global_quality 20", "-q 20", "-q:v 20", "-qscale:v 20", "-b 2M", "-b:v 2M", "-maxrate 3M", "-look_ahead 1", "-rc:v vbr_peak", "-qp_i:v 20", "-b:v:0 5M"] {
                assert!(own_rate(codec, s), "{s}");
            }
            for s in ["-quality speed", "-g 48", "-bf 0", "-c:v libx265 -preset ultrafast -x265-params log-level=none"] {
                assert!(!own_rate(codec, s), "{s}");
            }
        }
        for codec in [V::NvencHevc, V::NvencH264] {
            assert!(own_rate(codec, "--dynamic-rc 0:9,qvbr=20") && own_rate(codec, "--qvbr 20"));
        }
    }

    #[test]
    fn the_rates_of_vceencc_and_qsvencc() {
        use VideoCodec as V;
        for codec in [V::AmfAv1, V::AmfHevc, V::AmfH264, V::QsvAv1, V::QsvHevc, V::QsvH264] {
            for s in [
                "--cqp 20", "--icq 20", "--la-icq 20", "--cbr 900", "--vbr=900", "--qvbr 20", "--avbr 900", "--la 900", "--dynamic-rc 0:9,vbr=900",
                "--cbrhq 900", "--vbrhq 900", "--qvbr-quality 20", "--qvbr-q 20", "--la-hrd 900", "--vcm 900", "--max-bitrate 900",
            ] {
                assert!(own_rate(codec, s), "{s}");
            }
            for s in ["--pa", "--vbaq", "--extbrc", "--la-depth 40", "--quality best"] {
                assert!(!own_rate(codec, s), "{s}");
            }
        }
    }

    #[test]
    fn whose_the_extra_arguments_are() {
        for (extra, style) in [
            ("-g 48", Style::Ffmpeg),
            ("-bf -1", Style::Ffmpeg),
            ("--pa", Style::Rigaya),
            ("-g 48 --pa", Style::Rigaya),
            ("--vpp-deband -1:-1", Style::Rigaya),
            ("-1:-1", Style::Neither),
            ("", Style::Neither),
        ] {
            assert_eq!(extra_style(extra), style, "{extra}");
        }
    }

    #[test]
    fn the_ceiling_counts_not_100() {
        assert!(good(96.5, 97.4) && good(96.4, 97.4) && !good(96.3, 97.4));
        assert!(!good(98.9, 100.0));
    }

    #[test]
    fn what_cannot_be_measured() {
        let c = |t| Color { transfer: t, ..Default::default() };
        let x264 = VideoCodec::X264;
        assert_eq!(skip_reason(x264, &c(Some(16)), 100.0, ""), Some("HDR"));
        assert_eq!(skip_reason(x264, &c(Some(18)), 100.0, ""), Some("HDR"));
        assert_eq!(skip_reason(x264, &c(None), 0.0, ""), Some("unknown length"));
        assert_eq!(skip_reason(x264, &c(None), 9.9, ""), Some("too short"));
        let skips = |codec, extra: &str| skip_reason(codec, &c(Some(1)), 100.0, extra).is_some();
        for s in ["--crf=20", "--bitrate 900", "-B 900", "-q 20"] {
            assert!(skips(x264, s), "{s}");
        }
        for s in ["--tbr 900", "--rc 1", "--config a.cfg", "-c a.cfg"] {
            assert!(skips(VideoCodec::SvtAv1, s), "{s}");
        }
        for s in ["--dynamic-rc 0:9,qvbr=20", "--qvbr 20", "--cqp 30", "--cbrhq 1", "--vbrhq 1"] {
            assert!(skips(VideoCodec::NvencAv1, s), "{s}");
        }
        assert!(!skips(VideoCodec::NvencAv1, "--max-bitrate 9000 --vbv-bufsize 9000"));
        for s in ["--tune grain", "--vbv-maxrate 9000 --vbv-bufsize 9000", "--nal-hrd vbr", "--nalu-file x", "--roi-map-file r", "--rc-lookahead 40"] {
            assert!(!skips(x264, s) && !skips(VideoCodec::X265, s) && !skips(VideoCodec::SvtAv1, s), "{s}");
        }
    }

    #[test]
    fn samples_stay_inside() {
        for d in [10.0, 60.0, 1440.0] {
            let s = starts(d);
            assert!((s[0] - d * 0.1).abs() < 1e-9 && s[SAMPLES - 1] + SECONDS <= d * 0.9 + 1e-9);
            assert!(s.windows(2).all(|w| w[0] < w[1]));
        }
        assert_eq!(sample_frames(24000.0 / 1001.0), 72);
    }

    #[test]
    fn scores() {
        let j = r#"{"frames":[{"frameNum":0},{"frameNum":1}],"pooled_metrics":{"vmaf":{"min":90.0,"harmonic_mean":95.5}}}"#;
        assert_eq!(parse_score(j), Some((2, 95.5, None)));
        let j = r#"{"frames":[{"frameNum":0}],"pooled_metrics":{"cambi":{"mean":1.25},"vmaf":{"harmonic_mean":95.5}}}"#;
        assert_eq!(parse_score(j), Some((1, 95.5, Some(1.25))));
        assert_eq!(parse_score("{}"), None);
        assert_eq!(parse_score(""), None);
        let line = |s, h| score_args(s, (h * 16 / 9, h), (25, 1), 8, false, "q.json").iter().map(|x| x.to_string_lossy().into_owned()).collect::<Vec<_>>().join(" ");
        assert!(line(Some("s.264"), 1440).contains("-i s.264 -f yuv4mpegpipe -i pipe:0"));
        assert!(line(Some("s.264"), 1440).contains("model=version=vmaf_v0.6.1"));
        assert!(line(None, 1080).contains("libvmaf=shortest=1:") && !line(None, 1080).contains("cambi"));
        for (height, model) in [(1080, "vmaf_v0.6.1"), (2160, "vmaf_4k_v0.6.1")] {
            let strict = score_args(None, (height * 16 / 9, height), (25, 1), 8, true, "q.json");
            let end = format!(r":model='version={model}\:disable_clip=true':feature=name=cambi");
            assert!(strict.iter().any(|a| a.to_string_lossy().ends_with(&end)));
        }
        assert!(line(None, 2160).contains("split[d][r]") && line(None, 2160).contains("vmaf_4k_v0.6.1"));
        // a turned picture: the smaller side picks the model
        let turned = score_args(None, (1080, 1920), (25, 1), 8, false, "q.json");
        assert!(turned.iter().any(|a| a.to_string_lossy().ends_with("model=version=vmaf_v0.6.1")));
    }
}
