// The tests a new version passes before it is used.
use super::*;

const TEST_TIME: Duration = Duration::from_secs(5 * 60);
const FRAMES: usize = 24;
const NO_AMD: &str = "VCEEncC cannot be tested without an AMD graphics card";
const NO_INTEL: &str = "QSVEncC cannot be tested without Intel graphics";

impl Op<'_> {
    fn ffmpeg(&self, tools: &Tools, work: &Path, args: &[&str]) -> Result<(), Error> {
        let mut c = tools::command(&tools.ffmpeg);
        c.args(["-y", "-hide_banner", "-loglevel", "error", "-nostdin"]).args(args);
        if !cfg!(windows) && args.contains(&"avisynth") {
            script::find_avisynth(&mut c, &tools.avisynth).map_err(Error::Failed)?;
        }
        self.ok(c, work, "ffmpeg", TEST_TIME).map(drop)
    }

    /// The synthetic clip: 320x240, 24 pictures.
    fn clip(&self, tools: &Tools, work: &Path, ten_bit: bool, to: &[&str]) -> Result<(), Error> {
        let pix = if ten_bit { "yuv420p10le" } else { "yuv420p" };
        let frames = FRAMES.to_string();
        let mut a = vec!["-f", "lavfi", "-i", "testsrc2=size=320x240:rate=24", "-frames:v", &frames, "-pix_fmt", pix];
        a.extend(to);
        self.ffmpeg(tools, work, &a)
    }

    /// A hash per picture (or packet of sound) of `file`, as ffmpeg decodes it; the pictures must be 320x240.
    fn hashes(&self, tools: &Tools, work: &Path, file: &str, video: bool) -> Result<Vec<String>, Error> {
        let mut a = if file.ends_with(".avs") { vec!["-f", "avisynth"] } else { Vec::new() };
        a.extend(["-i", file, "-fps_mode", "passthrough", "-f", "framemd5", "frames.md5"]);
        self.ffmpeg(tools, work, &a)?;
        let path = work.join("frames.md5");
        let text = std::fs::read_to_string(&path).map_err(|e| Error::Failed(format!("{file} does not decode: {e}")))?;
        let _ = std::fs::remove_file(path);
        if video && !text.lines().any(|l| l.starts_with("#dimensions") && l.ends_with("320x240")) {
            return Err(Error::Failed(format!("{file} does not decode to 320x240")));
        }
        let lines = text.lines().filter(|l| !l.starts_with('#'));
        Ok(lines.filter_map(|l| l.rsplit(',').next()).map(|h| h.trim().to_string()).collect())
    }

    pub(super) fn test(&self, tool: Tool, tools: &Tools, work: &Path) -> Result<(), Error> {
        std::fs::create_dir_all(work).map_err(|e| cannot("create the test folder", e))?;
        match tool {
            Tool::Ffmpeg => self.test_ffmpeg(tools, work),
            Tool::Mkvtoolnix => self.test_mkvtoolnix(tools, work),
            Tool::X264 => self.test_encoder(VideoCodec::X264, true, &tools.x264, tools, work),
            Tool::X265 => self.test_encoder(VideoCodec::X265, true, &tools.x265, tools, work),
            Tool::SvtAv1 => self.test_encoder(VideoCodec::SvtAv1, true, &tools.svtav1, tools, work),
            Tool::Nvencc => self.test_nvencc(tools, work),
            // H.264 only: what a job asks of the others is tried before it
            Tool::Vceencc => self.test_encoder(VideoCodec::AmfH264, false, &tools.vceencc, tools, work),
            Tool::Qsvencc => self.test_encoder(VideoCodec::QsvH264, false, &tools.qsvencc, tools, work),
            Tool::Qaac => self.test_qaac(tools, work),
            Tool::Opus => self.test_opus(tools, work),
            Tool::DoviTool => self.test_dovi_tool(tools, work),
            Tool::Hdr10plusTool => self.test_hdr10plus_tool(tools, work),
            Tool::Avisynth => self.test_avisynth(tools, work),
            Tool::Bestsource => self.test_bestsource(tools, work),
        }
    }

    /// Puts ffmpeg and AviSynth.dll side by side in `work`, which is what opens an .avs; `tools` with that ffmpeg.
    /// Elsewhere `ffmpeg` says where the library is.
    fn beside(&self, tools: &Tools, work: &Path) -> Result<Tools, Error> {
        if !cfg!(windows) {
            return Ok(tools.clone());
        }
        let dlls = script::runtime_beside(&tools.avisynth, self.steps.has_vcrt());
        let dlls = dlls.iter().zip(VCRT_DLLS);
        for (from, name) in [(&tools.ffmpeg, "ffmpeg.exe"), (&tools.avisynth, "AviSynth.dll")].into_iter().chain(dlls) {
            let to = work.join(name);
            std::fs::hard_link(from, &to)
                .or_else(|e| if to.exists() { Err(e) } else { std::fs::copy(from, &to).map(drop) })
                .map_err(|e| cannot("prepare the test", e))?;
        }
        let mut linked = tools.clone();
        linked.ffmpeg = work.join("ffmpeg.exe");
        Ok(linked)
    }

    fn test_avisynth(&self, tools: &Tools, work: &Path) -> Result<(), Error> {
        let tools = self.beside(tools, work)?;
        let script = format!(
            "BlankClip(length={FRAMES}, width=320, height=240, pixel_type=\"YV12\", fps=24, audio_rate=0)\nShowFrameNumber()\n"
        );
        std::fs::write(work.join("test.avs"), script).map_err(|e| cannot("write the script", e))?;
        let h = self.hashes(&tools, work, "test.avs", true)?;
        if h.len() != FRAMES || h.iter().all(|x| *x == h[0]) {
            return Err(Error::Failed("AviSynth+ does not give the pictures of its script".into()));
        }
        Ok(())
    }

    fn test_bestsource(&self, tools: &Tools, work: &Path) -> Result<(), Error> {
        let plugin = script::plain(&tools.bestsource).ok_or_else(|| Error::Failed(ACCENTS.into()))?;
        let tools = self.beside(tools, work)?;
        self.clip(&tools, work, false, &["-c:v", "ffv1", "clip.mkv"])?;
        let text = format!("LoadPlugin(\"{plugin}\")\nBSVideoSource(\"clip.mkv\", cachemode=0)\n");
        std::fs::write(work.join("test.avs"), text).map_err(|e| cannot("write the script", e))?;
        let (from, to) = (self.hashes(&tools, work, "clip.mkv", true)?, self.hashes(&tools, work, "test.avs", true)?);
        if from.len() != FRAMES || from != to {
            return Err(Error::Failed("BestSource does not give the pictures back".into()));
        }
        let index = |e: std::fs::DirEntry| e.file_name().to_string_lossy().ends_with(".bsindex");
        if std::fs::read_dir(work).map_err(|e| cannot("read the test folder", e))?.flatten().any(index) {
            return Err(Error::Failed("BestSource left an index file".into()));
        }
        Ok(())
    }

    fn test_encoder(&self, codec: VideoCodec, ten_bit: bool, exe: &Path, tools: &Tools, work: &Path) -> Result<(), Error> {
        let mut options = codec.defaults();
        options.ten_bit &= ten_bit;
        self.clip(tools, work, options.ten_bit, &["-f", "yuv4mpegpipe", "-strict", "-1", "clip.y4m"])?;
        let out = format!("out.{}", encode::video_ext(codec));
        let mut color = Color::default();
        if codec == VideoCodec::SvtAv1 {
            // the HDR options differ between its versions
            color.mastering = Some(Mastering { r: (0.68, 0.32), g: (0.265, 0.69), b: (0.15, 0.06), white: (0.3127, 0.329), min: 0.0001, max: 1000.0 });
            color.cll = Some((1000, 400));
        }
        let mut c = tools::command(exe);
        c.args(encode::encoder_args(codec, &options, Content::Film, &color, (24, 1), &[], &out));
        let c = Self::prepare(c, work);
        // VCEEncC and QSVEncC can hang on an error
        let limit = if matches!(codec, VideoCodec::AmfH264 | VideoCodec::QsvH264) { MIN } else { TEST_TIME };
        let done = self.steps.run_input(c, &work.join("clip.y4m"), "Encoding", limit, self.ctl)?;
        if done.code != Some(0) {
            return Err(Error::Failed(format!("Encoding failed: {}", tail(&done.stderr))));
        }
        // SVT-AV1 4.3 reports one at presets 6 and up, which the encode notes; the default preset is below them
        if let Some(line) = done.stderr.lines().find(|l| l.contains("Svt[error]")) {
            return Err(Error::Failed(format!("Encoding failed: {line}")));
        }
        let n = self.hashes(tools, work, &out, true)?.len();
        if n != FRAMES {
            return Err(Error::Failed(format!("{n} pictures of {FRAMES}")));
        }
        Ok(())
    }

    /// Data put into an HEVC clip comes out again, one entry per picture.
    fn test_dovi_tool(&self, tools: &Tools, work: &Path) -> Result<(), Error> {
        let level6 = r#"{"max_display_mastering_luminance":1000,"min_display_mastering_luminance":1,"max_content_light_level":1000,"max_frame_average_light_level":400}"#;
        let config = format!(r#"{{"cm_version":"V40","length":{FRAMES},"level6":{level6}}}"#);
        std::fs::write(work.join("config.json"), config).map_err(|e| cannot("prepare the test", e))?;
        self.hevc_clip(tools, work)?;
        let steps: [&[&str]; 3] = [
            &["generate", "-j", "config.json", "-p", "8.1", "-o", "data.rpu"],
            &["inject-rpu", "-i", "clip.hevc", "-r", "data.rpu", "-o", "with.hevc"],
            &["extract-rpu", "-o", "back.rpu", "with.hevc"],
        ];
        self.hdr_steps(&tools.dovi_tool, "dovi_tool", work, &steps, "back.rpu", run::count_rpus)
    }

    fn test_hdr10plus_tool(&self, tools: &Tools, work: &Path) -> Result<(), Error> {
        let scene = |i: usize| {
            format!(
                r#"{{"LuminanceParameters":{{"AverageRGB":1000,"LuminanceDistributions":{{"DistributionIndex":[1,5,10,25,50,75,90,95,99],"DistributionValues":[1,5,10,25,50,75,90,95,99]}},"MaxScl":[1000,1000,1000]}},"NumberOfWindows":1,"TargetedSystemDisplayMaximumLuminance":0,"SceneFrameIndex":{i},"SceneId":0,"SequenceFrameIndex":{i}}}"#
            )
        };
        let scenes: Vec<String> = (0..FRAMES).map(scene).collect();
        let summary = format!(r#""SceneInfoSummary":{{"SceneFirstFrameIndex":[0],"SceneFrameNumbers":[{FRAMES}]}},"ToolInfo":{{"Tool":"test","Version":"1"}}"#);
        let data = format!(r#"{{"JSONInfo":{{"HDR10plusProfile":"A","Version":"1.0"}},"SceneInfo":[{}],{summary}}}"#, scenes.join(","));
        std::fs::write(work.join("data.json"), data).map_err(|e| cannot("prepare the test", e))?;
        self.hevc_clip(tools, work)?;
        let steps: [&[&str]; 2] = [&["inject", "-i", "clip.hevc", "-j", "data.json", "-o", "with.hevc"], &["extract", "-o", "back.json", "with.hevc"]];
        self.hdr_steps(&tools.hdr10plus_tool, "hdr10plus_tool", work, &steps, "back.json", run::count_scenes)
    }

    fn hevc_clip(&self, tools: &Tools, work: &Path) -> Result<(), Error> {
        self.clip(tools, work, true, &["-c:v", "libx265", "-x265-params", "log-level=error", "-f", "hevc", "clip.hevc"])
    }

    fn hdr_steps(&self, exe: &Path, name: &str, work: &Path, steps: &[&[&str]], back: &str, count: fn(std::fs::File) -> std::io::Result<u64>) -> Result<(), Error> {
        for args in steps {
            let mut c = tools::command(exe);
            c.args(*args);
            self.ok(c, work, name, TEST_TIME)?;
        }
        let n = std::fs::File::open(work.join(back)).and_then(count).map_err(|e| Error::Failed(format!("{name} wrote no data: {e}")))?;
        if n != FRAMES as u64 {
            return Err(Error::Failed(format!("{name}: data for {n} pictures of {FRAMES}")));
        }
        Ok(())
    }

    /// H.264 on every card; HEVC and AV1, and their 10 bits, only where the card encodes them.
    fn test_nvencc(&self, tools: &Tools, work: &Path) -> Result<(), Error> {
        self.test_encoder(VideoCodec::NvencH264, false, &tools.nvencc, tools, work)?;
        let mut c = tools::command(&tools.nvencc);
        c.arg("--check-features");
        let listed = self.ok(c, work, "NVEncC", MIN)?.stdout;
        // the app's encoder list reads the same lines
        if !listed.lines().any(|l| l.trim() == "Codec: H.264/AVC") {
            return Err(Error::Failed("NVEncC does not list its encoders as expected".into()));
        }
        for (codec, name) in [(VideoCodec::NvencHevc, "Codec: H.265/HEVC"), (VideoCodec::NvencAv1, "Codec: AV1")] {
            let mut section = listed.lines().map(str::trim).skip_while(|l| *l != name);
            if section.next().is_some() {
                let ten_bit = section.take_while(|l| !l.starts_with("Codec:")).any(|l| l.starts_with("10bit depth") && l.ends_with("yes"));
                self.test_encoder(codec, ten_bit, &tools.nvencc, tools, work)?;
            }
        }
        Ok(())
    }

    fn test_ffmpeg(&self, tools: &Tools, work: &Path) -> Result<(), Error> {
        for (kind, heading, names) in [("filter", "Filter ", FILTERS), ("encoder", "Encoder ", ENCODERS), ("decoder", "Decoder ", DECODERS)] {
            for name in names {
                let mut c = tools::command(&tools.ffmpeg);
                c.args(["-hide_banner", "-h"]).arg(format!("{kind}={name}"));
                // its exit code is 0 either way
                if !self.ok(c, work, "ffmpeg", MIN)?.stdout.starts_with(heading) {
                    return Err(Error::Failed(format!("ffmpeg has no {kind} {name}")));
                }
            }
        }

        self.clip(tools, work, true, &["-f", "yuv4mpegpipe", "-strict", "-1", "clip.y4m"])?;
        let mut c = tools::command(&tools.ffmpeg);
        c.args(encode::ffv1_args("ffv1.mkv"));
        let c = Self::prepare(c, work);
        let done = self.steps.run_input(c, &work.join("clip.y4m"), "ffmpeg", TEST_TIME, self.ctl)?;
        if done.code != Some(0) {
            return Err(Error::Failed(format!("ffmpeg failed: {}", tail(&done.stderr))));
        }
        let (from, to) = (self.hashes(tools, work, "clip.y4m", true)?, self.hashes(tools, work, "ffv1.mkv", true)?);
        if from.len() != FRAMES || from != to {
            return Err(Error::Failed("ffmpeg: FFV1 does not give the pictures back".into()));
        }

        // what the app reads of a file: -i, and the first picture's side data
        const HDR: &str = "log-level=none:colorprim=bt2020:transfer=smpte2084:colormatrix=bt2020nc:\
            master-display=G(13250,34500)B(7500,3000)R(34000,16000)WP(15635,16450)L(10000000,1):max-cll=1000,400";
        self.clip(tools, work, true, &["-c:v", "libx265", "-preset", "ultrafast", "-x265-params", HDR, "hdr.mkv"])?;
        let mut c = tools::command(&tools.ffmpeg);
        c.args(["-hide_banner", "-i", "hdr.mkv"]);
        // exits with an error: there is no output
        let text = self.run(c, work, "ffmpeg", MIN)?.stderr;
        let info = probe::parse_ffmpeg(&text);
        let read = info.streams.first().is_some_and(|s| {
            s.codec == "hevc"
                && s.video.as_ref().is_some_and(|v| {
                    let c = &v.color;
                    (v.width, v.height, v.fps) == (320, 240, Some((24, 1)))
                        && (c.primaries, c.transfer, c.matrix) == (Some(9), Some(16), Some(9))
                })
        });
        if !read || !text.contains("yuv420p10le") {
            return Err(Error::Failed("ffmpeg -i describes a file in a way that is not understood".into()));
        }
        let mut c = tools::command(&tools.ffmpeg);
        c.args(["-hide_banner", "-nostdin", "-i", "hdr.mkv", "-map", "0:0", "-frames:v", "1", "-vf", "showinfo", "-f", "null", "-"]);
        let mut color = Color::default();
        for line in self.ok(c, work, "ffmpeg", MIN)?.stderr.lines() {
            probe::parse_side_data(line, &mut color);
        }
        if color.mastering.is_none() || color.cll != Some((1000, 400)) {
            return Err(Error::Failed("ffmpeg shows the HDR data in a way that is not understood".into()));
        }
        Ok(())
    }

    fn test_mkvtoolnix(&self, tools: &Tools, work: &Path) -> Result<(), Error> {
        // mkvextract does not know every codec
        self.clip(tools, work, false, &["-c:v", "libx264", "-preset", "ultrafast", "clip.mkv"])?;
        std::fs::write(work.join("chapters.txt"), "CHAPTER01=00:00:00.000\nCHAPTER01NAME=One\n")
            .map_err(|e| cannot("write the chapters", e))?;
        let mut c = tools::command(&tools.mkvmerge);
        c.args(["-o", "out.mkv", "--chapters", "chapters.txt", "clip.mkv"]);
        self.ok(c, work, "mkvmerge", TEST_TIME)?;
        let mut c = tools::command(&tools.mkvmerge);
        c.args(["--ui-language", tools::ENGLISH, "-J", "out.mkv"]);
        let info = probe::parse_mkvmerge(&self.ok(c, work, "mkvmerge", MIN)?.stdout)?;
        if !info.supported || info.tracks.len() != 1 || info.chapters != 1 {
            return Err(Error::Failed("mkvmerge -J does not describe the muxed file".into()));
        }
        let mut c = tools::command(&tools.mkvextract);
        c.args(["out.mkv", "tracks", "0:track.bin"]);
        self.ok(c, work, "mkvextract", TEST_TIME)?;
        if !std::fs::metadata(work.join("track.bin")).is_ok_and(|m| m.len() > 0) {
            return Err(Error::Failed("mkvextract wrote no track".into()));
        }
        Ok(())
    }

    fn test_qaac(&self, tools: &Tools, work: &Path) -> Result<(), Error> {
        self.ffmpeg(tools, work, &["-f", "lavfi", "-i", "sine=duration=1", "-c:a", "pcm_f32le", "sound.wav"])?;
        let mut c = tools::command(&tools.qaac);
        c.args(encode::qaac_args(RateMode::Cvbr, 128, "", "out.m4a"));
        let c = Self::prepare(c, work);
        let done = self.steps.run_input(c, &work.join("sound.wav"), "qaac", TEST_TIME, self.ctl)?;
        if done.code != Some(0) {
            return Err(Error::Failed(format!("qaac failed: {}", tail(&done.stderr))));
        }
        if self.hashes(tools, work, "out.m4a", false)?.is_empty() {
            return Err(Error::Failed("qaac wrote no sound".into()));
        }
        Ok(())
    }

    fn test_opus(&self, tools: &Tools, work: &Path) -> Result<(), Error> {
        self.ffmpeg(tools, work, &["-f", "lavfi", "-i", "sine=duration=1", "-c:a", "pcm_f32le", "sound.wav"])?;
        let mut c = tools::command(&tools.opusenc);
        c.args(encode::opus_args(RateMode::Vbr, 128, "", "out.opus"));
        let c = Self::prepare(c, work);
        let done = self.steps.run_input(c, &work.join("sound.wav"), "opusenc", TEST_TIME, self.ctl)?;
        if done.code != Some(0) {
            return Err(Error::Failed(format!("opusenc failed: {}", tail(&done.stderr))));
        }
        if self.hashes(tools, work, "out.opus", false)?.is_empty() {
            return Err(Error::Failed("opusenc wrote no sound".into()));
        }
        Ok(())
    }

    pub(super) fn has_gpu(&self, exe: &Path) -> Result<(), Error> {
        let mut c = tools::command(exe);
        c.arg("--check-device");
        let done = self.run(c, &self.tmp()?, "NVEncC", MIN)?;
        if done.code != Some(0) || !format!("{}{}", done.stdout, done.stderr).contains("DeviceId") {
            return Err(Error::Failed(NO_GPU.into()));
        }
        Ok(())
    }

    /// Whether the PC has the graphics `tool` is for. They also encode through the open driver, which ffmpeg is
    /// not asked to use: a trial of its encoders would not tell.
    pub(super) fn has_card(&self, tool: Tool) -> Result<(), Error> {
        match self.steps.graphics(tool) {
            true => Ok(()),
            false => Err(Error::Failed(if tool == Tool::Vceencc { NO_AMD } else { NO_INTEL }.into())),
        }
    }
}

/// Whether the PC has graphics of the brand `tool` is for, by the kernel's list.
#[cfg(not(windows))]
pub(crate) fn graphics(tool: Tool) -> bool {
    let vendor = match tool {
        Tool::Vceencc => "0x1002",
        Tool::Qsvencc => "0x8086",
        _ => return engine::nvidia_driver(),
    };
    let nodes = std::fs::read_dir("/sys/class/drm").into_iter().flatten().flatten();
    let nodes = nodes.filter(|e| e.file_name().to_string_lossy().starts_with("renderD"));
    nodes.filter_map(|e| std::fs::read_to_string(e.path().join("device/vendor")).ok()).any(|v| v.trim() == vendor)
}

/// Whether the PC has graphics of the brand `tool` is for, by the present display devices: also a laptop's second
/// card, which has no screen of its own.
#[cfg(windows)]
pub(crate) fn graphics(tool: Tool) -> bool {
    use windows_sys::Win32::Devices::DeviceAndDriverInstallation::{
        SetupDiDestroyDeviceInfoList, SetupDiEnumDeviceInfo, SetupDiGetClassDevsW, SetupDiGetDeviceInstanceIdW, DIGCF_PRESENT,
        GUID_DEVCLASS_DISPLAY, SP_DEVINFO_DATA,
    };
    let vendor = match tool {
        Tool::Vceencc => "VEN_1002",
        Tool::Qsvencc => "VEN_8086",
        _ => return engine::nvidia_driver(),
    };
    // SAFETY: the list is closed below, once
    let list = unsafe { SetupDiGetClassDevsW(&GUID_DEVCLASS_DISPLAY, std::ptr::null(), std::ptr::null_mut(), DIGCF_PRESENT) };
    if list == -1 {
        return false;
    }
    // "PCI\VEN_1002&DEV_7480&..."
    let id = |i| {
        // SAFETY: a zeroed structure with its size is what the call fills; the text's length goes with it
        let mut d: SP_DEVINFO_DATA = unsafe { std::mem::zeroed() };
        d.cbSize = size_of::<SP_DEVINFO_DATA>() as u32;
        let mut text = [0u16; 512];
        (unsafe { SetupDiEnumDeviceInfo(list, i, &mut d) } != 0).then(|| {
            unsafe { SetupDiGetDeviceInstanceIdW(list, &d, text.as_mut_ptr(), text.len() as u32, std::ptr::null_mut()) };
            String::from_utf16_lossy(&text).to_uppercase()
        })
    };
    let found = (0..).map_while(id).any(|t| t.contains(vendor));
    unsafe { SetupDiDestroyDeviceInfoList(list) };
    found
}
