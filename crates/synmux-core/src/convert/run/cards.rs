// Which encoders this computer's cards can run.
use super::*;

/// Whether ffmpeg can encode with this encoder here: a few small pictures, thrown away.
pub fn encoder_works(tools: &Tools, name: &str, ctl: &Control) -> bool {
    capture_scoped(ctl, encoder_trial(&tools.ffmpeg, name)).is_ok_and(|r| r.code == 0)
}

pub(crate) fn encoder_trial(ffmpeg: &Path, name: &str) -> Command {
    let mut c = tools::command(ffmpeg);
    c.args(["-hide_banner", "-loglevel", "error", "-f", "lavfi", "-i", "color=black:s=1280x720:r=24", "-frames:v", "3"]);
    // Apple's are tried as a job runs them: a virtual Mac may refuse the constant quality or the profile
    match name {
        "h264_videotoolbox" => c.args(["-vf", "format=nv12", "-c:v", name, "-q:v", "58", "-profile:v", "high"]),
        "hevc_videotoolbox" => c.args(["-vf", "format=p010le", "-c:v", name, "-q:v", "58", "-profile:v", "main10"]),
        _ => c.args(["-vf", "format=nv12", "-c:v", name]),
    };
    c.args(["-f", "null", "-"]);
    c
}

/// The hardware encoders this computer has. It runs programs: not for the UI thread.
pub fn hardware_encoders(tools: &Tools, ctl: &Control) -> Vec<VideoCodec> {
    let nvidia = nvenc_encoders(tools, engine::nvidia_driver(), ctl);
    let works = |c: &VideoCodec| {
        // Apple's: only on a Mac, and no program of rigaya's has them
        if c.apple() {
            return cfg!(target_os = "macos") && c.ffmpeg_name().is_some_and(|n| encoder_works(tools, n, ctl));
        }
        c.ffmpeg_name().map_or_else(|| nvidia.contains(c), |n| encoder_works(tools, n, ctl) || rigaya_encodes(tools, *c, ctl))
    };
    VideoCodec::ALL.into_iter().filter(works).collect()
}

/// VCEEncC for an AMD codec, QSVEncC for an Intel one.
pub(super) fn rigaya_exe(tools: &Tools, codec: VideoCodec) -> &PathBuf {
    if matches!(codec, VideoCodec::AmfAv1 | VideoCodec::AmfHevc | VideoCodec::AmfH264) {
        &tools.vceencc
    } else {
        &tools.qsvencc
    }
}

/// What is to run an AMD or Intel encode.
#[derive(Debug, PartialEq)]
pub(super) enum Choice {
    Ffmpeg,
    Rigaya,
    /// the rigaya program if it can encode this, else ffmpeg
    Trial,
    /// the extra arguments are for the rigaya program, which is not installed
    Missing,
}

pub(super) fn program_choice(extra: &str, installed: bool) -> Choice {
    match quality::extra_style(extra) {
        quality::Style::Rigaya if installed => Choice::Rigaya,
        quality::Style::Rigaya => Choice::Missing,
        quality::Style::Neither if installed => Choice::Trial,
        _ => Choice::Ffmpeg,
    }
}

/// Whether the installed rigaya program of this codec encodes a few small pictures here.
fn rigaya_encodes(tools: &Tools, codec: VideoCodec, ctl: &Control) -> bool {
    let tools = tools.absolute();
    let exe = rigaya_exe(&tools, codec);
    if !exe.is_file() {
        return false;
    }
    let Ok(dir) = make_tmp(&std::env::temp_dir()) else { return false };
    let vo = VideoOptions { ten_bit: false, ..codec.defaults() };
    let works = rigaya_works(&tools, exe, codec, &vo, Content::Film, &Color::default(), (1280, 720), (24, 1), &dir, ctl);
    remove_tmp(&dir);
    works
}

/// Whether a rigaya program encodes black pictures of this kind with the line a job would give it. Its files go to
/// `dir` and are removed.
#[allow(clippy::too_many_arguments)]
pub(super) fn rigaya_works(
    tools: &Tools,
    exe: &Path,
    codec: VideoCodec,
    vo: &VideoOptions,
    content: Content,
    color: &Color,
    size: (u32, u32),
    fps: (u32, u32),
    dir: &Path,
    ctl: &Control,
) -> bool {
    const LIMIT: Duration = Duration::from_secs(60);
    let (clip, out) = ("trial.y4m", format!("trial.{}", encode::video_ext(codec)));
    // even, as the decoder crops
    let black = format!("color=black:s={}x{}:r={}/{}", size.0 & !1, size.1 & !1, fps.0, fps.1);
    let pix = if vo.ten_bit { "yuv420p10le" } else { "yuv420p" };
    let mut make = tools::command(&tools.ffmpeg);
    make.current_dir(dir).args(["-hide_banner", "-loglevel", "error", "-nostdin", "-y", "-f", "lavfi", "-i", &black]);
    make.args(["-frames:v", "8", "-pix_fmt", pix, "-strict", "-1", "-f", "yuv4mpegpipe", clip]);
    let mut args = encode::encoder_args(codec, Program::Rigaya, vo, content, color, fps, &[], &out);
    // the pictures come from the file: nothing is piped in
    if let Some(a) = args.iter_mut().find(|a| a.to_str() == Some("-")) {
        *a = clip.into();
    }
    let mut enc = tools::command(exe);
    enc.current_dir(dir).args(&args);
    let works = [(make, false), (enc, true)].into_iter().all(|(c, rigaya)| capture_within(ctl, c, LIMIT, rigaya).is_ok_and(|r| r.code == 0))
        && std::fs::metadata(dir.join(&out)).is_ok_and(|m| m.len() > 0);
    let _ = std::fs::remove_file(dir.join(clip));
    let _ = std::fs::remove_file(dir.join(&out));
    works
}

/// The NVIDIA encoders the cards have. While NVEncC is missing the driver alone tells: all of them, or none.
pub fn nvenc_encoders(tools: &Tools, driver: bool, ctl: &Control) -> Vec<VideoCodec> {
    let all = VideoCodec::ALL.into_iter().filter(|c| c.nvenc());
    if !driver {
        return Vec::new();
    }
    if !tools.nvencc.is_file() {
        return all.collect();
    }
    let ask = |args: &[&str]| {
        let mut c = tools::command(&tools.nvencc);
        c.args(args);
        capture_scoped(ctl, c).ok().filter(|r| r.code == 0).map(|r| r.stdout).unwrap_or_default()
    };
    // it tells of one card at a time, and picks a fitting one by itself when it encodes
    let listed: String = card_ids(&ask(&["--check-device"])).iter().map(|id| ask(&["--check-features", id])).collect();
    all.filter(|c| lists_codec(&listed, *c)).collect()
}

/// The card numbers in NVEncC's list, from lines such as "DeviceId #0: NVIDIA GeForce RTX 4060".
fn card_ids(listed: &str) -> Vec<&str> {
    let ids = listed.lines().filter_map(|l| l.trim().strip_prefix("DeviceId #")?.split(':').next());
    ids.filter(|id| !id.is_empty() && id.bytes().all(|b| b.is_ascii_digit())).collect()
}

/// Whether NVEncC's list of features has a section for this encoder.
fn lists_codec(listed: &str, codec: VideoCodec) -> bool {
    let name = match codec {
        VideoCodec::NvencH264 => "Codec: H.264/AVC",
        VideoCodec::NvencHevc => "Codec: H.265/HEVC",
        VideoCodec::NvencAv1 => "Codec: AV1",
        _ => return false,
    };
    listed.lines().any(|l| l.trim() == name)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_program_of_an_amd_or_intel_encode() {
        assert_eq!(program_choice("", true), Choice::Trial);
        assert_eq!(program_choice("", false), Choice::Ffmpeg);
        assert_eq!(program_choice("--pa", true), Choice::Rigaya);
        assert_eq!(program_choice("--pa", false), Choice::Missing);
        assert_eq!(program_choice("-g 48", true), Choice::Ffmpeg);
        assert_eq!(program_choice("-g 48 --pa", true), Choice::Rigaya);
    }

    #[test]
    fn the_formats_of_an_nvidia_card() {
        let old = "#0: NVIDIA GeForce GTX 960\r\nreader: raw, avhw [H.264/AVC, AV1]\r\nCodec: H.264/AVC\r\nMax Bframes 4\r\n\r\nCodec: H.265/HEVC\r\n  AV1:        nv12\r\n";
        let has = |text: &str| VideoCodec::ALL.into_iter().filter(|c| lists_codec(text, *c)).count();
        assert!(lists_codec(old, VideoCodec::NvencH264) && lists_codec(old, VideoCodec::NvencHevc));
        assert_eq!((has(old), has(&format!("{old}Codec: AV1\r\n")), has("")), (2, 3, 0));
        let two = "DeviceId #0: NVIDIA GeForce GTX 1060 (PCI Bus ID: 0000:01:00.0)\r\nDeviceId #1: NVIDIA GeForce RTX 4060\r\n";
        assert_eq!(card_ids(two), ["0", "1"]);
        assert!(card_ids("No device\nDeviceId #\n").is_empty());
    }
}
