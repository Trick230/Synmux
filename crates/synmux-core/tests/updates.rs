// The tool updates with fake curl, tar and tools: no network. A fake program is a file holding its version. The
// ignored tests at the end use the real ones, under build/test.
#![cfg(windows)]
use std::cell::{Cell, RefCell};
use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use synmux_core::tools::engine::{sha256_hex, vcrt_in, Done, Error, Real, Steps};
use synmux_core::media::probe;
use synmux_core::convert::run::Control;
use synmux_core::tools::Tools;
use synmux_core::tools::updates::*;

static N: AtomicU32 = AtomicU32::new(0);

const DAY: u64 = 86_400;
/// Tool, repository, folder of the user's own file, its programs.
const TOOLS: [(Tool, &str, &str, &[&str]); 14] = [
    (Tool::Ffmpeg, "FFmpeg-Builds/FFmpeg-Builds", "ffmpeg", &["ffmpeg.exe"]),
    (Tool::Mkvtoolnix, "", "mkvtoolnix", &["mkvmerge.exe", "mkvextract.exe"]),
    (Tool::X264, "Patman86/x264-Mod-by-Patman", "x264", &["x264.exe"]),
    (Tool::X265, "Patman86/x265-Mod-by-Patman", "x265", &["x265.exe"]),
    (Tool::SvtAv1, "5fish/SVT-AV1", "svtav1", &["SvtAv1EncApp.exe"]),
    (Tool::Nvencc, "rigaya/NVEnc", "nvencc", &["NVEncC64.exe"]),
    (Tool::Vceencc, "rigaya/VCEEnc", "vceencc", &["VCEEncC64.exe"]),
    (Tool::Qsvencc, "rigaya/QSVEnc", "qsvencc", &["QSVEncC64.exe"]),
    (Tool::Qaac, "nu774/qaac", "qaac", &["qaac64.exe"]),
    (Tool::Opus, "Trick230/synmux-tools", "opus", &["opusenc.exe"]),
    (Tool::DoviTool, "quietvoid/dovi_tool", "dovi_tool", &["dovi_tool.exe"]),
    (Tool::Hdr10plusTool, "quietvoid/hdr10plus_tool", "hdr10plus_tool", &["hdr10plus_tool.exe"]),
    (Tool::Avisynth, "AviSynth/AviSynthPlus", "avisynth", &["AviSynth.dll"]),
    (Tool::Bestsource, "vapoursynth/bestsource", "bestsource", &["BestSource.dll"]),
];
/// The programs: the user has no file of their own for the HDR tools and the two DLLs after them.
const PROGRAMS: usize = 10;

/// Whether the user has a file of their own: not for the DLLs, nor for VCEEncC and QSVEncC.
fn owned(tool: Tool) -> bool {
    (tool as usize) < PROGRAMS && !matches!(tool, Tool::Vceencc | Tool::Qsvencc)
}

fn original(tool: Tool) -> &'static str {
    ["100", "102.0", "0.165.100", "4.3+1", "2.3.1", "9.35", "9.25", "8.40", "3.07", "1.5.2+0", "2.3.5", "1.7.2", "3.7.5", "22"][tool as usize]
}

fn newer(tool: Tool) -> &'static str {
    ["101", "104.0", "0.165.101", "4.3+2", "2.3.2", "9.44", "9.26", "8.41", "3.08", "1.6.1+0", "2.3.6", "1.7.3", "3.7.6", "23"][tool as usize]
}

const VCRT: &[u8] = b"fake vcrt";
const VCRT_FILE: &str = "msvc_runtime-14.51.36231-cp314-cp314-win_amd64.whl";
const DLLS: [&str; 8] = [
    "msvcp140.dll", "msvcp140_1.dll", "msvcp140_2.dll", "msvcp140_atomic_wait.dll", "msvcp140_codecvt_ids.dll",
    "vcruntime140.dll", "vcruntime140_1.dll", "vcruntime140_threads.dll",
];

/// An opusenc version "1.6.1+0" as its file name and --version write it.
fn libopus(version: &str) -> &str {
    version.strip_suffix("+0").unwrap_or(version)
}

fn unix_now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs()
}

fn civil(t: u64) -> (u64, u64, u64, u64, u64, u64) {
    let z = t / DAY + 719_468;
    let (era, doe) = (z / 146_097, z % 146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (yoe + era * 400 + u64::from(m <= 2), m, doy - (153 * mp + 2) / 5 + 1, t % DAY / 3600, t % 3600 / 60, t % 60)
}

fn iso(days_ago: u64) -> String {
    let (y, m, d, h, min, s) = civil(unix_now() - days_ago * DAY);
    format!("{y:04}-{m:02}-{d:02}T{h:02}:{min:02}:{s:02}Z")
}

#[derive(Clone)]
struct Release {
    version: String,
    age: u64,
    asset_age: u64,
    draft: bool,
    prerelease: bool,
    digest: bool,
    tag: Option<String>,
    name: Option<String>,
    url: Option<String>,
    /// the name of a second asset, listed first
    also: Option<String>,
}

fn release(version: &str) -> Release {
    Release {
        version: version.into(),
        age: 10,
        asset_age: 10,
        draft: false,
        prerelease: false,
        digest: true,
        tag: None,
        name: None,
        url: None,
        also: None,
    }
}

impl Release {
    fn tag(&self, tool: Tool) -> String {
        let v = &self.version;
        self.tag.clone().unwrap_or_else(|| match tool {
            Tool::Ffmpeg => format!("autobuild-{v}"),
            Tool::SvtAv1 | Tool::Qaac | Tool::Avisynth => format!("v{v}"),
            Tool::Bestsource => format!("R{v}"),
            Tool::Opus => format!("winopusenc-{}", libopus(v)),
            _ => v.clone(),
        })
    }

    fn name(&self, tool: Tool) -> String {
        let v = &self.version;
        self.name.clone().unwrap_or_else(|| match tool {
            Tool::Ffmpeg => format!("ffmpeg-N-{v}-gabc123-win64-gpl.zip"),
            Tool::X264 => format!("x264-{v}-abc-.Mod-by-Patman.-x64-clang22.1.8.7z"),
            Tool::X265 => format!("x265-{v}-abc-.Mod-by-Patman.-x64-avx2-clang22.1.8.7z"),
            Tool::SvtAv1 => "Windows_x86-64_x86-64-v3+znver2.tar.xz".into(),
            Tool::Nvencc => format!("NVEncC_{v}_x64.7z"),
            Tool::Vceencc => format!("VCEEncC_{v}_x64.7z"),
            Tool::Qsvencc => format!("QSVEncC_{v}_x64.7z"),
            Tool::Qaac => format!("qaac_{v}.zip"),
            Tool::Opus => format!("winopusenc-{}-windows-x64.zip", libopus(v)),
            Tool::Mkvtoolnix => format!("mkvtoolnix-64-bit-{v}.7z"),
            Tool::Avisynth => format!("AviSynthPlus_{v}_20261025-filesonly.7z"),
            Tool::DoviTool => format!("dovi_tool-{v}-x86_64-pc-windows-msvc.zip"),
            Tool::Hdr10plusTool => format!("hdr10plus_tool-{v}-x86_64-pc-windows-msvc.zip"),
            Tool::Bestsource => format!("BestSource-R{v}-win64-msvc.zip"),
        })
    }

    fn url(&self, tool: Tool) -> String {
        self.url.clone().unwrap_or_else(|| {
            let repo = TOOLS[tool as usize].1;
            format!("https://github.com/{repo}/releases/download/{}/{}", self.tag(tool), self.name(tool).replace('+', "%2B"))
        })
    }

    fn archive(&self, tool: Tool) -> Vec<u8> {
        format!("{}|{}", tool as usize, self.version).into_bytes()
    }

    fn json(&self, tool: Tool) -> serde_json::Value {
        let digest = self.digest.then(|| format!("sha256:{}", sha256_hex(&self.archive(tool))));
        let mut json = serde_json::json!({
            "tag_name": self.tag(tool), "draft": self.draft, "prerelease": self.prerelease, "published_at": iso(self.age),
            "assets": [{ "name": self.name(tool), "updated_at": iso(self.asset_age), "digest": digest, "size": 100,
                         "browser_download_url": self.url(tool) }],
        });
        if let Some(name) = &self.also {
            let mut other = json["assets"][0].clone();
            other["name"] = name.as_str().into();
            other["browser_download_url"] = "https://example.com/other".into();
            json["assets"].as_array_mut().unwrap().insert(0, other);
        }
        json
    }
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum At {
    List,
    Download,
    Runtime,
    Unpack,
    Version,
    Test,
    AfterTest,
}

struct Fake {
    releases: RefCell<[Vec<Release>; 14]>,
    /// ffmpeg versions that cannot open an .avs
    no_demuxer: RefCell<Vec<String>>,
    offline: RefCell<Vec<Tool>>,
    tampered: Cell<bool>,
    /// versions whose download is not the one published
    wrong_hash: RefCell<Vec<String>>,
    /// MKVToolNix versions that sha256sums.txt has no line for
    no_mkv_sha: RefCell<Vec<String>>,
    /// the download cannot be read, as when an antivirus holds it
    unreadable: Cell<bool>,
    missing_exe: Cell<bool>,
    link: Cell<bool>,
    wrong_version: Cell<bool>,
    /// versions whose encoding, muxing or filters do not work
    bad: RefCell<Vec<String>>,
    /// qaac versions whose --check asks for Apple's files whatever is there, hangs or crashes
    lacks: RefCell<Vec<String>>,
    hangs: RefCell<Vec<String>>,
    crashes: RefCell<Vec<String>>,
    /// written while something downloads
    drop_in: RefCell<Option<PathBuf>>,
    /// SVT-AV1 versions that report an error and exit 0
    svt_error: RefCell<Vec<String>>,
    /// the new version's test takes too long
    slow: Cell<bool>,
    /// versions whose download is a 404
    not_found: RefCell<Vec<String>>,
    /// versions whose encoding takes too long, and those during whose encoding the user cancels
    stuck: RefCell<Vec<String>>,
    cancel_on: RefCell<Vec<String>>,
    /// tar fails; with what its --version prints
    tar_fails: Cell<Option<&'static str>>,
    gpu: Cell<bool>,
    nvenc: Cell<bool>,
    cpu: Cell<Cpu>,
    /// whether there is AMD and Intel graphics
    amd: Cell<bool>,
    intel: Cell<bool>,
    signed: Cell<bool>,
    /// Windows has the Visual C++ runtime
    has_vcrt: Cell<bool>,
    /// PyPI cannot be reached
    no_pypi: Cell<bool>,
    bad_vcrt: Cell<bool>,
    /// a DLL whose signature is refused
    unsigned: Cell<Option<&'static str>>,
    cancel: Cell<Option<At>>,
    calls: RefCell<Vec<String>>,
}

impl Fake {
    /// Every tool has one newer release.
    fn new() -> Fake {
        Fake {
            releases: RefCell::new(TOOLS.map(|t| vec![release(newer(t.0))])),
            no_demuxer: RefCell::default(),
            offline: RefCell::default(),
            tampered: Cell::new(false),
            wrong_hash: RefCell::default(),
            no_mkv_sha: RefCell::default(),
            unreadable: Cell::new(false),
            missing_exe: Cell::new(false),
            link: Cell::new(false),
            wrong_version: Cell::new(false),
            bad: RefCell::default(),
            lacks: RefCell::default(),
            hangs: RefCell::default(),
            crashes: RefCell::default(),
            drop_in: RefCell::default(),
            svt_error: RefCell::default(),
            slow: Cell::new(false),
            not_found: RefCell::default(),
            stuck: RefCell::default(),
            cancel_on: RefCell::default(),
            tar_fails: Cell::new(None),
            gpu: Cell::new(true),
            nvenc: Cell::new(true),
            cpu: Cell::new(Cpu::Avx2),
            amd: Cell::new(false),
            intel: Cell::new(false),
            signed: Cell::new(true),
            has_vcrt: Cell::new(true),
            no_pypi: Cell::new(false),
            bad_vcrt: Cell::new(false),
            unsigned: Cell::new(None),
            cancel: Cell::new(None),
            calls: RefCell::default(),
        }
    }

    fn set(&self, tool: Tool, releases: Vec<Release>) {
        self.releases.borrow_mut()[tool as usize] = releases;
    }

    fn count(&self, what: &str) -> usize {
        self.calls.borrow().iter().filter(|c| *c == what).count()
    }

    fn log(&self, what: &str) {
        self.calls.borrow_mut().push(what.into());
    }

    fn cancel_at(&self, at: At, ctl: &Control) -> Result<(), Error> {
        if self.cancel.get() == Some(at) {
            ctl.cancel();
            return Err(Error::Cancelled);
        }
        Ok(())
    }

    fn curl(&self, url: &str, to: &Path, ctl: &Control) -> Result<Done, Error> {
        let releases = self.releases.borrow();
        let found = TOOLS.iter().find_map(|&(tool, repo, ..)| {
            let listed = if tool == Tool::Mkvtoolnix {
                url.starts_with("https://mkvtoolnix.download/") && !url.ends_with(".7z")
            } else {
                url.starts_with(&format!("https://api.github.com/repos/{repo}/releases?"))
            };
            listed.then_some(tool)
        });
        if let Some(tool) = found {
            self.cancel_at(At::List, ctl)?;
            self.log("list");
            if self.offline.borrow().contains(&tool) {
                return done(6, "");
            }
            let list = &releases[tool as usize];
            let text = if tool != Tool::Mkvtoolnix {
                serde_json::Value::from(list.iter().map(|r| r.json(tool)).collect::<Vec<_>>()).to_string()
            } else if url.ends_with("sha256sums.txt") {
                let none = self.no_mkv_sha.borrow();
                list.iter()
                    .filter(|r| !none.contains(&r.version))
                    .map(|r| format!("{}  {}\n", sha256_hex(&r.archive(tool)), r.name(tool)))
                    .collect()
            } else if url.ends_with("/releases/") {
                list.iter().map(|r| format!("<a href=\"./{}/\">{0}/</a>\n<time datetime=\"{}\">", r.version, iso(r.age))).collect()
            } else {
                let v = url.trim_end_matches('/').rsplit('/').next().unwrap();
                let r = list.iter().find(|r| r.version == v).unwrap();
                format!("<tr><td><a href=\"./{}\">x</a></td>\n<td><time datetime=\"{}\"></td></tr>", r.name(tool), iso(r.asset_age))
            };
            std::fs::write(to, text).unwrap();
            return done(0, "");
        }
        if url.ends_with(VCRT_FILE) {
            assert!(url.starts_with("https://files.pythonhosted.org/"), "{url}");
            self.cancel_at(At::Runtime, ctl)?;
            self.log("get-vcrt");
            if self.no_pypi.get() {
                return done(6, "");
            }
            std::fs::write(to, if self.bad_vcrt.get() { b"other".as_slice() } else { VCRT }).unwrap();
            return done(0, "");
        }
        self.cancel_at(At::Download, ctl)?;
        for (i, list) in releases.iter().enumerate() {
            let tool = TOOLS[i].0;
            let is = |r: &&Release| match tool {
                Tool::Mkvtoolnix => url == format!("https://mkvtoolnix.download/windows/releases/{}/{}", r.version, r.name(tool)),
                _ => url == r.url(tool),
            };
            if let Some(r) = list.iter().find(is) {
                self.log("download");
                if self.not_found.borrow().contains(&r.version) {
                    let stderr = "curl: (22) The requested URL returned error: 404".into();
                    return Ok(Done { code: Some(22), stdout: String::new(), stderr });
                }
                if self.unreadable.get() {
                    std::fs::create_dir(to).unwrap();
                    return done(0, "");
                }
                let wrong = self.tampered.get() || self.wrong_hash.borrow().contains(&r.version);
                std::fs::write(to, if wrong { b"other".to_vec() } else { r.archive(tool) }).unwrap();
                if let Some(path) = self.drop_in.borrow().as_ref() {
                    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
                    std::fs::write(path, "user").unwrap();
                }
                return done(0, "");
            }
        }
        panic!("unexpected URL {url}");
    }
}

/// Whether the fake qaac finds Apple's DLLs: in the first folder of its PATH, or beside it.
fn apple_files(cmd: &Command) -> bool {
    let path = cmd.get_envs().find(|(n, _)| n.eq_ignore_ascii_case("PATH")).and_then(|(_, v)| v);
    let first = path.and_then(|v| std::env::split_paths(v).next());
    let beside = Path::new(cmd.get_program()).with_file_name("QTfiles64");
    first.into_iter().chain([beside]).any(|d| d.join("CoreAudioToolbox.dll").is_file())
}

fn done(code: i32, stdout: &str) -> Result<Done, Error> {
    Ok(Done { code: Some(code), stdout: stdout.into(), stderr: if code == 0 { String::new() } else { "boom".into() } })
}

fn args_of(cmd: &Command) -> (String, Vec<String>) {
    let exe = Path::new(cmd.get_program());
    assert!(exe.is_absolute(), "{exe:?}");
    let env = |k: &str| cmd.get_envs().find(|(n, _)| n.eq_ignore_ascii_case(k)).and_then(|(_, v)| v).map(PathBuf::from);
    assert!(env("TEMP").is_some() && env("TEMP") == env("TMP"), "{exe:?}");
    let name = exe.file_stem().and_then(OsStr::to_str).unwrap().to_string();
    (name, cmd.get_args().map(|a| a.to_string_lossy().into_owned()).collect())
}

/// What a fake program holds; None for the real ones of System32.
fn content(cmd: &Command) -> String {
    std::fs::read_to_string(cmd.get_program()).unwrap_or_default()
}

impl Steps for Fake {
    fn run(&self, cmd: Command, _: &str, _: Duration, ctl: &Control) -> Result<Done, Error> {
        let (name, args) = args_of(&cmd);
        let has = |a: &str| args.iter().any(|x| x == a);
        let after = |a: &str| args[args.iter().position(|x| x == a).unwrap() + 1].clone();
        let cwd = cmd.get_current_dir().unwrap().to_path_buf();
        if name == "curl" {
            assert!(args[0] == "-q" && has("--globoff") && has("--max-filesize"));
            return self.curl(args.last().unwrap(), Path::new(&after("-o")), ctl);
        }
        if name == "tar" {
            if args == ["--version"] {
                return done(0, self.tar_fails.get().unwrap());
            }
            if cwd.ends_with("vcrt") {
                self.log("tar-vcrt");
                assert_eq!(args[..2], ["-xf".to_string(), format!("..\\{VCRT_FILE}")]);
                assert!(cwd.join(&args[1]).is_file() && args.len() == 2 + DLLS.len(), "{args:?}");
                for (member, dll) in args[2..].iter().zip(DLLS) {
                    assert_eq!(member, &format!("msvc_runtime-14.51.36231.data/data/Scripts/{dll}"));
                    std::fs::create_dir_all(cwd.join(member).parent().unwrap()).unwrap();
                    std::fs::write(cwd.join(member), "vcrt").unwrap();
                }
                return done(0, "");
            }
            self.cancel_at(At::Unpack, ctl)?;
            self.log("tar");
            assert_eq!(args[..2], ["-xf", "..\\tmp\\archive"]);
            if self.tar_fails.get().is_some() {
                return done(1, "");
            }
            let archive = std::fs::read_to_string(cwd.join("../tmp/archive")).unwrap();
            let (i, v) = archive.trim_start_matches("PK\u{3}\u{4}").split_once('|').unwrap();
            let (tool, _, _, exes) = TOOLS[i.parse::<usize>().unwrap()];
            if self.link.get() {
                let target = cwd.parent().unwrap().join("tmp");
                let made = Command::new("cmd").args(["/c", "mklink", "/J"]).arg(cwd.join("link")).arg(target).output().unwrap();
                assert!(made.status.success());
            }
            if tool == Tool::Nvencc {
                std::fs::write(cwd.join("passed"), "version=999\n").unwrap();
            }
            let v = if self.wrong_version.get() { "1.0" } else { v };
            for exe in exes.iter().skip(usize::from(self.missing_exe.get())) {
                // the DLL in BestSource's archive is named after its version
                let name = match tool {
                    Tool::Bestsource => format!("BestSource-R{v}-win64-msvc.dll"),
                    _ => exe.to_string(),
                };
                std::fs::write(cwd.join(name), v).unwrap();
            }
            return done(0, "");
        }
        let content = content(&cmd);
        if name == "qaac64" && has("--check") {
            if self.hangs.borrow().contains(&content) {
                return Err(Error::Failed("qaac took longer than 10 s and was stopped".into()));
            }
            if self.crashes.borrow().contains(&content) {
                return done(-1073741819, "");
            }
            if self.lacks.borrow().contains(&content) || !apple_files(&cmd) {
                let stderr = "ERROR: CoreAudioToolbox.dll: not found\n".into();
                return Ok(Done { code: Some(2), stdout: String::new(), stderr });
            }
            return done(0, &format!("qaac {content}, CoreAudioToolbox 7.10.9.0"));
        }
        let version = match name.as_str() {
            "ffmpeg" if has("-version") => Some(format!("ffmpeg version N-{content}-gabc Copyright")),
            "mkvmerge" if has("--version") => Some(format!("mkvmerge v{content} ('x') 64-bit")),
            "x264" if has("--version") => Some(format!("x264 {content} b35605a")),
            "x265" if has("--version") => Some(format!("x265 [info]: HEVC encoder version {content}-abc [Mod]")),
            "SvtAv1EncApp" if has("--version") => Some(format!("SVT-AV1 [5fish] v{content} (release)")),
            "NVEncC64" if has("--version") => Some(format!("NVEncC (x64) {content} (r1) by rigaya")),
            "VCEEncC64" if has("--version") => Some(format!("VCEEnc (x64) {content} (r1) by rigaya")),
            "QSVEncC64" if has("--version") => Some(format!("QSVEncC (x64) {content} (r1) by rigaya")),
            "qaac64" if has("-h") => Some(format!("qaac {content}")),
            "dovi_tool" if has("--version") => Some(format!("dovi_tool {content}")),
            "hdr10plus_tool" if has("--version") => Some(format!("hdr10plus_tool {content}")),
            "opusenc" if has("--version") => Some(format!("opusenc opus-tools 0.2 (using libopus {})", libopus(&content))),
            _ => None,
        };
        if let Some(line) = version {
            let new = Path::new(cmd.get_program()).parent().is_some_and(|p| p.ends_with("bin"));
            if new && cwd.ends_with("tmp") {
                self.cancel_at(At::Version, ctl)?;
            }
            if content.starts_with('!') {
                return done(1, "");
            }
            // built for instructions this processor does not have
            if content.starts_with('?') {
                return done(-1073741795, "");
            }
            // qaac's help ends with an error
            return done(i32::from(name == "qaac64"), &line);
        }
        let works = !self.bad.borrow().contains(&content);
        match name.as_str() {
            "NVEncC64" if has("--check-features") => done(0, "NVEnc features\nCodec: H.264/AVC\nCodec: H.265/HEVC\n 10bit depth               no\nCodec: AV1\n 10bit depth               yes\n"),
            "NVEncC64" => {
                assert_eq!(args, ["--check-device"]);
                done(if self.gpu.get() { 0 } else { 1 }, if self.gpu.get() { "DeviceId #0: GPU" } else { "" })
            }
            "mkvmerge" => {
                if has("-J") {
                    return done(0, r#"{"container":{"supported":true},"tracks":[{"id":0,"type":"video"}],"chapters":[{"num_entries":1}]}"#);
                }
                std::fs::write(cwd.join(after("-o")), "mkv").unwrap();
                done(if works { 0 } else { 2 }, "")
            }
            // the self-test's data: one entry per picture
            "dovi_tool" | "hdr10plus_tool" => {
                let out = after("-o");
                let data: Vec<u8> = match out.as_str() {
                    "back.rpu" => [0, 0, 0, 1, 25].repeat(24),
                    "back.json" => format!(r#"{{"SceneInfo":[{}]}}"#, vec!["{}"; 24].join(",")).into_bytes(),
                    _ => b"data".to_vec(),
                };
                std::fs::write(cwd.join(out), if works { data } else { Vec::new() }).unwrap();
                done(0, "")
            }
            "mkvextract" => {
                std::fs::write(cwd.join("track.bin"), "x").unwrap();
                done(0, "")
            }
            "ffmpeg" if has("demuxer=avisynth") => {
                let there = !self.no_demuxer.borrow().contains(&content);
                done(0, if there { "Demuxer avisynth [AviSynth script]:" } else { "Unknown format 'avisynth'." })
            }
            "ffmpeg" if has("-h") => {
                let (kind, what) = args.last().unwrap().split_once('=').unwrap();
                let heading = match kind {
                    "filter" => "Filter",
                    "encoder" => "Encoder",
                    _ => "Decoder",
                };
                done(0, &if works { format!("{heading} {what}") } else { format!("Unknown {kind} '{what}'.") })
            }
            "ffmpeg" if has("framemd5") => {
                self.cancel_at(At::Test, ctl)?;
                if self.slow.get() && cwd.ends_with("new") {
                    return Err(Error::Failed("ffmpeg took longer than 5 min".into()));
                }
                assert!(cwd.join(after("-i")).is_file());
                if cwd.join("AviSynth.dll").is_file() && DLLS.iter().all(|d| cwd.join(d).is_file()) {
                    self.log("runtime beside");
                }
                let frames: String = (0..24).map(|i| format!("0, {i}, {i}, 1, 100, abc{i}\n")).collect();
                std::fs::write(cwd.join("frames.md5"), format!("#dimensions 0: 320x240\n{frames}")).unwrap();
                if self.cancel.get() == Some(At::AfterTest) && cwd.ends_with("new") {
                    ctl.cancel();
                }
                done(0, "")
            }
            "ffmpeg" if has("showinfo") => Ok(Done {
                code: Some(0),
                stdout: String::new(),
                stderr: "side data - Mastering display metadata: has_primaries:1 has_luminance:1 r(0.6800,0.3200) \
                         g(0.2650,0.6900) b(0.1500,0.0600) wp(0.3127,0.3290) min_luminance=0.0001, max_luminance=1000\n\
                         side data - Content light level metadata: MaxCLL=1000, MaxFALL=400\n"
                    .into(),
            }),
            "ffmpeg" if args.len() == 3 => Ok(Done {
                code: Some(1),
                stdout: String::new(),
                stderr: "Input #0, matroska,webm, from 'hdr.mkv':\n  Stream #0:0: Video: hevc (Main 10), \
                         yuv420p10le(tv, bt2020nc/bt2020/smpte2084, progressive), 320x240 [SAR 1:1 DAR 4:3], 24 fps, 24 tbr\n"
                    .into(),
            }),
            "ffmpeg" => {
                std::fs::write(cwd.join(args.last().unwrap()), "clip").unwrap();
                done(0, "")
            }
            _ => panic!("unexpected {name} {args:?}"),
        }
    }

    fn run_input(&self, cmd: Command, input: &Path, _: &str, _: Duration, ctl: &Control) -> Result<Done, Error> {
        let (name, args) = args_of(&cmd);
        if self.stuck.borrow().contains(&content(&cmd)) {
            return Err(Error::Failed(format!("{name} took longer than 5 min")));
        }
        if self.cancel_on.borrow().contains(&content(&cmd)) {
            ctl.cancel();
            return Err(Error::Cancelled);
        }
        let no_files = name == "qaac64" && !apple_files(&cmd);
        if name == "qaac64" {
            self.log("encode qaac");
        }
        assert!(input.is_file(), "{input:?}");
        let flag = if name == "SvtAv1EncApp" { "-b" } else { "-o" };
        let out = args.iter().position(|a| a == flag).map_or_else(|| args.last().unwrap(), |i| &args[i + 1]);
        std::fs::write(cmd.get_current_dir().unwrap().join(out), "out").unwrap();
        let mut result = done(if no_files || self.bad.borrow().contains(&content(&cmd)) { 1 } else { 0 }, "");
        if name == "SvtAv1EncApp" {
            assert!(args.windows(2).any(|a| a == ["--preset", "2"]), "{args:?}");
            if self.svt_error.borrow().contains(&content(&cmd)) {
                result.as_mut().unwrap().stderr = "Encoding          Svt[error]: balancing qstep based RC".into();
            }
        }
        if name == "NVEncC64" {
            // this card does 10 bits in AV1 only
            let depth = if args.windows(2).any(|a| a == ["--codec", "av1"]) { "10" } else { "8" };
            assert!(args.windows(2).any(|a| a == ["--output-depth", depth]), "{args:?}");
        }
        result
    }

    fn signed(&self, _: &Path) -> bool {
        self.signed.get()
    }

    fn vcrt_sha256(&self) -> String {
        sha256_hex(VCRT)
    }

    fn microsoft(&self, file: &Path) -> bool {
        assert!(file.is_file(), "{file:?}");
        self.unsigned.get().is_none_or(|d| !file.ends_with(d))
    }

    fn has_vcrt(&self) -> bool {
        self.has_vcrt.get()
    }

    fn nvenc(&self) -> bool {
        self.nvenc.get()
    }

    fn graphics(&self, tool: Tool) -> bool {
        match tool {
            Tool::Vceencc => self.amd.get(),
            Tool::Qsvencc => self.intel.get(),
            _ => self.nvenc.get(),
        }
    }

    fn cpu(&self) -> Cpu {
        self.cpu.get()
    }
}

/// A tools folder with the user's own programs.
struct Folder {
    dir: PathBuf,
    tools: Tools,
    own: Vec<(PathBuf, Vec<u8>)>,
}

fn new_folder(name: &str) -> PathBuf {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).ancestors().nth(2).unwrap()
        .join("build")
        .join("test")
        .join(format!("{name}-{}-{}", std::process::id(), N.fetch_add(1, Ordering::Relaxed)));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// The version folders in `dir`, those being removed too.
fn ids(dir: &Path) -> Vec<String> {
    let id = |n: &str| n.len() == 15 && n.bytes().enumerate().all(|(i, b)| if i == 8 { b == b'-' } else { b.is_ascii_digit() });
    let mut v: Vec<String> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.path().is_dir())
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| id(n.strip_suffix(".del").unwrap_or(n)))
        .collect();
    v.sort();
    v
}

impl Folder {
    fn new(name: &str) -> Folder {
        let dir = new_folder(&format!("upd-{name}"));
        let mut f = Folder { tools: Tools::at(&dir), dir, own: Vec::new() };
        for (tool, ..) in TOOLS.iter().filter(|x| owned(x.0)) {
            f.put(*tool, original(*tool));
        }
        let apple = f.dir.join("qaac/QTfiles64");
        std::fs::create_dir_all(&apple).unwrap();
        std::fs::write(apple.join("CoreAudioToolbox.dll"), "apple").unwrap();
        f.tools = Tools::at(&f.dir);
        f
    }

    fn no_apple_files(&self) {
        std::fs::remove_dir_all(self.dir.join("qaac/QTfiles64")).unwrap();
    }

    /// The user's qaac and Apple's files in the older layout's folder; returns where the files are.
    fn qaac_in_audio(&mut self) -> PathBuf {
        let audio = self.dir.join("Audio/qaac");
        std::fs::create_dir_all(&audio).unwrap();
        for name in ["qaac64.exe", "QTfiles64"] {
            std::fs::rename(self.dir.join("qaac").join(name), audio.join(name)).unwrap();
        }
        for (path, _) in &mut self.own {
            if *path == self.dir.join("qaac").join("qaac64.exe") {
                *path = audio.join("qaac64.exe");
            }
        }
        self.tools = Tools::at(&self.dir);
        audio.join("QTfiles64")
    }

    /// The user puts a file there.
    fn put(&mut self, tool: Tool, version: &str) {
        let (_, _, sub, exes) = TOOLS[tool as usize];
        std::fs::create_dir_all(self.dir.join(sub)).unwrap();
        for exe in exes {
            let path = self.dir.join(sub).join(exe);
            std::fs::write(&path, version).unwrap();
            self.own.retain(|(p, _)| p != &path);
            self.own.push((path, version.into()));
        }
    }

    fn remove(&mut self, tool: Tool) {
        let (_, _, sub, exes) = TOOLS[tool as usize];
        for exe in exes {
            let path = self.dir.join(sub).join(exe);
            std::fs::remove_file(&path).unwrap();
            self.own.retain(|(p, _)| p != &path);
        }
    }

    fn untouched(&self) {
        for (path, bytes) in &self.own {
            assert_eq!(&std::fs::read(path).unwrap(), bytes, "{path:?}");
        }
    }

    fn tool_dir(&self, tool: Tool) -> PathBuf {
        self.dir.join(TOOLS[tool as usize].2)
    }

    /// The version folders.
    fn folders(&self, tool: Tool) -> Vec<String> {
        ids(&self.tool_dir(tool))
    }

    fn state(&self, tool: Tool, key: &str) -> String {
        let text = std::fs::read_to_string(self.tool_dir(tool).join("state.txt")).unwrap_or_default();
        text.lines().find_map(|l| l.strip_prefix(key)?.strip_prefix('=')).unwrap_or_default().to_string()
    }

    fn set_state(&self, tool: Tool, key: &str, value: &str) {
        let path = self.tool_dir(tool).join("state.txt");
        let text = std::fs::read_to_string(&path).unwrap();
        let line = |l: &str| if l.starts_with(&format!("{key}=")) { format!("{key}={value}\n") } else { format!("{l}\n") };
        std::fs::write(path, text.lines().map(line).collect::<String>()).unwrap();
    }

    /// Makes the daily check due again.
    fn tomorrow(&self, tool: Tool) {
        self.set_state(tool, "checked", "0");
    }

    /// As if the current update had been installed `days` ago.
    fn installed_ago(&self, tool: Tool, days: u64) {
        let (y, m, d, h, min, s) = civil(unix_now() - days * DAY);
        let id = format!("{y:04}{m:02}{d:02}-{h:02}{min:02}{s:02}");
        let dir = self.tool_dir(tool);
        std::fs::rename(dir.join(self.state(tool, "current")), dir.join(&id)).unwrap();
        self.set_state(tool, "current", &id);
    }

    /// What the program in use holds.
    fn used(&self, tool: Tool) -> String {
        let t = overlay(self.tools.clone());
        let exe = [
            &t.ffmpeg, &t.mkvmerge, &t.x264, &t.x265, &t.svtav1, &t.nvencc, &t.vceencc, &t.qsvencc, &t.qaac, &t.opusenc, &t.dovi_tool,
            &t.hdr10plus_tool, &t.avisynth, &t.bestsource,
        ][tool as usize];
        std::fs::read_to_string(exe).unwrap()
    }

    fn up(&self, f: &Fake, kind: Kind) -> Result<Report, Error> {
        update_with(f, &self.tools, kind, &Control::new(), &mut |_, _| {})
    }

    fn one(&self, f: &Fake, tool: Tool) -> Outcome {
        self.up(f, Kind::One(tool)).unwrap().tools.remove(0).1
    }

    fn check(&self, f: &Fake, tool: Tool) -> Outcome {
        self.up(f, Kind::Check).unwrap().tools.remove(tool as usize).1
    }

    fn item(&self, f: &Fake, tool: Tool) -> Item {
        list_with(f, &self.tools, &Control::new()).remove(tool as usize)
    }

    /// The daily check installs `version` over an installed update.
    fn auto_update(&self, f: &Fake, tool: Tool, version: &str) {
        f.set(tool, vec![release(version)]);
        self.installed_ago(tool, 8);
        self.tomorrow(tool);
        assert_eq!(self.check(f, tool), updated(tool, version));
    }
}

fn updated(tool: Tool, version: &str) -> Outcome {
    let n = if tool == Tool::Ffmpeg { "N-" } else { "" };
    Outcome::Updated { version: format!("{n}{version}") }
}

fn failed(o: Outcome) -> String {
    match o {
        Outcome::Failed(why) => why,
        o => panic!("{o:?}"),
    }
}

#[test]
fn everything_updates_and_is_then_up_to_date() {
    let t = Folder::new("all");
    let f = Fake::new();
    assert!(check_due(&t.tools));
    let r = t.up(&f, Kind::Check).unwrap();
    let outcome = |t: Tool| (t, if owned(t) { updated(t, newer(t)) } else { Outcome::NotInstalled });
    assert_eq!(r, Report { busy: false, tools: TOOLS.iter().map(|x| outcome(x.0)).collect() });
    for &(tool, ..) in TOOLS.iter().filter(|x| owned(x.0)) {
        assert_eq!(t.used(tool), newer(tool));
        let item = t.item(&f, tool);
        assert!(item.present, "{item:?}");
        assert_eq!(item.version.trim_start_matches("N-"), newer(tool));
        assert!(item.status == Status::Current && item.asked > 0, "{item:?}");
    }
    let qaac = overlay(t.tools.clone()).qaac;
    assert!(qaac.starts_with(t.tool_dir(Tool::Qaac)) && !qaac.with_file_name("QTfiles64").exists(), "{qaac:?}");
    let apple = synmux_core::tools::apple_dir(&qaac);
    assert_eq!(apple, t.tool_dir(Tool::Qaac).join("QTfiles64"));
    assert_eq!(std::fs::read(apple.join("CoreAudioToolbox.dll")).unwrap(), b"apple");
    // the archive's own "passed" is not the one read
    assert_eq!(t.item(&f, Tool::Nvencc).version, newer(Tool::Nvencc));
    assert!(!check_due(&t.tools));
    let downloads = f.count("download");
    assert!(t.up(&f, Kind::All).unwrap().tools.iter().filter(|x| owned(x.0)).all(|x| x.1 == Outcome::UpToDate));
    assert_eq!(f.count("download"), downloads);
    // a state from before the check was recorded
    t.set_state(Tool::X264, "asked", "0");
    let item = t.item(&f, Tool::X264);
    assert!(item.status == Status::Current && item.asked > 0, "{item:?}");
    t.untouched();
}

#[test]
fn releases_that_cannot_be_used() {
    let t = Folder::new("select");
    let f = Fake::new();
    let tool = Tool::X264;
    let good = release(newer(tool));
    let cases = [
        Release { prerelease: true, ..good.clone() },
        Release { draft: true, ..good.clone() },
        Release { age: 1, prerelease: true, ..good.clone() },
        Release { age: 1, draft: true, ..good.clone() },
        Release { age: 1, digest: false, ..good.clone() },
        Release { digest: false, ..good.clone() },
        Release { url: Some("https://example.com/x264.7z".into()), ..good.clone() },
        Release { tag: Some("0.165.101/..".into()), ..good.clone() },
        Release { tag: Some("0.165.101;x".into()), ..good.clone() },
        Release { name: Some("x264-..-x64-clang.7z".into()), ..good.clone() },
        Release { name: Some("x264-0.165.101 -x64-clang.7z".into()), ..good.clone() },
        release("0.165.99"),
        release(original(tool)),
    ];
    for (i, case) in cases.into_iter().enumerate() {
        f.set(tool, vec![case]);
        assert_eq!(t.one(&f, tool), Outcome::UpToDate, "case {i}");
    }
    f.set(Tool::Mkvtoolnix, vec![release("1.0\"x"), release("102.0")]);
    assert_eq!(t.one(&f, Tool::Mkvtoolnix), Outcome::UpToDate);
    // no release with a wanted name, or none at all
    let renamed = Release { name: Some("x264-0.165.101-x64-gcc.7z".into()), ..good.clone() };
    for (which, list) in [(tool, vec![renamed]), (tool, vec![]), (Tool::Mkvtoolnix, vec![])] {
        f.set(which, list);
        t.tomorrow(which);
        assert!(failed(t.one(&f, which)).contains("No usable release"));
        assert_ne!(t.state(which, "checked"), "0");
    }
    assert_eq!(f.count("download"), 0);
    // the greatest of those that can
    f.set(tool, vec![release("0.165.101"), release("0.165.103"), Release { prerelease: true, ..release("0.165.104") }, release("0.165.102")]);
    assert_eq!(t.one(&f, tool), updated(tool, "0.165.103"));
    f.set(tool, vec![release("0.165.102")]);
    assert_eq!(t.one(&f, tool), Outcome::UpToDate);
    t.untouched();
}

/// Published yesterday.
fn young(version: &str) -> Release {
    Release { age: 1, asset_age: 1, ..release(version) }
}

#[test]
fn a_click_takes_a_young_version_and_the_check_does_not() {
    let tool = Tool::X264;
    for kind in [Kind::All, Kind::Install, Kind::One(tool)] {
        let t = Folder::new("young-click");
        let f = Fake::new();
        f.set(tool, vec![young("0.165.102")]);
        assert_eq!(t.check(&f, tool), Outcome::UpToDate, "{kind:?}");
        let r = t.up(&f, kind).unwrap();
        assert_eq!(r.tools.iter().find(|x| x.0 == tool).unwrap().1, updated(tool, "0.165.102"), "{kind:?}");
        // not back to the aged one
        f.set(tool, vec![release("0.165.101"), young("0.165.102")]);
        t.installed_ago(tool, 8);
        t.tomorrow(tool);
        assert_eq!(t.check(&f, tool), Outcome::UpToDate, "{kind:?}");
        assert_eq!(t.used(tool), "0.165.102");
    }
}

#[test]
fn a_young_version_that_fails_leaves_the_aged_one() {
    let tool = Tool::X264;
    let listed = || vec![young("0.165.102"), release("0.165.101")];
    let sha = |v: &str| sha256_hex(&release(v).archive(tool));
    // none installed, or an older one
    for own in [false, true] {
        let mut t = Folder::new("young-bad");
        let f = Fake::new();
        if !own {
            t.remove(tool);
        }
        f.set(tool, listed());
        f.bad.borrow_mut().push("0.165.102".into());
        assert_eq!(t.one(&f, tool), updated(tool, "0.165.101"), "own {own}");
        assert_eq!((t.used(tool).as_str(), t.state(tool, "skip")), ("0.165.101", sha("0.165.102")));
        t.untouched();
    }
    // the aged one installed: it stays
    let t = Folder::new("young-stays");
    let f = Fake::new();
    f.set(tool, vec![release("0.165.101")]);
    assert_eq!(t.one(&f, tool), updated(tool, "0.165.101"));
    f.set(tool, listed());
    f.bad.borrow_mut().push("0.165.102".into());
    assert!(failed(t.one(&f, tool)).contains("self-test"));
    let downloads = f.count("download");
    f.offline.borrow_mut().extend(TOOLS.iter().map(|x| x.0).filter(|x| *x != tool));
    assert_eq!(t.up(&f, Kind::All).unwrap().tools[tool as usize].1, Outcome::Skipped);
    assert_eq!((f.count("download"), t.used(tool).as_str()), (downloads, "0.165.101"));
    assert_eq!(t.item(&f, tool).status, Status::Skipped("0.165.102".into()));
    // both fail: neither is downloaded again by "Update all"
    let t = Folder::new("young-both");
    let f = Fake::new();
    f.set(tool, listed());
    f.bad.borrow_mut().extend(["0.165.102".into(), "0.165.101".into()]);
    failed(t.one(&f, tool));
    assert_eq!(t.state(tool, "skip"), format!("{},{}", sha("0.165.102"), sha("0.165.101")));
    f.offline.borrow_mut().extend(TOOLS.iter().map(|x| x.0).filter(|x| *x != tool));
    assert_eq!(t.up(&f, Kind::All).unwrap().tools[tool as usize].1, Outcome::Skipped);
    assert_eq!(f.count("download"), 2);
    // a young archive that is not the one published
    let t = Folder::new("young-hash");
    let f = Fake::new();
    f.set(tool, listed());
    f.wrong_hash.borrow_mut().push("0.165.102".into());
    assert_eq!(t.one(&f, tool), updated(tool, "0.165.101"));
    assert_eq!((t.state(tool, "skip"), t.state(tool, "retry_after")), (String::new(), "0".into()));
}

#[test]
fn young_svt_av1_and_the_aged_one_give_way_to_the_previous_series() {
    let tool = Tool::SvtAv1;
    let mut t = Folder::new("young-svt");
    let f = Fake::new();
    t.remove(tool);
    f.set(tool, vec![young("4.3.2"), release("4.3.1"), release("2.3.2")]);
    f.svt_error.borrow_mut().extend(["4.3.2".into(), "4.3.1".into()]);
    assert_eq!(t.one(&f, tool), updated(tool, "2.3.2"));
    assert_eq!((t.used(tool).as_str(), f.count("download")), ("2.3.2", 3));
    let sha = |v: &str| sha256_hex(&release(v).archive(tool));
    assert_eq!(t.state(tool, "skip"), format!("{},{}", sha("4.3.2"), sha("4.3.1")));
}

#[test]
fn a_young_mkvtoolnix_without_its_hash_is_passed_over() {
    let t = Folder::new("young-mkv");
    let f = Fake::new();
    let tool = Tool::Mkvtoolnix;
    f.set(tool, vec![young("104.0"), release("103.0")]);
    f.no_mkv_sha.borrow_mut().push("104.0".into());
    assert_eq!(t.one(&f, tool), updated(tool, "103.0"));
    f.set(tool, vec![release("105.0")]);
    f.no_mkv_sha.borrow_mut().push("105.0".into());
    assert!(failed(t.one(&f, tool)).contains("lists no sha256"));
}

#[test]
fn a_click_takes_a_young_mkvtoolnix_and_the_check_does_not() {
    let t = Folder::new("young-mkv-click");
    let f = Fake::new();
    let tool = Tool::Mkvtoolnix;
    f.set(tool, vec![young("104.0")]);
    assert_eq!(t.check(&f, tool), Outcome::UpToDate);
    assert_eq!(t.one(&f, tool), updated(tool, "104.0"));
}

#[test]
fn a_young_download_that_is_not_there_or_hangs_gives_way_to_the_aged_one() {
    let tool = Tool::X264;
    for hangs in [false, true] {
        let mut t = Folder::new("young-unsure");
        let f = Fake::new();
        t.remove(tool);
        f.set(tool, vec![young("0.165.102"), release("0.165.101")]);
        let which = if hangs { &f.stuck } else { &f.not_found };
        which.borrow_mut().push("0.165.102".into());
        assert_eq!(t.one(&f, tool), updated(tool, "0.165.101"), "hangs {hangs}");
        assert_eq!((t.used(tool).as_str(), t.state(tool, "skip")), ("0.165.101", String::new()));
        assert_eq!((f.count("download"), t.folders(tool).len()), (2, 1));
    }
}

#[test]
fn a_cancel_at_the_aged_one_keeps_the_failed_young_one() {
    let t = Folder::new("young-cancel");
    let f = Fake::new();
    let tool = Tool::X264;
    f.set(tool, vec![young("0.165.102"), release("0.165.101")]);
    f.bad.borrow_mut().push("0.165.102".into());
    f.cancel_on.borrow_mut().push("0.165.101".into());
    assert_eq!(t.up(&f, Kind::One(tool)), Err(Error::Cancelled));
    assert_eq!(f.count("download"), 2);
    assert_eq!(t.state(tool, "skip"), sha256_hex(&release("0.165.102").archive(tool)));
    t.untouched();
}

#[test]
fn the_check_takes_nothing_with_a_young_date() {
    let tool = Tool::X264;
    for (age, asset_age) in [(1, 10), (10, 1)] {
        let t = Folder::new("young-date");
        let f = Fake::new();
        f.set(tool, vec![Release { age, asset_age, ..release("0.165.102") }]);
        assert_eq!(t.check(&f, tool), Outcome::UpToDate, "{age} {asset_age}");
        assert_eq!(t.used(tool), original(tool));
    }
}

#[test]
fn a_hash_mismatch_refuses_and_is_tried_again() {
    let t = Folder::new("hash");
    let f = Fake::new();
    f.tampered.set(true);
    assert!(failed(t.one(&f, Tool::X264)).contains("sha256"));
    assert!(t.folders(Tool::X264).is_empty() && t.state(Tool::X264, "skip").is_empty() && f.count("tar") == 0);
    assert_eq!((t.state(Tool::X264, "retry_after"), t.used(Tool::X264)), ("0".into(), original(Tool::X264).into()));
    assert_eq!(t.item(&f, Tool::X264).status, Status::Newer(newer(Tool::X264).into()));
    f.tampered.set(false);
    assert_eq!(t.one(&f, Tool::X264), updated(Tool::X264, newer(Tool::X264)));
    t.untouched();
}

#[test]
fn a_bad_archive_or_version_is_not_tried_again_by_itself() {
    for case in 0..3 {
        let t = Folder::new("bad");
        let f = Fake::new();
        match case {
            0 => f.missing_exe.set(true),
            1 => f.link.set(true),
            _ => f.wrong_version.set(true),
        }
        failed(t.one(&f, Tool::X264));
        assert!(t.folders(Tool::X264).is_empty(), "case {case}");
        assert!(!t.state(Tool::X264, "skip").is_empty() && t.state(Tool::X264, "retry_after") != "0");
        assert_eq!(t.used(Tool::X264), original(Tool::X264));
        // global Update respects skip, the tool's own does not
        let r = t.up(&f, Kind::All).unwrap();
        assert_eq!(r.tools[Tool::X264 as usize].1, Outcome::Skipped);
        failed(t.one(&f, Tool::X264));
        t.untouched();
    }
}

#[test]
fn a_failed_self_test_keeps_the_current_version() {
    let t = Folder::new("test");
    let f = Fake::new();
    f.bad.borrow_mut().push(newer(Tool::X265).into());
    assert!(failed(t.one(&f, Tool::X265)).contains("self-test"));
    assert!(!t.state(Tool::X265, "skip").is_empty());
    assert_eq!(t.item(&f, Tool::X265).status, Status::Skipped(newer(Tool::X265).into()));
    // the current one fails as well: the PC's fault
    f.bad.borrow_mut().extend([newer(Tool::SvtAv1).to_string(), original(Tool::SvtAv1).to_string()]);
    assert!(failed(t.one(&f, Tool::SvtAv1)).contains("this PC"));
    assert!(t.state(Tool::SvtAv1, "skip").is_empty() && t.folders(Tool::SvtAv1).is_empty());
    // an ffmpeg without what the app names
    f.bad.borrow_mut().push(newer(Tool::Ffmpeg).into());
    assert!(failed(t.one(&f, Tool::Ffmpeg)).contains("has no filter"));
    f.signed.set(false);
    assert!(failed(t.one(&f, Tool::Mkvtoolnix)).contains("signature"));
    assert!(!t.state(Tool::Mkvtoolnix, "skip").is_empty());
    for tool in [Tool::X265, Tool::SvtAv1, Tool::Ffmpeg, Tool::Mkvtoolnix] {
        assert_eq!(t.used(tool), original(tool));
    }
    t.untouched();
}

#[test]
fn the_daily_check_downloads_nothing_it_cannot_test() {
    let t = Folder::new("gpu");
    let f = Fake::new();
    f.gpu.set(false);
    assert!(failed(t.check(&f, Tool::Nvencc)).contains("NVIDIA"));
    assert_eq!(f.count("download"), 7);
    assert!(t.state(Tool::Nvencc, "skip").is_empty() && !check_due(&t.tools));
    f.gpu.set(true);
    f.bad.borrow_mut().push(original(Tool::X264).into());
    f.set(Tool::X264, vec![release("0.165.102")]);
    let t2 = Folder::new("gpu2");
    failed(t2.check(&f, Tool::X264));
    assert!(t2.folders(Tool::X264).is_empty() && t2.state(Tool::X264, "skip").is_empty());
    assert_eq!(f.count("download"), 7 + 7);
}

#[test]
fn an_own_file_that_does_not_start_is_updated_over() {
    let mut t = Folder::new("broken");
    let f = Fake::new();
    t.put(Tool::X264, "!");
    assert_eq!(t.one(&f, Tool::X264), updated(Tool::X264, "0.165.101"));
    assert_eq!(t.used(Tool::X264), "0.165.101");
    t.untouched();
}

#[test]
fn a_removed_program_is_not_downloaded_again() {
    let t = Folder::new("removed");
    let f = Fake::new();
    let tool = Tool::X264;
    t.one(&f, tool);
    std::fs::remove_file(overlay(t.tools.clone()).x264).unwrap();
    assert_eq!(t.used(tool), original(tool));
    let r = t.up(&f, Kind::Install).unwrap();
    assert_eq!(r.tools[tool as usize].1, Outcome::Skipped);
    assert_eq!(f.count("download"), 10);
    assert_eq!(t.item(&f, tool).status, Status::Skipped("0.165.101".into()));
    t.set_state(tool, "retry_after", "0");
    t.tomorrow(tool);
    assert_eq!(t.check(&f, tool), Outcome::Skipped);
    t.untouched();
}

#[test]
fn a_file_put_there_by_hand_takes_over_if_it_is_not_older() {
    let mut t = Folder::new("hand");
    let f = Fake::new();
    let tool = Tool::X264;
    t.one(&f, tool);
    let update = t.folders(tool);
    // used at once; older than the update: the check gives the update back
    t.put(tool, "0.165.90.0");
    assert_eq!(t.used(tool), "0.165.90.0");
    t.tomorrow(tool);
    assert_eq!(t.check(&f, tool), Outcome::UpToDate);
    assert_eq!(t.used(tool), "0.165.101");
    t.put(tool, "0.165.200");
    t.tomorrow(tool);
    assert_eq!(t.check(&f, tool), Outcome::UpToDate);
    let item = t.item(&f, tool);
    assert_eq!((item.version.as_str(), t.used(tool).as_str()), ("0.165.200", "0.165.200"), "{item:?}");
    assert_eq!(t.folders(tool), update);
    t.untouched();
}

#[test]
fn an_own_build_whose_version_cannot_be_read_waits_for_a_click() {
    let mut t = Folder::new("own");
    let f = Fake::new();
    t.put(Tool::X264, "custom");
    assert_eq!(t.check(&f, Tool::X264), Outcome::Own);
    assert!(!check_due(&t.tools) && t.folders(Tool::X264).is_empty());
    assert_eq!(t.item(&f, Tool::X264).status, Status::Unknown);
    assert_eq!(t.one(&f, Tool::X264), updated(Tool::X264, "0.165.101"));
    t.untouched();
}

#[test]
fn missing_tools_are_installed_by_a_click() {
    let mut t = Folder::new("missing");
    let f = Fake::new();
    t.remove(Tool::X264);
    t.remove(Tool::Qaac);
    let r = t.up(&f, Kind::Check).unwrap();
    assert_eq!((&r.tools[2].1, &r.tools[8].1), (&Outcome::NotInstalled, &Outcome::NotInstalled));
    assert!(!check_due(&t.tools) && !t.item(&f, Tool::X264).present);
    assert_eq!(t.one(&f, Tool::Qaac), updated(Tool::Qaac, "3.08"));
    assert_eq!(t.one(&f, Tool::X264), updated(Tool::X264, "0.165.101"));
    assert!(t.item(&f, Tool::X264).present);
    assert_eq!(t.used(Tool::X264), "0.165.101");
    t.untouched();
}

#[test]
fn qaac_is_installed_and_updated_without_apples_files() {
    let mut t = Folder::new("qaac-first");
    let f = Fake::new();
    let tool = Tool::Qaac;
    t.remove(tool);
    t.no_apple_files();
    assert_eq!(t.check(&f, tool), Outcome::NotInstalled);
    assert_eq!(t.one(&f, tool), updated(tool, "3.08"));
    assert_eq!((t.state(tool, "skip"), f.count("encode qaac")), (String::new(), 0));
    let shared = t.tool_dir(tool).join("QTfiles64");
    assert!(std::fs::read_dir(&shared).unwrap().next().is_none());
    let item = t.item(&f, tool);
    assert!(item.present && item.needs_files && item.version == "3.08", "{item:?}");
    t.auto_update(&f, tool, "3.09");
    assert_eq!(f.count("encode qaac"), 0);
    std::fs::write(shared.join("CoreAudioToolbox.dll"), "apple").unwrap();
    assert!(!t.item(&f, tool).needs_files);
    // tested again once it can convert
    f.set(tool, vec![release("3.10")]);
    assert_eq!(t.one(&f, tool), updated(tool, "3.10"));
    assert!(f.count("encode qaac") > 0);
    t.untouched();
}

#[test]
fn a_new_qaac_that_would_break_a_working_one_is_refused() {
    let t = Folder::new("qaac-breaks");
    let f = Fake::new();
    let tool = Tool::Qaac;
    f.lacks.borrow_mut().push("3.08".into());
    f.bad.borrow_mut().push("3.08".into());
    let why = failed(t.one(&f, tool));
    assert!(why.contains("self-test"), "{why}");
    assert!(t.folders(tool).is_empty() && !t.state(tool, "skip").is_empty());
    assert_eq!(t.used(tool), "3.07");
    t.untouched();
}

#[test]
fn a_qaac_check_that_times_out_or_crashes_is_not_taken_for_missing_files() {
    let t = Folder::new("qaac-hangs");
    let f = Fake::new();
    let tool = Tool::Qaac;
    t.no_apple_files();
    f.hangs.borrow_mut().push("3.07".into());
    let why = failed(t.one(&f, tool));
    assert!(why.contains("with the current one too"), "{why}");
    assert!(t.folders(tool).is_empty());

    let mut t = Folder::new("qaac-crashes");
    t.remove(tool);
    t.no_apple_files();
    f.crashes.borrow_mut().push("3.08".into());
    let why = failed(t.one(&f, tool));
    assert!(why.contains("self-test"), "{why}");
    assert!(t.folders(tool).is_empty());
}

#[test]
fn apples_files_move_to_the_shared_folder_with_an_update() {
    let mut t = Folder::new("qaac-audio");
    let f = Fake::new();
    let tool = Tool::Qaac;
    let old = t.qaac_in_audio();
    assert_eq!(t.one(&f, tool), updated(tool, "3.08"));
    let shared = t.tool_dir(tool).join("QTfiles64");
    assert_eq!(std::fs::read(shared.join("CoreAudioToolbox.dll")).unwrap(), b"apple");
    assert_eq!(std::fs::read(old.join("CoreAudioToolbox.dll")).unwrap(), b"apple");
    assert!(!t.tool_dir(tool).join(t.state(tool, "current")).join("bin").join("QTfiles64").exists());
    t.untouched();
}

#[test]
fn files_added_to_the_shared_folder_during_an_update_stay() {
    let mut t = Folder::new("qaac-meanwhile");
    let f = Fake::new();
    let tool = Tool::Qaac;
    t.qaac_in_audio();
    let shared = t.tool_dir(tool).join("QTfiles64");
    *f.drop_in.borrow_mut() = Some(shared.join("CoreAudioToolbox.dll"));
    assert_eq!(t.one(&f, tool), updated(tool, "3.08"));
    assert_eq!(std::fs::read(shared.join("CoreAudioToolbox.dll")).unwrap(), b"user");
    assert_eq!(std::fs::read_dir(&shared).unwrap().count(), 1);
    t.untouched();
}

#[test]
fn a_failed_copy_of_apples_files_deletes_nothing() {
    use std::os::windows::fs::OpenOptionsExt;
    let mut t = Folder::new("qaac-locked");
    let f = Fake::new();
    let tool = Tool::Qaac;
    let old = t.qaac_in_audio();
    std::fs::write(old.join("Second.dll"), "second").unwrap();
    let locked = std::fs::OpenOptions::new().read(true).share_mode(0).open(old.join("Second.dll")).unwrap();
    let why = failed(t.one(&f, tool));
    assert!(why.contains("Cannot copy QTfiles64"), "{why}");
    drop(locked);
    assert!(t.folders(tool).is_empty());
    assert!(std::fs::read_dir(t.tool_dir(tool)).unwrap().flatten().all(|e| !e.file_name().to_string_lossy().starts_with("QTfiles64")));
    assert_eq!(std::fs::read(old.join("CoreAudioToolbox.dll")).unwrap(), b"apple");
    assert_eq!(std::fs::read(old.join("Second.dll")).unwrap(), b"second");
    t.untouched();
}

#[test]
fn a_version_with_its_own_apple_files_is_migrated_at_start_and_kept_while_it_holds_more() {
    let mut t = Folder::new("qaac-bin");
    let f = Fake::new();
    let tool = Tool::Qaac;
    t.remove(tool);
    t.no_apple_files();
    t.up(&f, Kind::Check).unwrap();
    t.one(&f, tool);
    // as an older Synmux left it
    let shared = t.tool_dir(tool).join("QTfiles64");
    std::fs::remove_dir(&shared).unwrap();
    let old = t.tool_dir(tool).join(t.state(tool, "current")).join("bin").join("QTfiles64");
    std::fs::create_dir(&old).unwrap();
    std::fs::write(old.join("CoreAudioToolbox.dll"), "apple").unwrap();
    assert!(!t.item(&f, tool).needs_files);
    clean(&t.tools);
    assert_eq!(std::fs::read(shared.join("CoreAudioToolbox.dll")).unwrap(), b"apple");
    assert!(old.join("CoreAudioToolbox.dll").is_file());
    assert!(!t.item(&f, tool).needs_files);

    std::fs::write(old.join("Other.dll"), "other").unwrap();
    f.set(tool, vec![release("3.09")]);
    assert_eq!(t.one(&f, tool), updated(tool, "3.09"));
    clean(&t.tools);
    assert_eq!(t.folders(tool).len(), 2);
    assert!(old.join("Other.dll").is_file() && !check_due(&t.tools));
    // a folder of the user's in there counts too
    std::fs::create_dir(old.join("mine")).unwrap();
    std::fs::write(shared.join("Other.dll"), "other").unwrap();
    assert!(!check_due(&t.tools));
    std::fs::remove_dir(old.join("mine")).unwrap();
    assert!(check_due(&t.tools));
    clean(&t.tools);
    assert_eq!(t.folders(tool), [t.state(tool, "current")]);
    t.untouched();
}

#[test]
fn stray_files_in_the_shared_folder_stay_and_do_not_stop_the_move() {
    let mut t = Folder::new("qaac-stray");
    let f = Fake::new();
    let tool = Tool::Qaac;
    let old = t.qaac_in_audio();
    std::fs::write(old.join("desktop.ini"), "theirs").unwrap();
    let shared = t.tool_dir(tool).join("QTfiles64");
    std::fs::create_dir_all(shared.join("mine")).unwrap();
    std::fs::write(shared.join("desktop.ini"), "mine").unwrap();
    assert_eq!(t.one(&f, tool), updated(tool, "3.08"));
    assert_eq!(std::fs::read(shared.join("CoreAudioToolbox.dll")).unwrap(), b"apple");
    assert_eq!(std::fs::read(shared.join("desktop.ini")).unwrap(), b"mine");
    assert!(shared.join("mine").is_dir());
    t.untouched();
}

#[test]
fn a_copy_of_apples_files_cut_short_is_done_again() {
    let mut t = Folder::new("qaac-cut");
    let f = Fake::new();
    let tool = Tool::Qaac;
    t.qaac_in_audio();
    let aside = t.tool_dir(tool).join("QTfiles64.new");
    std::fs::create_dir_all(&aside).unwrap();
    std::fs::write(aside.join("Half.dll"), "half").unwrap();
    assert_eq!(t.one(&f, tool), updated(tool, "3.08"));
    let shared = t.tool_dir(tool).join("QTfiles64");
    assert_eq!(std::fs::read(shared.join("CoreAudioToolbox.dll")).unwrap(), b"apple");
    assert!(!shared.join("Half.dll").exists() && !aside.exists());
    t.untouched();
}

#[test]
fn only_qaac_gets_apples_folder_in_its_path() {
    let path = |exe: &str| {
        let command = synmux_core::tools::command(Path::new(exe));
        command.get_envs().find(|(n, _)| n.eq_ignore_ascii_case("PATH")).and_then(|(_, v)| v.map(OsStr::to_os_string))
    };
    let qaac = path(r"C:\tools\qaac\qaac64.exe").unwrap();
    assert_eq!(std::env::split_paths(&qaac).next().unwrap(), Path::new(r"C:\tools\qaac\QTfiles64"));
    assert!(path(r"C:\tools\x264\x264.exe").is_none() && path(r"C:\tools\qaac\refalac64.exe").is_none());
}

#[test]
fn a_fix_released_soon_after_arrives_after_the_gap() {
    let t = Folder::new("gap");
    let f = Fake::new();
    let tool = Tool::X264;
    t.one(&f, tool);
    f.set(tool, vec![release("0.165.102")]);
    t.tomorrow(tool);
    assert_eq!(t.check(&f, tool), Outcome::UpToDate);
    assert_eq!(f.count("download"), 1 + 7);
    t.installed_ago(tool, 6);
    t.tomorrow(tool);
    assert_eq!(t.check(&f, tool), Outcome::UpToDate);
    t.installed_ago(tool, 8);
    t.tomorrow(tool);
    assert!(check_due(&t.tools));
    assert_eq!(t.check(&f, tool), updated(tool, "0.165.102"));
    t.untouched();
}

#[test]
fn offline_waits_a_day_and_one_tool_does_not_stop_the_rest() {
    let t = Folder::new("offline");
    let f = Fake::new();
    f.offline.borrow_mut().push(Tool::X264);
    let r = t.up(&f, Kind::Check).unwrap();
    assert!(matches!(&r.tools[2].1, Outcome::Failed(why) if why.contains("HTTPS_PROXY")), "{r:?}");
    assert_eq!(r.tools.iter().filter(|x| matches!(x.1, Outcome::Updated { .. })).count(), 7);
    assert!(!check_due(&t.tools) && t.state(Tool::X264, "retry_after") == "0");
    t.tomorrow(Tool::X264);
    assert!(check_due(&t.tools));
    t.untouched();
}

#[test]
fn cancel_at_any_stage_leaves_nothing() {
    let stages = [At::List, At::Download, At::Unpack, At::Version, At::Test, At::AfterTest];
    for (at, tool) in stages.into_iter().flat_map(|at| [(at, Tool::X264), (at, Tool::Opus)]) {
        let t = Folder::new("cancel");
        let f = Fake::new();
        f.cancel.set(Some(at));
        assert_eq!(t.up(&f, Kind::One(tool)), Err(Error::Cancelled), "{at:?}");
        assert!(t.folders(tool).is_empty() && t.state(tool, "skip").is_empty(), "{at:?}");
        assert_eq!(t.used(tool), original(tool));
        if at != At::List {
            assert_eq!(t.item(&f, tool).status, Status::Newer(newer(tool).into()), "{at:?}");
            assert!(check_due(&t.tools), "{at:?}");
        }
        t.untouched();
    }
}

#[test]
fn a_damaged_state_deletes_nothing_until_an_update_succeeds() {
    let t = Folder::new("damaged");
    let f = Fake::new();
    let tool = Tool::X264;
    t.one(&f, tool);
    t.auto_update(&f, tool, "0.165.102");
    let both = t.folders(tool);
    assert_eq!(both.len(), 2);
    std::fs::write(t.tool_dir(tool).join("state.txt"), b"\0garbage").unwrap();
    assert_eq!(t.used(tool), original(tool));
    f.cancel.set(Some(At::Test));
    assert_eq!(t.up(&f, Kind::One(tool)), Err(Error::Cancelled));
    assert!(both.iter().all(|d| t.folders(tool).contains(d)));
    f.cancel.set(None);
    assert_eq!(t.one(&f, tool), updated(tool, "0.165.102"));
    assert_eq!(t.folders(tool), [t.state(tool, "current")]);
    t.untouched();
}

#[test]
fn a_folder_in_use_is_not_removed() {
    let t = Folder::new("held");
    let f = Fake::new();
    let tool = Tool::X264;
    t.one(&f, tool);
    let job = overlay(t.tools.clone()).absolute();
    for v in ["0.165.102", "0.165.103", "0.165.104"] {
        f.set(tool, vec![release(v)]);
        t.one(&f, tool);
    }
    assert_eq!(std::fs::read_to_string(&job.x264).unwrap(), "0.165.101");
    // the current one and the held one
    assert_eq!(t.folders(tool).len(), 2);
    drop(job);
    assert!(check_due(&t.tools));
    // the next check: the held one goes too
    assert_eq!(t.check(&f, tool), Outcome::UpToDate);
    assert_eq!(t.folders(tool), [t.state(tool, "current")]);
    t.untouched();
}

#[test]
fn a_folder_still_in_use_costs_no_step_and_stays_whole() {
    let t = Folder::new("still-held");
    let f = Fake::new();
    let tool = Tool::X264;
    t.one(&f, tool);
    // aged before it is held: a held folder cannot be renamed
    t.installed_ago(tool, 8);
    let job = overlay(t.tools.clone()).absolute();
    f.set(tool, vec![release("0.165.102")]);
    t.tomorrow(tool);
    assert_eq!(t.check(&f, tool), updated(tool, "0.165.102"));
    let both = t.folders(tool);
    assert_eq!(both.len(), 2);
    let calls = f.calls.borrow().len();
    for _ in 0..2 {
        assert_eq!(t.check(&f, tool), Outcome::UpToDate);
    }
    assert_eq!(f.calls.borrow().len(), calls);
    assert_eq!(t.folders(tool), both);
    assert_eq!(std::fs::read_to_string(&job.x264).unwrap(), "0.165.101");
    assert!(job.x264.parent().unwrap().with_file_name("passed").is_file());
    t.untouched();
}

#[test]
fn clean_does_nothing_while_locked() {
    let t = Folder::new("clean-locked");
    let f = Fake::new();
    let tool = Tool::X264;
    t.one(&f, tool);
    t.auto_update(&f, tool, "0.165.102");
    let both = t.folders(tool);
    assert_eq!(both.len(), 2);
    std::fs::create_dir_all(t.dir.join("updates")).unwrap();
    // this Synmux's lock, and an older one's
    for name in ["busy", "updates/busy"] {
        let lock = std::fs::OpenOptions::new().create(true).write(true).truncate(false).open(t.dir.join(name)).unwrap();
        lock.try_lock().unwrap();
        clean(&t.tools);
        assert_eq!(t.folders(tool), both, "{name}");
    }
    clean(&t.tools);
    assert_eq!(t.folders(tool), [t.state(tool, "current")]);
    t.untouched();
}

#[test]
fn clean_keeps_all_while_the_current_folder_is_not_whole() {
    let t = Folder::new("clean-damaged");
    let f = Fake::new();
    let tool = Tool::X264;
    t.one(&f, tool);
    t.auto_update(&f, tool, "0.165.102");
    let both = t.folders(tool);
    assert_eq!(both.len(), 2);
    let current = t.tool_dir(tool).join(t.state(tool, "current"));
    std::fs::remove_file(current.join("passed")).unwrap();
    clean(&t.tools);
    assert_eq!(t.folders(tool), both);
    std::fs::remove_dir_all(&current).unwrap();
    let left = t.folders(tool);
    assert_eq!(left.len(), 1);
    clean(&t.tools);
    assert_eq!(t.folders(tool), left);
    t.untouched();
}

#[test]
fn another_update_makes_it_busy() {
    let t = Folder::new("busy");
    std::fs::create_dir_all(t.dir.join("updates")).unwrap();
    let f = Fake::new();
    // this Synmux's lock, and an older one's
    for name in ["busy", "updates/busy"] {
        let lock = std::fs::File::create(t.dir.join(name)).unwrap();
        lock.try_lock().unwrap();
        assert_eq!(t.up(&f, Kind::All), Ok(Report { busy: true, tools: Vec::new() }), "{name}");
        assert!(f.calls.borrow().is_empty());
    }
}

#[test]
fn an_old_layout_is_found_and_updated_in_place() {
    let mut t = Folder::new("old-layout");
    let f = Fake::new();
    let tool = Tool::X264;
    t.one(&f, tool);
    let (new, old, own) = (t.tool_dir(tool), t.dir.join("updates/x264"), t.dir.join("Video/x264"));
    std::fs::create_dir_all(&old).unwrap();
    std::fs::create_dir_all(&own).unwrap();
    for name in t.folders(tool).into_iter().chain(["state.txt".into()]) {
        std::fs::rename(new.join(&name), old.join(&name)).unwrap();
    }
    std::fs::rename(new.join("x264.exe"), own.join("x264.exe")).unwrap();
    std::fs::remove_dir(&new).unwrap();
    std::fs::rename(t.dir.join("mkvtoolnix"), t.dir.join("mkvtools")).unwrap();
    for (path, _) in &mut t.own {
        if path.starts_with(&new) {
            *path = own.join("x264.exe");
        } else if let Ok(name) = path.strip_prefix(t.dir.join("mkvtoolnix")) {
            *path = t.dir.join("mkvtools").join(name);
        }
    }
    t.tools = Tools::at(&t.dir);
    assert_eq!(t.tools.x264, own.join("x264.exe"));
    assert_eq!(t.tools.mkvmerge, t.dir.join("mkvtools").join("mkvmerge.exe"));
    assert_eq!(t.used(tool), newer(tool));
    f.set(tool, vec![release("0.165.102")]);
    assert_eq!(t.one(&f, tool), updated(tool, "0.165.102"));
    assert_eq!(t.used(tool), "0.165.102");
    assert_eq!(ids(&old).len(), 1);
    assert!(!new.exists());
    // nothing of it in updates: its first update goes to the new place
    assert_eq!(t.one(&f, Tool::Mkvtoolnix), updated(Tool::Mkvtoolnix, newer(Tool::Mkvtoolnix)));
    assert_eq!(t.folders(Tool::Mkvtoolnix).len(), 1);
    assert_eq!(t.used(Tool::Mkvtoolnix), newer(Tool::Mkvtoolnix));
    t.untouched();
}

#[test]
fn an_updates_folder_with_only_busy_and_tmp_hides_nothing() {
    let t = Folder::new("emptied");
    std::fs::create_dir_all(t.dir.join("updates/tmp")).unwrap();
    std::fs::write(t.dir.join("updates/busy"), "").unwrap();
    let f = Fake::new();
    let tool = Tool::X264;
    assert_eq!(t.one(&f, tool), updated(tool, newer(tool)));
    assert_eq!(t.folders(tool).len(), 1);
    assert!(!t.dir.join("updates/x264").exists());
    // an empty one of the tool comes back: what the new place holds still counts
    std::fs::create_dir_all(t.dir.join("updates/x264")).unwrap();
    assert_eq!(t.used(tool), newer(tool));
    t.untouched();
}

#[test]
fn own_files_in_the_new_place_win_and_half_a_tool_falls_back_whole() {
    let dir = new_folder("upd-places");
    let put = |path: &str| {
        let path = dir.join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, "x").unwrap();
    };
    put("Video/x264/x264.exe");
    put("x264/x264.exe");
    put("mkvtools/mkvmerge.exe");
    put("mkvtools/mkvextract.exe");
    put("mkvtoolnix/mkvmerge.exe");
    let t = Tools::at(&dir);
    assert_eq!(t.x264, dir.join("x264").join("x264.exe"));
    assert_eq!(t.mkvmerge, dir.join("mkvtools").join("mkvmerge.exe"));
    assert_eq!(t.mkvextract, dir.join("mkvtools").join("mkvextract.exe"));
    assert_eq!(t.x265, dir.join("x265").join("x265.exe"));
}

#[test]
fn a_removed_program_waits_for_the_gap_before_a_newer_one() {
    let t = Folder::new("after");
    let f = Fake::new();
    let tool = Tool::X264;
    t.one(&f, tool);
    std::fs::remove_file(overlay(t.tools.clone()).x264).unwrap();
    f.set(tool, vec![release("0.165.102")]);
    t.tomorrow(tool);
    assert_eq!(t.check(&f, tool), Outcome::UpToDate);
    assert_eq!(t.used(tool), original(tool));
    t.set_state(tool, "retry_after", "1");
    t.tomorrow(tool);
    assert_eq!(t.check(&f, tool), updated(tool, "0.165.102"));
    // a click does not wait
    std::fs::remove_file(overlay(t.tools.clone()).x264).unwrap();
    f.set(tool, vec![release("0.165.105")]);
    assert_eq!(t.one(&f, tool), updated(tool, "0.165.105"));
    t.untouched();
}

#[test]
fn after_an_update_the_next_check_leaves_only_the_new_folder() {
    let t = Folder::new("only");
    let f = Fake::new();
    let tool = Tool::X264;
    t.one(&f, tool);
    let old = t.state(tool, "current");
    t.auto_update(&f, tool, "0.165.102");
    assert_eq!(t.folders(tool).len(), 2);
    // an older state file also names the previous version
    let path = t.tool_dir(tool).join("state.txt");
    let text = std::fs::read_to_string(&path).unwrap();
    std::fs::write(path, format!("{text}previous={old}\n")).unwrap();
    // not due, and the old one goes all the same, asking nothing
    assert!(check_due(&t.tools));
    let calls = f.calls.borrow().len();
    assert_eq!(t.check(&f, tool), Outcome::UpToDate);
    assert_eq!(t.folders(tool), [t.state(tool, "current")]);
    assert_eq!(f.calls.borrow().len(), calls);
    assert!(!check_due(&t.tools));
    assert_eq!(t.used(tool), "0.165.102");
    t.untouched();
}

#[test]
fn a_clicked_update_leaves_only_the_new_folder() {
    let t = Folder::new("clicked");
    let f = Fake::new();
    let tool = Tool::X264;
    t.one(&f, tool);
    f.set(tool, vec![release("0.165.102")]);
    assert_eq!(t.one(&f, tool), updated(tool, "0.165.102"));
    let new = t.state(tool, "current");
    assert_eq!(t.folders(tool), [new.clone()]);
    f.set(tool, vec![release("0.165.103")]);
    f.cancel.set(Some(At::Test));
    assert_eq!(t.up(&f, Kind::One(tool)), Err(Error::Cancelled));
    assert_eq!(t.folders(tool), [new]);
    t.untouched();
}

#[test]
fn a_clicked_update_leaves_a_folder_in_use_for_later() {
    let t = Folder::new("later");
    let f = Fake::new();
    let tool = Tool::X264;
    t.one(&f, tool);
    let job = overlay(t.tools.clone());
    f.set(tool, vec![release("0.165.102")]);
    assert_eq!(t.one(&f, tool), updated(tool, "0.165.102"));
    assert_eq!(t.folders(tool).len(), 2);
    drop(job);
    clean(&t.tools);
    assert_eq!(t.folders(tool), [t.state(tool, "current")]);
    t.untouched();
}

#[test]
fn a_damaged_current_never_costs_the_last_good_copy() {
    let t = Folder::new("last-good");
    let f = Fake::new();
    let tool = Tool::X264;
    t.one(&f, tool);
    t.auto_update(&f, tool, "0.165.102");
    let both = t.folders(tool);
    assert_eq!(both.len(), 2);
    std::fs::remove_file(t.tool_dir(tool).join(t.state(tool, "current")).join("passed")).unwrap();
    // the check that finds it damaged waits; the next one leaves that version out
    assert_eq!(t.check(&f, tool), Outcome::UpToDate);
    assert_eq!(t.folders(tool), both);
    t.set_state(tool, "retry_after", "0");
    t.tomorrow(tool);
    assert_eq!(t.check(&f, tool), Outcome::Skipped);
    assert_eq!(t.folders(tool), both);
    t.untouched();
}

#[test]
fn an_unreadable_own_file_takes_over_and_the_last_update_stays() {
    let mut t = Folder::new("unreadable");
    let f = Fake::new();
    let tool = Tool::X264;
    t.one(&f, tool);
    let update = t.folders(tool);
    // an unfinished install: ours, never passed
    let unfinished = t.tool_dir(tool).join("20200101-000000");
    std::fs::create_dir(&unfinished).unwrap();
    std::fs::write(unfinished.join("synmux-tool.txt"), "").unwrap();
    t.put(tool, "custom");
    for _ in 0..2 {
        t.tomorrow(tool);
        assert_eq!(t.check(&f, tool), Outcome::Own);
    }
    assert_eq!((t.used(tool), t.folders(tool)), ("custom".to_string(), update.clone()));
    t.remove(tool);
    assert_eq!(t.used(tool), "0.165.101");
    t.tomorrow(tool);
    assert_eq!(t.check(&f, tool), Outcome::UpToDate);
    assert_eq!((t.used(tool), t.folders(tool)), ("0.165.101".to_string(), update));
    t.untouched();
}

#[test]
fn a_new_version_that_hangs_is_not_downloaded_every_day() {
    let t = Folder::new("hang");
    let f = Fake::new();
    let tool = Tool::X264;
    f.slow.set(true);
    assert!(failed(t.check(&f, tool)).contains("took longer"));
    assert!(t.state(tool, "skip").is_empty() && t.folders(tool).is_empty());
    let downloads = f.count("download");
    t.tomorrow(tool);
    assert_eq!(t.check(&f, tool), Outcome::UpToDate);
    assert_eq!(f.count("download"), downloads);
    f.slow.set(false);
    assert_eq!(t.one(&f, tool), updated(tool, "0.165.101"));
    assert_eq!(t.state(tool, "retry_after"), "0");
}

#[test]
fn a_tar_that_cannot_read_the_archive_is_the_pcs_fault() {
    let t = Folder::new("tar");
    let f = Fake::new();
    f.tar_fails.set(Some("bsdtar 3.5.2 - libarchive 3.5.2 zlib/1.2.5.f-ipp"));
    assert!(failed(t.one(&f, Tool::X264)).contains("unpacking"));
    assert!(t.state(Tool::X264, "skip").is_empty());
    f.tar_fails.set(Some("bsdtar 3.8.4 - libarchive 3.8.4 liblzma/5.8.1"));
    assert!(failed(t.one(&f, Tool::X264)).contains("unpacking"));
    assert!(!t.state(Tool::X264, "skip").is_empty());
}

#[test]
fn nvencc_is_not_downloaded_without_the_driver() {
    let mut t = Folder::new("driver");
    let f = Fake::new();
    t.remove(Tool::Nvencc);
    f.nvenc.set(false);
    assert!(failed(t.one(&f, Tool::Nvencc)).contains("NVIDIA"));
    assert!(f.count("download") == 0 && t.state(Tool::Nvencc, "skip").is_empty());
    f.nvenc.set(true);
    assert_eq!(t.one(&f, Tool::Nvencc), updated(Tool::Nvencc, "9.44"));
}

#[test]
fn svt_av1_names_with_ffms2_and_an_error_without_a_failure() {
    let tool = Tool::SvtAv1;
    let plain = "Windows_x86-64_x86-64-v3.tar.xz";
    let with = ["Windows_x86-64_ffms2_x86-64-v3.tar.xz", "Windows_x86-64_ffms2_x86-64-v3+znver2.tar.xz"];
    for name in with {
        let t = Folder::new("ffms2");
        let f = Fake::new();
        f.set(tool, vec![Release { name: Some(name.into()), ..release("2.3.2") }]);
        assert_eq!(t.one(&f, tool), updated(tool, "2.3.2"), "{name}");
    }
    let t = Folder::new("both");
    let f = Fake::new();
    f.set(tool, vec![Release { name: Some(plain.into()), also: Some(with[1].into()), ..release("2.3.2") }]);
    assert_eq!(t.one(&f, tool), updated(tool, "2.3.2"));

    f.svt_error.borrow_mut().push("2.3.3".into());
    f.set(tool, vec![release("2.3.3")]);
    assert!(failed(t.one(&f, tool)).contains("Svt[error]"));
    assert!(!t.state(tool, "skip").is_empty() && t.used(tool) == "2.3.2");
    // the fixed one gets in by itself
    f.set(tool, vec![release("2.3.4"), release("2.3.3")]);
    t.installed_ago(tool, 8);
    t.set_state(tool, "retry_after", "0");
    t.tomorrow(tool);
    assert_eq!(t.check(&f, tool), updated(tool, "2.3.4"));
}

#[test]
fn a_missing_svt_av1_falls_back_to_the_previous_series() {
    let tool = Tool::SvtAv1;
    let newest = sha256_hex(&release("4.3.2").archive(tool));
    let pre = || Release { prerelease: true, ..release("2.3.3") };
    let listed = || vec![release("4.3.2"), release("4.3.1"), pre(), release("2.3.2"), release("2.3.1")];
    let missing = |name: &str, svt_error: &[&str]| {
        let mut t = Folder::new(name);
        let f = Fake::new();
        t.remove(tool);
        f.set(tool, listed());
        f.svt_error.borrow_mut().extend(svt_error.iter().map(|v| v.to_string()));
        (t, f)
    };
    let (t, f) = missing("fallback", &["4.3.2", "4.3.1"]);
    assert_eq!(t.one(&f, tool), updated(tool, "2.3.2"));
    assert_eq!((t.used(tool).as_str(), f.count("download")), ("2.3.2", 2));
    assert_eq!(t.state(tool, "skip"), newest);
    assert_eq!(t.item(&f, tool).status, Status::Skipped("4.3.2".into()));
    // the bad one is not downloaded again by itself
    f.offline.borrow_mut().extend(TOOLS.iter().map(|x| x.0).filter(|x| *x != tool));
    t.installed_ago(tool, 8);
    t.tomorrow(tool);
    assert_eq!((t.check(&f, tool), f.count("download")), (Outcome::Skipped, 2));
    // a fixed one gets in by itself
    f.set(tool, [vec![release("4.3.3")], listed()].concat());
    t.installed_ago(tool, 8);
    t.set_state(tool, "retry_after", "0");
    t.tomorrow(tool);
    assert_eq!(t.check(&f, tool), updated(tool, "4.3.3"));

    let (t, f) = missing("fallback-good", &[]);
    assert_eq!(t.one(&f, tool), updated(tool, "4.3.2"));
    assert_eq!(f.count("download"), 1);

    let (t, f) = missing("fallback-both", &["4.3.2"]);
    f.bad.borrow_mut().push("2.3.2".into());
    let why = failed(t.one(&f, tool));
    assert!(why.contains("Svt[error]"), "{why}");
    assert!(t.folders(tool).is_empty());
    assert_eq!((t.state(tool, "skip"), f.count("download")), (newest.clone(), 2));
    // the newest is skipped: "Update all" goes straight to the older one
    f.offline.borrow_mut().extend(TOOLS.iter().map(|x| x.0).filter(|x| *x != tool));
    let why = failed(t.up(&f, Kind::Install).unwrap().tools.remove(tool as usize).1);
    assert!(!why.contains("Svt[error]"), "{why}");
    assert_eq!((t.state(tool, "skip"), f.count("download")), (newest.clone(), 3));
    f.bad.borrow_mut().clear();
    assert_eq!(t.up(&f, Kind::Install).unwrap().tools.remove(tool as usize).1, updated(tool, "2.3.2"));
    assert_eq!((t.state(tool, "skip"), f.count("download")), (newest, 4));

    // one that works is never replaced by an older series
    let t = Folder::new("fallback-own");
    let f = Fake::new();
    f.set(tool, listed());
    f.svt_error.borrow_mut().push("4.3.2".into());
    assert!(failed(t.one(&f, tool)).contains("Svt[error]"));
    assert_eq!(f.count("download"), 1);

    let mut t = Folder::new("fallback-x264");
    let f = Fake::new();
    t.remove(Tool::X264);
    f.set(Tool::X264, vec![release("0.165.101"), release("0.164.1")]);
    f.bad.borrow_mut().push("0.165.101".into());
    failed(t.one(&f, Tool::X264));
    assert_eq!(f.count("download"), 1);
}

#[test]
fn one_x265_build_is_chosen_among_its_siblings() {
    let tool = Tool::X265;
    for sibling in ["avx-clang22.1.8", "avx512-clang22.1.8", "avx2-msvc19.51", "haswell-gcc16.2.0"] {
        let t = Folder::new("siblings");
        let f = Fake::new();
        let v = newer(tool);
        let also = Some(format!("x265-{v}-abc-.Mod-by-Patman.-x64-{sibling}.7z"));
        f.set(tool, vec![Release { also, ..release(v) }]);
        assert_eq!(t.one(&f, tool), updated(tool, v), "{sibling}");
    }
}

#[test]
fn each_processor_gets_its_x265_build() {
    let tool = Tool::X265;
    let builds = [(Cpu::Avx2, "avx2-clang22.1.8"), (Cpu::Avx, "avx-clang22.1.8"), (Cpu::Any, "x86-64-gcc16.2.0")];
    for (cpu, build) in builds {
        for sibling in ["avx-msvc19.51", "avx-icc2025", "sandybridge-gcc16.2.0", "x86-64-v3-gcc16.2.0"] {
            let t = Folder::new("builds");
            let f = Fake::new();
            f.cpu.set(cpu);
            let v = newer(tool);
            let name = Some(format!("x265-{v}-abc-.Mod-by-Patman.-x64-{build}.7z"));
            let also = Some(format!("x265-{v}-abc-.Mod-by-Patman.-x64-{sibling}.7z"));
            f.set(tool, vec![Release { name, also, ..release(v) }]);
            assert_eq!(t.one(&f, tool), updated(tool, v), "{build} {sibling}");
        }
    }
}

#[test]
fn without_avx2_svt_av1_is_neither_asked_for_nor_fetched() {
    let tool = Tool::SvtAv1;
    let t = Folder::new("no-avx2");
    let f = Fake::new();
    // an update was known before the folder came to this processor
    t.one(&f, tool);
    t.set_state(tool, "latest", newer(tool));
    f.calls.borrow_mut().clear();
    f.cpu.set(Cpu::Avx);
    assert_eq!(t.one(&f, tool), Outcome::UpToDate);
    assert!(f.calls.borrow().is_empty(), "{:?}", f.calls.borrow());
    assert_eq!((t.state(tool, "latest"), t.state(tool, "latest_sha256")), (String::new(), String::new()));
    let mut t = Folder::new("no-avx2-none");
    t.remove(tool);
    assert_eq!(t.one(&f, tool), Outcome::NotInstalled);
    assert!(f.calls.borrow().is_empty(), "{:?}", f.calls.borrow());
    assert_eq!(t.one(&f, Tool::X264), updated(Tool::X264, newer(Tool::X264)));
}

fn x265_release(version: &str, build: &str) -> Release {
    let name = Some(format!("x265-{version}-abc-.Mod-by-Patman.-x64-{build}.7z"));
    Release { name, ..release(version) }
}

/// Everything checked today with x265's update built for AVX2, then the folder moves to an AVX processor.
fn moved_to_avx(name: &str) -> (Folder, Fake) {
    let t = Folder::new(name);
    let f = Fake::new();
    t.up(&f, Kind::Check).unwrap();
    assert!(!check_due_for(&t.tools, Cpu::Avx2, true));
    f.cpu.set(Cpu::Avx);
    f.set(Tool::X265, vec![x265_release(newer(Tool::X265), "avx-clang22.1.8")]);
    f.calls.borrow_mut().clear();
    (t, f)
}

fn x265_passed(t: &Folder) -> PathBuf {
    t.tool_dir(Tool::X265).join(t.state(Tool::X265, "current")).join("passed")
}

fn x265_build(t: &Folder) -> String {
    let text = std::fs::read_to_string(x265_passed(t)).unwrap();
    text.lines().find_map(|l| l.strip_prefix("build=")).unwrap_or_default().to_string()
}

/// As installed by a Synmux that did not record the build.
fn forget_x265_build(t: &Folder) {
    let text = std::fs::read_to_string(x265_passed(t)).unwrap();
    let kept: String = text.lines().filter(|l| !l.starts_with("build=")).map(|l| format!("{l}\n")).collect();
    std::fs::write(x265_passed(t), kept).unwrap();
}

#[test]
fn an_x265_that_cannot_run_is_fetched_again_at_once() {
    let tool = Tool::X265;
    let (t, f) = moved_to_avx("misfit");
    assert_eq!(t.item(&f, tool).status, Status::Misfit);
    assert!(check_due_for(&t.tools, Cpu::Avx, true));
    // what failed on the other processor does not put it off
    t.set_state(tool, "retry_after", &(unix_now() + 20 * DAY).to_string());
    assert!(check_due_for(&t.tools, Cpu::Avx, true));
    // the same version, on the same day
    assert_eq!(t.check(&f, tool), updated(tool, newer(tool)));
    assert_eq!((f.count("download"), x265_build(&t), t.state(tool, "cpu")), (1, "avx".into(), "avx".into()));
    assert_eq!(t.item(&f, tool).status, Status::Current);
    assert_eq!(t.check(&f, tool), Outcome::UpToDate);
    assert_eq!(f.count("download"), 1);
    // other tools record no build
    let x264 = t.tool_dir(Tool::X264).join(t.state(Tool::X264, "current")).join("passed");
    assert!(!std::fs::read_to_string(x264).unwrap().contains("build="));
    t.untouched();

    // a lower version too
    let (t, f) = moved_to_avx("misfit-lower");
    f.set(tool, vec![x265_release("4.3+0", "avx-clang22.1.8")]);
    assert_eq!(t.check(&f, tool), updated(tool, "4.3+0"));
}

#[test]
fn a_failed_download_of_a_misfit_waits_a_day() {
    let tool = Tool::X265;
    let (t, f) = moved_to_avx("misfit-hash");
    f.tampered.set(true);
    assert!(failed(t.check(&f, tool)).contains("sha256"));
    assert_eq!(t.check(&f, tool), Outcome::UpToDate);
    assert_eq!(f.count("download"), 1);
    assert!(!check_due_for(&t.tools, Cpu::Avx, true));
    t.tomorrow(tool);
    f.tampered.set(false);
    // offline does not use up the day
    f.offline.borrow_mut().push(tool);
    failed(t.check(&f, tool));
    assert!(check_due_for(&t.tools, Cpu::Avx, true));
    f.offline.borrow_mut().clear();
    assert_eq!(t.check(&f, tool), updated(tool, newer(tool)));
}

#[test]
fn a_bad_build_for_this_processor_is_skipped() {
    let tool = Tool::X265;
    let (t, f) = moved_to_avx("misfit-bad");
    let old = t.state(tool, "current");
    f.bad.borrow_mut().push(newer(tool).into());
    let why = failed(t.check(&f, tool));
    assert!(why.starts_with("The new x265 failed"), "{why}");
    assert!(!t.state(tool, "skip").is_empty());
    assert_eq!((t.folders(tool), t.state(tool, "current")), (vec![old.clone()], old));
    assert_eq!(t.item(&f, tool).status, Status::Misfit);
    // asked on this processor: the day and the wait after a failure count
    t.tomorrow(tool);
    assert!(!check_due_for(&t.tools, Cpu::Avx, true));
    t.set_state(tool, "retry_after", "0");
    assert_eq!(t.check(&f, tool), Outcome::Skipped);
    assert_eq!(f.count("download"), 1);
    t.untouched();
}

#[test]
fn offline_or_cancelled_keeps_the_old_x265_and_tries_again() {
    let tool = Tool::X265;
    let (t, f) = moved_to_avx("misfit-offline");
    let old = t.state(tool, "current");
    f.offline.borrow_mut().push(tool);
    failed(t.check(&f, tool));
    assert_eq!((t.state(tool, "current"), t.state(tool, "cpu"), t.state(tool, "retry_after")), (old.clone(), "avx2".into(), "0".into()));
    assert!(check_due_for(&t.tools, Cpu::Avx, true));
    f.offline.borrow_mut().clear();
    f.cancel.set(Some(At::Download));
    assert_eq!(t.up(&f, Kind::Check), Err(Error::Cancelled));
    assert_eq!((t.state(tool, "current"), t.state(tool, "cpu")), (old, "avx2".into()));
    assert!(check_due_for(&t.tools, Cpu::Avx, true));
    f.cancel.set(None);
    assert_eq!(t.check(&f, tool), updated(tool, newer(tool)));
}

#[test]
fn a_slower_x265_waits_for_the_usual_check() {
    let tool = Tool::X265;
    let (t, f) = moved_to_avx("misfit-back");
    assert_eq!(t.check(&f, tool), updated(tool, newer(tool)));
    f.cpu.set(Cpu::Avx2);
    f.set(tool, vec![x265_release(newer(tool), "avx2-clang22.1.8")]);
    assert_eq!(t.item(&f, tool).status, Status::Current);
    assert_eq!(t.check(&f, tool), Outcome::UpToDate);
    assert_eq!(f.count("download"), 1);
    // never a lower version
    f.set(tool, vec![x265_release("4.3+0", "avx2-clang22.1.8")]);
    t.installed_ago(tool, 8);
    t.tomorrow(tool);
    assert_eq!(t.check(&f, tool), Outcome::UpToDate);
    f.set(tool, vec![x265_release(newer(tool), "avx2-clang22.1.8")]);
    t.tomorrow(tool);
    assert_eq!(t.check(&f, tool), updated(tool, newer(tool)));
    assert_eq!((f.count("download"), x265_build(&t)), (2, "avx2".into()));
    t.untouched();
}

#[test]
fn an_x265_without_a_recorded_build_is_fetched_again_only_without_avx2() {
    let tool = Tool::X265;
    let (t, f) = moved_to_avx("misfit-unrecorded");
    forget_x265_build(&t);
    assert!(!check_due_for(&t.tools, Cpu::Avx2, true));
    f.cpu.set(Cpu::Avx2);
    assert_eq!(t.item(&f, tool).status, Status::Current);
    f.cpu.set(Cpu::Avx);
    assert!(check_due_for(&t.tools, Cpu::Avx, true));
    assert_eq!(t.check(&f, tool), updated(tool, newer(tool)));
    assert_eq!(x265_build(&t), "avx");
    t.tomorrow(tool);
    assert_eq!(t.check(&f, tool), Outcome::UpToDate);
    assert_eq!(f.count("download"), 1);
}

#[test]
fn the_users_own_x265_is_no_misfit() {
    let tool = Tool::X265;
    let t = Folder::new("misfit-own");
    let f = Fake::new();
    f.set(tool, Vec::new());
    t.up(&f, Kind::Check).unwrap();
    f.cpu.set(Cpu::Avx);
    assert!(!check_due_for(&t.tools, Cpu::Avx, true));
    assert_ne!(t.item(&f, tool).status, Status::Misfit);
    assert!(!needs_newer(&overlay(t.tools.clone()).x265, Cpu::Any));
    assert_eq!(f.count("download"), f.count("tar"));
    assert!(t.folders(tool).is_empty());
    t.untouched();
}

#[test]
fn an_own_x265_that_cannot_run_does_not_take_over() {
    let tool = Tool::X265;
    let (mut t, f) = moved_to_avx("misfit-own-bad");
    f.cpu.set(Cpu::Avx2);
    t.put(tool, "?built for another processor");
    t.tomorrow(tool);
    assert_eq!(t.check(&f, tool), Outcome::UpToDate);
    assert_eq!(t.used(tool), newer(tool));
    assert_ne!(t.state(tool, "current"), "original");
    t.untouched();
}

#[test]
fn a_time_kept_to_two_seconds_is_the_same_file() {
    let tool = Tool::X265;
    let (t, _) = moved_to_avx("stamp");
    let own = t.tool_dir(tool).join("x265.exe");
    let file = std::fs::File::options().write(true).open(&own).unwrap();
    let written = file.metadata().unwrap().modified().unwrap();
    file.set_modified(written + Duration::from_secs(2)).unwrap();
    assert_eq!(t.used(tool), newer(tool));
    file.set_modified(written + Duration::from_secs(3)).unwrap();
    assert_eq!(t.used(tool), original(tool));
}

#[test]
fn a_conversion_is_stopped_before_an_x265_built_for_a_newer_processor() {
    let (t, _) = moved_to_avx("misfit-stop");
    let exe = overlay(t.tools.clone()).x265;
    assert!(needs_newer(&exe, Cpu::Avx) && needs_newer(&exe, Cpu::Any) && !needs_newer(&exe, Cpu::Avx2));
    // without a record the program itself tells, and Settings offers another
    assert!(!offers_update(&exe, Cpu::Avx));
    forget_x265_build(&t);
    assert!(!needs_newer(&exe, Cpu::Any));
    assert!(offers_update(&exe, Cpu::Avx) && !offers_update(&exe, Cpu::Avx2));
}

#[test]
fn times_from_a_clock_that_was_ahead_are_ignored() {
    let t = Folder::new("ahead");
    let f = Fake::new();
    let tool = Tool::X264;
    t.one(&f, tool);
    for other in TOOLS.iter().map(|x| x.0).filter(|x| *x != tool) {
        t.one(&f, other);
    }
    t.tomorrow(tool);
    t.installed_ago(tool, 8);
    t.set_state(tool, "retry_after", &(unix_now() + 20 * DAY).to_string());
    assert!(!check_due(&t.tools));
    t.set_state(tool, "retry_after", &(unix_now() + 40 * DAY).to_string());
    assert!(check_due(&t.tools));
    t.set_state(tool, "retry_after", "0");
    let dir = t.tool_dir(tool);
    std::fs::rename(dir.join(t.state(tool, "current")), dir.join("99990101-000000")).unwrap();
    t.set_state(tool, "current", "99990101-000000");
    assert!(check_due(&t.tools));
}

#[test]
fn the_libraries_are_installed_only_by_their_own_click() {
    let t = Folder::new("dll");
    let f = Fake::new();
    let libraries = [Tool::Avisynth, Tool::Bestsource];
    for kind in [Kind::Check, Kind::All, Kind::Install] {
        let r = t.up(&f, kind).unwrap();
        assert!(libraries.iter().all(|x| r.tools[*x as usize].1 == Outcome::NotInstalled), "{r:?}");
    }
    for tool in libraries {
        assert!(!t.item(&f, tool).present && t.folders(tool).is_empty());
        assert_eq!(t.one(&f, tool), updated(tool, newer(tool)));
        let item = t.item(&f, tool);
        assert!(item.present && item.version == newer(tool), "{item:?}");
        assert_eq!(t.used(tool), newer(tool));
        let bin = overlay(t.tools.clone());
        let dll = if tool == Tool::Avisynth { bin.avisynth } else { bin.bestsource };
        let mut names: Vec<_> = std::fs::read_dir(dll.parent().unwrap()).unwrap().map(|e| e.unwrap().file_name()).collect();
        names.sort();
        let mut wanted = vec![dll.file_name().unwrap().to_owned()];
        if tool == Tool::Avisynth {
            wanted.extend(DLLS.map(Into::into));
        }
        wanted.sort();
        assert_eq!(names, wanted);
    }
    let r = t.up(&f, Kind::All).unwrap();
    assert!(r.tools[Tool::Avisynth as usize..].iter().all(|x| x.1 == Outcome::UpToDate), "{r:?}");
    t.untouched();
}

#[test]
fn the_hdr_tools_are_installed_by_their_own_click_and_then_updated() {
    let t = Folder::new("hdr-tools");
    let f = Fake::new();
    f.has_vcrt.set(false);
    for tool in [Tool::DoviTool, Tool::Hdr10plusTool] {
        assert_eq!(t.check(&f, tool), Outcome::NotInstalled);
        // other assets of the same release are not taken
        let v = original(tool);
        for (i, also) in [format!("libdovi-{v}-x86_64-pc-windows-msvc.zip"), format!("{}-{v}-aarch64-pc-windows-msvc.zip", TOOLS[tool as usize].2)].into_iter().enumerate() {
            let t = Folder::new(&format!("hdr-asset-{}-{i}", tool as usize));
            f.set(tool, vec![Release { also: Some(also.clone()), ..release(v) }]);
            assert_eq!(t.one(&f, tool), updated(tool, v), "{also}");
        }
        f.set(tool, vec![release(v)]);
        assert_eq!(t.one(&f, tool), updated(tool, v));
        assert_eq!(t.used(tool), v);
        assert_eq!(dlls_in(&t, tool), DLLS.len());
        f.set(tool, vec![release(newer(tool))]);
        t.tomorrow(tool);
        t.installed_ago(tool, 8);
        let r = t.up(&f, Kind::All).unwrap();
        assert_eq!(r.tools[tool as usize].1, updated(tool, newer(tool)), "{r:?}");
    }
    t.untouched();
}

#[test]
fn the_librarys_version_is_the_one_in_the_asset_name() {
    let t = Folder::new("dll-names");
    let f = Fake::new();
    let others = [
        (Tool::Avisynth, ["AviSynthPlus_3.7.6_20261025.exe", "AviSynthPlus_3.7.6-filesonly.7z"]),
        (Tool::Bestsource, ["BestSource-R23-win64-mingw.zip", "BestSource-R23-RC1-win64-msvc.zip"]),
    ];
    for (tool, names) in others {
        for name in names {
            f.set(tool, vec![Release { name: Some(name.into()), ..release(newer(tool)) }]);
            assert!(failed(t.one(&f, tool)).contains("No usable release"), "{name}");
        }
        f.set(tool, vec![Release { tag: Some("other".into()), also: Some(names[0].into()), ..release(newer(tool)) }]);
        assert_eq!(t.one(&f, tool), updated(tool, newer(tool)));
    }
}

#[test]
fn vceencc_and_qsvencc_wait_for_a_click_and_a_card() {
    let t = Folder::new("rigaya");
    let f = Fake::new();
    let rigaya = [(Tool::Vceencc, "AMD graphics card"), (Tool::Qsvencc, "Intel graphics")];
    // asking GitHub for them would fail
    f.offline.borrow_mut().extend(rigaya.map(|x| x.0));
    for kind in [Kind::Check, Kind::All, Kind::Install] {
        let r = t.up(&f, kind).unwrap();
        for (tool, _) in rigaya {
            assert_eq!(r.tools[tool as usize].1, Outcome::NotInstalled);
        }
    }
    f.offline.borrow_mut().clear();
    for (tool, why) in rigaya {
        let asked = f.count("list");
        assert!(failed(t.one(&f, tool)).contains(why));
        assert!(f.count("list") == asked && t.folders(tool).is_empty());
    }
    f.amd.set(true);
    assert_eq!(t.one(&f, Tool::Vceencc), updated(Tool::Vceencc, "9.26"));
    assert!(failed(t.one(&f, Tool::Qsvencc)).contains("Intel graphics"));
    f.intel.set(true);
    assert_eq!(t.one(&f, Tool::Qsvencc), updated(Tool::Qsvencc, "8.41"));
    for (tool, _) in rigaya {
        let item = t.item(&f, tool);
        assert!(item.present && item.version == newer(tool), "{item:?}");
        assert_eq!(t.used(tool), newer(tool));
        assert_eq!(t.up(&f, Kind::All).unwrap().tools[tool as usize].1, Outcome::UpToDate);
    }
    t.untouched();
}

#[test]
fn install_brings_the_program_of_the_card_there_is() {
    let t = Folder::new("rigaya-install");
    let f = Fake::new();
    f.amd.set(true);
    let r = t.up(&f, Kind::Install).unwrap();
    assert_eq!(r.tools[Tool::Vceencc as usize].1, updated(Tool::Vceencc, "9.26"));
    assert_eq!(r.tools[Tool::Qsvencc as usize].1, Outcome::NotInstalled);
}

#[test]
fn an_installed_vceencc_whose_card_is_gone_stays() {
    let t = Folder::new("rigaya-gone");
    let f = Fake::new();
    let tool = Tool::Vceencc;
    f.amd.set(true);
    assert_eq!(t.one(&f, tool), updated(tool, "9.26"));
    f.set(tool, vec![release("9.27")]);
    f.amd.set(false);
    assert!(failed(t.one(&f, tool)).contains("AMD graphics card"));
    t.installed_ago(tool, 8);
    t.tomorrow(tool);
    assert!(failed(t.check(&f, tool)).contains("AMD graphics card"));
    assert!(t.state(tool, "skip").is_empty() && t.item(&f, tool).present);
    assert_eq!((t.folders(tool).len(), t.used(tool)), (1, "9.26".to_string()));
    t.untouched();
}

#[test]
fn the_versions_of_vceencc_and_qsvencc_come_from_the_tag() {
    let t = Folder::new("rigaya-names");
    let f = Fake::new();
    f.amd.set(true);
    f.intel.set(true);
    let others = [
        (Tool::Vceencc, ["VCEEncC_9.26_Win32.7z", "VCEEncC_9.26_x64.zip"]),
        (Tool::Qsvencc, ["QSVEncC_8.41_Win32.7z", "QSVEncC_beta_x64.7z"]),
    ];
    for (tool, names) in others {
        for name in names {
            f.set(tool, vec![Release { name: Some(name.into()), ..release(newer(tool)) }]);
            assert!(failed(t.one(&f, tool)).contains("No usable release"), "{name}");
        }
        f.set(tool, vec![Release { also: Some(names[0].into()), ..release(newer(tool)) }]);
        assert_eq!(t.one(&f, tool), updated(tool, newer(tool)));
    }
}

#[test]
fn a_new_ffmpeg_must_open_avisynth_scripts_the_one_in_use_need_not() {
    let t = Folder::new("demuxer");
    let f = Fake::new();
    let tool = Tool::Ffmpeg;
    f.no_demuxer.borrow_mut().push(newer(tool).into());
    assert!(failed(t.one(&f, tool)).contains("AviSynth"));
    assert!(!t.state(tool, "skip").is_empty() && t.used(tool) == original(tool));
    *f.no_demuxer.borrow_mut() = vec![original(tool).into()];
    f.set(tool, vec![release("102")]);
    // the check tests the one in use before it downloads
    t.set_state(tool, "retry_after", "0");
    t.tomorrow(tool);
    assert_eq!(t.check(&f, tool), updated(tool, "102"));
    t.untouched();
}

/// The two tools that bring Microsoft's DLLs.
const RUNTIME: [Tool; 2] = [Tool::SvtAv1, Tool::Avisynth];

fn bin(t: &Folder, tool: Tool) -> PathBuf {
    t.tool_dir(tool).join(t.state(tool, "current")).join("bin")
}

fn dlls_in(t: &Folder, tool: Tool) -> usize {
    DLLS.iter().filter(|d| bin(t, tool).join(d).is_file()).count()
}

/// Installs from before the DLLs came with them, on a Windows that has no runtime.
fn older(name: &str) -> (Folder, Fake) {
    let t = Folder::new(name);
    let f = Fake::new();
    for tool in RUNTIME {
        assert_eq!(t.one(&f, tool), updated(tool, newer(tool)));
        for dll in DLLS {
            std::fs::remove_file(bin(&t, tool).join(dll)).unwrap();
        }
    }
    // the rest is looked at too, so only the DLLs are left to do
    t.up(&f, Kind::Check).unwrap();
    f.has_vcrt.set(false);
    f.calls.borrow_mut().clear();
    (t, f)
}

#[test]
fn svt_av1_and_avisynth_bring_the_dlls_and_no_other_tool_does() {
    let t = Folder::new("vcrt-new");
    let f = Fake::new();
    t.one(&f, Tool::X264);
    t.one(&f, Tool::Ffmpeg);
    assert_eq!((f.count("get-vcrt"), dlls_in(&t, Tool::X264), dlls_in(&t, Tool::Ffmpeg)), (0, 0, 0));
    for tool in RUNTIME {
        assert_eq!(t.one(&f, tool), updated(tool, newer(tool)));
        assert_eq!(dlls_in(&t, tool), 8);
    }
    // the system has its own: nothing goes beside AviSynth
    assert_eq!((f.count("get-vcrt"), f.count("runtime beside")), (2, 0));
    assert!(!t.dir.join("filters").exists());
    t.untouched();

    let t = Folder::new("vcrt-none");
    let f = Fake::new();
    f.has_vcrt.set(false);
    assert_eq!(t.one(&f, Tool::Avisynth), updated(Tool::Avisynth, newer(Tool::Avisynth)));
    assert_eq!(dlls_in(&t, Tool::Avisynth), 8);
    assert!(f.count("runtime beside") > 0);
}

#[test]
fn the_wheel_the_engine_keeps_is_used_without_a_download() {
    let t = Folder::new("vcrt-kept");
    let f = Fake::new();
    let kept = t.dir.join("filters").join(VCRT_FILE);
    std::fs::create_dir_all(kept.parent().unwrap()).unwrap();
    std::fs::write(&kept, VCRT).unwrap();
    t.one(&f, Tool::SvtAv1);
    assert_eq!((f.count("get-vcrt"), dlls_in(&t, Tool::SvtAv1)), (0, 8));
    assert_eq!(std::fs::read(&kept).unwrap(), VCRT);
    // a damaged one is left as it is
    std::fs::write(&kept, "cut").unwrap();
    t.one(&f, Tool::Avisynth);
    assert_eq!((f.count("get-vcrt"), dlls_in(&t, Tool::Avisynth)), (1, 8));
    assert_eq!(std::fs::read(&kept).unwrap(), b"cut");
}

#[test]
fn without_the_dlls_a_new_install_needs_windows_own() {
    for case in 0..3 {
        for has_vcrt in [false, true] {
            let t = Folder::new("vcrt-fail");
            let f = Fake::new();
            f.has_vcrt.set(has_vcrt);
            match case {
                0 => f.no_pypi.set(true),
                1 => f.bad_vcrt.set(true),
                _ => f.unsigned.set(Some("vcruntime140.dll")),
            }
            for tool in RUNTIME {
                if has_vcrt {
                    assert_eq!(t.one(&f, tool), updated(tool, newer(tool)), "{case}");
                    let next = if tool == Tool::SvtAv1 { "4.3+3" } else { "3.7.7" };
                    f.set(tool, vec![release(next)]);
                    assert_eq!(t.one(&f, tool), updated(tool, next), "{case}");
                    assert_eq!(dlls_in(&t, tool), 0);
                    continue;
                }
                let why = failed(t.one(&f, tool));
                assert!(why.contains(["HTTPS_PROXY", "sha256", "not signed by Microsoft"][case]), "{why}");
                assert!(t.folders(tool).is_empty() && f.count("download") == 0);
                assert_eq!((t.state(tool, "retry_after"), t.state(tool, "skip")), ("0".into(), String::new()));
            }
            t.untouched();
        }
    }
    // the version in use stays
    let t = Folder::new("vcrt-stays");
    let f = Fake::new();
    t.one(&f, Tool::SvtAv1);
    let old = t.folders(Tool::SvtAv1);
    f.has_vcrt.set(false);
    f.bad_vcrt.set(true);
    f.set(Tool::SvtAv1, vec![release("4.3+3")]);
    assert!(failed(t.one(&f, Tool::SvtAv1)).contains("sha256"));
    assert_eq!((t.folders(Tool::SvtAv1), t.used(Tool::SvtAv1)), (old, newer(Tool::SvtAv1).into()));
}

#[test]
fn an_older_install_gets_the_dlls_once() {
    let (t, f) = older("vcrt-old");
    // checked today: the daily check waits
    assert!(!check_due_for(&t.tools, Cpu::Avx2, false));
    assert_eq!(t.check(&f, Tool::SvtAv1), Outcome::UpToDate);
    assert_eq!(f.count("get-vcrt"), 0);
    t.tomorrow(Tool::SvtAv1);
    assert!(check_due_for(&t.tools, Cpu::Avx2, false));
    let folders = t.folders(Tool::SvtAv1);
    assert_eq!(t.check(&f, Tool::SvtAv1), Outcome::UpToDate);
    assert_eq!((dlls_in(&t, Tool::SvtAv1), f.count("get-vcrt")), (8, 1));
    assert_eq!(t.folders(Tool::SvtAv1), folders);
    // a click, without waiting a day; a DLL already there stays
    std::fs::write(bin(&t, Tool::Avisynth).join(DLLS[0]), "mine").unwrap();
    assert_eq!(t.one(&f, Tool::Avisynth), Outcome::UpToDate);
    assert_eq!((dlls_in(&t, Tool::Avisynth), f.count("get-vcrt")), (8, 2));
    assert_eq!(std::fs::read(bin(&t, Tool::Avisynth).join(DLLS[0])).unwrap(), b"mine");
    assert_eq!(t.folders(Tool::Avisynth).len(), 1);
    for tool in RUNTIME {
        t.tomorrow(tool);
        t.one(&f, tool);
    }
    assert_eq!(f.count("get-vcrt"), 2);
    t.untouched();
}

#[test]
fn an_older_install_is_left_alone_with_windows_runtime_or_without_avx2() {
    let (t, f) = older("vcrt-left");
    f.has_vcrt.set(true);
    for tool in RUNTIME {
        t.tomorrow(tool);
        t.one(&f, tool);
        assert_eq!(dlls_in(&t, tool), 0);
    }
    f.has_vcrt.set(false);
    f.cpu.set(Cpu::Avx);
    t.tomorrow(Tool::SvtAv1);
    t.one(&f, Tool::SvtAv1);
    assert_eq!((f.count("get-vcrt"), dlls_in(&t, Tool::SvtAv1)), (0, 0));
}

#[test]
fn offline_the_dlls_wait_a_day_and_nothing_changes() {
    let (t, f) = older("vcrt-offline");
    f.no_pypi.set(true);
    let tool = Tool::SvtAv1;
    t.tomorrow(tool);
    let folders = t.folders(tool);
    assert!(failed(t.check(&f, tool)).contains("HTTPS_PROXY"));
    assert_ne!(t.state(tool, "checked"), "0");
    assert!(!check_due_for(&t.tools, Cpu::Avx2, false));
    assert_eq!(t.check(&f, tool), Outcome::UpToDate);
    assert_eq!(f.count("get-vcrt"), 1);
    assert_eq!((t.folders(tool), dlls_in(&t, tool), t.used(tool)), (folders, 0, newer(tool).into()));
}

#[test]
fn a_cancel_at_the_dlls_leaves_nothing() {
    let t = Folder::new("vcrt-cancel");
    let f = Fake::new();
    f.cancel.set(Some(At::Runtime));
    for tool in RUNTIME {
        assert_eq!(t.up(&f, Kind::One(tool)), Err(Error::Cancelled));
        assert!(t.folders(tool).is_empty() && t.state(tool, "skip").is_empty());
    }
    let (t, f) = older("vcrt-cancel-old");
    f.cancel.set(Some(At::Runtime));
    let tool = Tool::SvtAv1;
    t.tomorrow(tool);
    let folders = t.folders(tool);
    assert_eq!(t.up(&f, Kind::One(tool)), Err(Error::Cancelled));
    assert_eq!((t.folders(tool), dlls_in(&t, tool), t.state(tool, "checked")), (folders, 0, "0".into()));
}

#[test]
fn the_users_own_svt_av1_gets_no_dlls() {
    let t = Folder::new("vcrt-own");
    let f = Fake::new();
    f.has_vcrt.set(false);
    f.set(Tool::SvtAv1, Vec::new());
    assert!(failed(t.one(&f, Tool::SvtAv1)).contains("No usable release"));
    assert_eq!(f.count("get-vcrt"), 0);
    assert!(DLLS.iter().all(|d| !t.tool_dir(Tool::SvtAv1).join(d).exists()));
    t.untouched();
}

#[test]
fn windows_runtime_is_the_three_dlls() {
    let dir = new_folder("upd-system");
    for dll in ["msvcp140.dll", "vcruntime140.dll", "vcruntime140_1.dll"] {
        assert!(!vcrt_in(&dir));
        std::fs::write(dir.join(dll), "x").unwrap();
    }
    assert!(vcrt_in(&dir));
}

#[test]
fn bestsource_is_not_downloaded_without_avisynth() {
    let t = Folder::new("alone");
    let f = Fake::new();
    assert!(failed(t.one(&f, Tool::Bestsource)).contains("install it first"));
    assert_eq!(f.count("download"), 0);
    assert!(t.state(Tool::Bestsource, "skip").is_empty());
}

#[test]
fn bestsource_is_not_blamed_for_an_avisynth_without_the_dlls() {
    let (t, f) = older("vcrt-blame");
    assert!(failed(t.one(&f, Tool::Bestsource)).contains("update it first"));
    assert_eq!(f.count("download"), 0);
    assert!(t.state(Tool::Bestsource, "skip").is_empty());
    t.one(&f, Tool::Avisynth);
    assert_eq!(t.one(&f, Tool::Bestsource), updated(Tool::Bestsource, newer(Tool::Bestsource)));
}

#[test]
fn a_library_is_updated() {
    let t = Folder::new("dll-new");
    let f = Fake::new();
    for (tool, next) in [(Tool::Avisynth, "3.7.7"), (Tool::Bestsource, "24")] {
        assert_eq!(t.one(&f, tool), updated(tool, newer(tool)));
        f.set(tool, vec![release(next)]);
        assert_eq!(t.one(&f, tool), updated(tool, next));
        assert_eq!(t.used(tool), next);
        assert_eq!(t.check(&f, tool), Outcome::UpToDate);
        assert_eq!(t.folders(tool), [t.state(tool, "current")]);
    }
}

#[test]
fn an_ffmpeg_without_the_demuxer_blocks_the_avisynth_download() {
    let t = Folder::new("old-ffmpeg");
    let f = Fake::new();
    f.no_demuxer.borrow_mut().push(original(Tool::Ffmpeg).into());
    assert!(failed(t.one(&f, Tool::Avisynth)).contains("update it first"));
    assert_eq!(f.count("download"), 0);
    assert!(t.state(Tool::Avisynth, "skip").is_empty());
}

#[test]
fn opusenc_is_installed_when_missing() {
    let mut t = Folder::new("opus-missing");
    let f = Fake::new();
    let tool = Tool::Opus;
    t.remove(tool);
    assert_eq!(t.check(&f, tool), Outcome::NotInstalled);
    assert_eq!(t.one(&f, tool), updated(tool, newer(tool)));
    assert!(t.item(&f, tool).present);
    assert_eq!(t.used(tool), newer(tool));
    // the same version: up to date
    assert_eq!(t.one(&f, tool), Outcome::UpToDate);
    assert_eq!(t.folders(tool).len(), 1);
    t.untouched();
}

#[test]
fn an_opusenc_download_that_cannot_be_read_waits() {
    let t = Folder::new("opus-unreadable");
    let f = Fake::new();
    let tool = Tool::Opus;
    f.unreadable.set(true);
    assert!(failed(t.one(&f, tool)).contains("read the download"));
    assert!(t.folders(tool).is_empty() && t.state(tool, "skip").is_empty() && t.state(tool, "retry_after") != "0");
    assert_eq!(t.used(tool), original(tool));
    t.untouched();
}

#[test]
fn an_opusenc_of_another_site_that_is_newer_stays() {
    let t = Folder::new("opus-rarewares");
    let f = Fake::new();
    let tool = Tool::Opus;
    f.set(tool, vec![release("1.6.0+0")]);
    assert_eq!(t.one(&f, tool), updated(tool, "1.6.0+0"));
    // as RareWares numbered it, and with no hash to compare
    f.set(tool, vec![release("1.4.0+0")]);
    t.set_state(tool, "current_sha256", "unverified https://www.rarewares.org/files/opus/x.zip 2026-03-30");
    t.set_state(tool, "seen", "1");
    assert_eq!(t.one(&f, tool), Outcome::UpToDate);
    assert_eq!(t.used(tool), "1.6.0+0");
    f.set(tool, vec![release("1.7.0+0")]);
    assert_eq!(t.one(&f, tool), updated(tool, "1.7.0+0"));
    t.untouched();
}

/// Everything is real but the fetching, which serves the two local archives.
struct Local {
    /// the list's URL, the archive's URL and the archive
    served: Vec<(String, String, String, PathBuf)>,
}

impl Steps for Local {
    fn run(&self, cmd: Command, name: &str, timeout: Duration, ctl: &Control) -> Result<Done, Error> {
        if Path::new(cmd.get_program()).file_stem() != Some(OsStr::new("curl")) {
            return Real.run(cmd, name, timeout, ctl);
        }
        let args: Vec<_> = cmd.get_args().map(|a| a.to_string_lossy().into_owned()).collect();
        let url = args.last().unwrap();
        let to = Path::new(&args[args.iter().position(|a| a == "-o").unwrap() + 1]);
        for (list, json, download, file) in &self.served {
            if url == list {
                std::fs::write(to, json).unwrap();
                return done(0, "");
            }
            if url == download {
                std::fs::copy(file, to).unwrap();
                return done(0, "");
            }
        }
        // the Visual C++ files are fetched for real
        if url.starts_with("https://files.pythonhosted.org/") {
            return Real.run(cmd, name, timeout, ctl);
        }
        panic!("unexpected URL {url}");
    }
}

#[test]
#[ignore = "needs the archives in SYNMUX_TEST_AVS and SYNMUX_TEST_BS and the updated ffmpeg of runtime/tools"]
fn real_install_of_the_libraries() {
    let served = |var: &str, repo: &str, tag: &str| {
        let file = PathBuf::from(std::env::var_os(var).expect(var));
        let data = std::fs::read(&file).unwrap();
        let name = if var == "SYNMUX_TEST_AVS" { "AviSynthPlus_3.7.6_20261025-filesonly.7z" } else { "BestSource-R23-win64-msvc.zip" };
        let url = format!("https://github.com/{repo}/releases/download/{tag}/{name}");
        let json = serde_json::json!([{
            "tag_name": tag, "draft": false, "prerelease": false, "published_at": iso(10),
            "assets": [{ "name": name, "updated_at": iso(10), "digest": format!("sha256:{}", sha256_hex(&data)),
                         "size": data.len(), "browser_download_url": url }],
        }]);
        (format!("https://api.github.com/repos/{repo}/releases?per_page=20"), json.to_string(), url, file)
    };
    let steps = Local {
        served: vec![
            served("SYNMUX_TEST_AVS", "AviSynth/AviSynthPlus", "v3.7.6"),
            served("SYNMUX_TEST_BS", "vapoursynth/bestsource", "R23"),
        ],
    };
    let live = Path::new(env!("CARGO_MANIFEST_DIR")).ancestors().nth(2).unwrap().join("runtime/tools");
    let installs = ["updates/ffmpeg", "ffmpeg"].into_iter().flat_map(|d| std::fs::read_dir(live.join(d)).into_iter().flatten().flatten());
    let ffmpeg = installs.map(|e| e.path().join("bin/ffmpeg.exe")).filter(|p| p.is_file()).max_by_key(|p| p.components().rev().nth(2).map(|c| c.as_os_str().to_owned()));
    let accents = std::env::var_os("SYNMUX_TEST_ACCENTS").is_some();
    let dir = new_folder(if accents { "upd-libs-Jos\u{e9}" } else { "upd-libs" });
    println!("tools: {}", dir.display());
    std::fs::create_dir_all(dir.join("ffmpeg")).unwrap();
    std::fs::copy(ffmpeg.expect("no updated ffmpeg"), dir.join("ffmpeg/ffmpeg.exe")).unwrap();
    let tools = Tools::at(&dir).absolute();
    for tool in [Tool::Avisynth, Tool::Bestsource] {
        let r = update_with(&steps, &tools, Kind::One(tool), &Control::new(), &mut |_, _| {}).unwrap();
        println!("{r:?}");
        assert!(matches!(r.tools[0].1, Outcome::Updated { .. }), "{r:?}");
    }
    let used = overlay(tools.clone());
    for dll in [&used.avisynth, &used.bestsource] {
        assert!(dll.starts_with(&dir) && dll.parent().unwrap().ends_with("bin"), "{dll:?}");
        let names: Vec<_> = std::fs::read_dir(dll.parent().unwrap()).unwrap().map(|e| e.unwrap().file_name()).collect();
        assert_eq!(names.len(), if *dll == used.avisynth { 1 + DLLS.len() } else { 1 });
    }
    let made = synmux_core::tools::command(&used.ffmpeg)
        .current_dir(&dir)
        .args(["-loglevel", "error", "-nostdin", "-f", "lavfi", "-i", "testsrc2=size=320x240:rate=24"])
        .args(["-frames:v", "24", "-pix_fmt", "yuv420p", "-c:v", "ffv1", "clip.mkv"])
        .status()
        .unwrap();
    assert!(made.success());
    std::fs::write(dir.join("clip.avs"), "BSVideoSource(\"clip.mkv\", cachemode=0)\n").unwrap();
    let media = probe::probe(&used, &dir.join("clip.avs")).unwrap();
    let video = media.tracks.iter().find_map(|t| t.video.as_ref()).unwrap();
    assert_eq!((video.width, video.height, video.fps), (320, 240, Some((24, 1))));
}

#[test]
#[ignore = "downloads SVT-AV1 from GitHub"]
fn real_install_of_svt_av1() {
    let live = Path::new(env!("CARGO_MANIFEST_DIR")).ancestors().nth(2).unwrap().join("runtime/tools");
    let installs = ["updates/ffmpeg", "ffmpeg"].into_iter().flat_map(|d| std::fs::read_dir(live.join(d)).into_iter().flatten().flatten());
    let ffmpeg = installs
        .map(|e| e.path().join("bin/ffmpeg.exe"))
        .filter(|p| p.is_file())
        .max_by_key(|p| p.components().rev().nth(2).map(|c| c.as_os_str().to_owned()));
    let dir = new_folder("upd-svt");
    println!("tools: {}", dir.display());
    std::fs::create_dir_all(dir.join("ffmpeg")).unwrap();
    std::fs::copy(ffmpeg.expect("no updated ffmpeg"), dir.join("ffmpeg/ffmpeg.exe")).unwrap();
    let tools = Tools::at(&dir).absolute();
    let mut progress = |s: String, p: f32| println!("{p:.2} {s}");
    let r = update(&tools, Kind::One(Tool::SvtAv1), &Control::new(), &mut progress).unwrap();
    println!("{r:?}");
    assert!(matches!(r.tools[0].1, Outcome::Updated { .. }), "{r:?}");
    let used = overlay(tools.clone()).svtav1;
    assert!(used.starts_with(&dir) && used.is_file(), "{used:?}");
    let item = list(&tools, &Control::new()).into_iter().find(|i| i.tool == Tool::SvtAv1).unwrap();
    println!("{item:?}");
}

fn files(dir: &Path, out: &mut Vec<PathBuf>) {
    for e in std::fs::read_dir(dir).unwrap().flatten() {
        if e.path().is_dir() {
            files(&e.path(), out);
        } else {
            out.push(e.path());
        }
    }
}

fn copy(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).unwrap();
    for e in std::fs::read_dir(from).unwrap().flatten() {
        // only the user's own files, not the app's updates beside them
        if e.path().join("synmux-tool.txt").is_file() || e.file_name() == "state.txt" {
        } else if e.path().is_dir() {
            copy(&e.path(), &to.join(e.file_name()));
        } else {
            std::fs::copy(e.path(), to.join(e.file_name())).unwrap();
        }
    }
}

#[test]
#[ignore = "downloads about 520 MB from GitHub and mkvtoolnix.download"]
fn real_update() {
    let real = Path::new(env!("CARGO_MANIFEST_DIR")).ancestors().nth(2).unwrap().join("runtime").join("tools");
    assert!(real.is_dir(), "runtime/tools not found");
    let dir = new_folder("upd-real");
    let subs = [
        "ffmpeg", "mkvtoolnix", "x264", "x265", "svtav1", "nvencc", "vceencc", "qsvencc", "qaac", "opus", "dovi_tool", "hdr10plus_tool", "mkvtools", "Video", "Audio",
    ];
    let mut own = Vec::new();
    for sub in subs.into_iter().filter(|s| real.join(s).is_dir()) {
        copy(&real.join(sub), &dir.join(sub));
        files(&dir.join(sub), &mut own);
    }
    own.sort();
    let hashes = || own.iter().map(|p| (sha256_hex(&std::fs::read(p).unwrap()), p.clone())).collect::<Vec<_>>();
    let before = hashes();
    let added = || {
        let mut all = Vec::new();
        files(&dir, &mut all);
        all.retain(|p| !own.contains(p));
        all.sort();
        all
    };
    let size = || added().iter().map(|p| p.metadata().unwrap().len()).sum::<u64>() / 1_000_000;
    let tools = Tools::at(&dir).absolute();

    let mut first = Vec::new();
    for round in ["first", "second"] {
        let started = Instant::now();
        let mut progress = |s: String, p: f32| println!("{:>7.1}s {p:.2} {s}", started.elapsed().as_secs_f32());
        let r = update(&tools, Kind::Install, &Control::new(), &mut progress).unwrap();
        println!("{round}: {:.1} s, updates {} MB\n{r:#?}", started.elapsed().as_secs_f32(), size());
        assert!(!r.tools.iter().any(|x| matches!(x.1, Outcome::Failed(_))));
        let mut all = added();
        all.retain(|p| p.file_name().is_some_and(|n| n != "state.txt"));
        if round == "first" {
            first = all;
        } else {
            // a download makes a new folder
            assert!(r.tools.iter().all(|x| x.1 == Outcome::UpToDate));
            assert_eq!(all, first);
        }
    }
    for item in list(&tools, &Control::new()) {
        println!("{item:?}");
    }
    assert_eq!(hashes(), before);
    println!("originals unchanged: {} files, in {}", before.len(), dir.display());
}

#[test]
#[ignore = "downloads x265 and qaac into the copy a real_update run left in SYNMUX_UPD_COPY"]
fn real_update_of_x265_and_qaac() {
    let dir = PathBuf::from(std::env::var_os("SYNMUX_UPD_COPY").expect("SYNMUX_UPD_COPY"));
    let tools = Tools::at(&dir).absolute();
    let originals = || [&tools.x265, &tools.qaac].map(|p| sha256_hex(&std::fs::read(p).unwrap()));
    let before = originals();
    for (tool, state, older) in [(Tool::X265, "x265", "4.2"), (Tool::Qaac, "qaac", "3.00")] {
        // as if the user's own file were older than the published one
        let path = dir.join(state).join("state.txt");
        let text = std::fs::read_to_string(&path).unwrap();
        let line = |l: &str| if l.starts_with("original_version=") { format!("original_version={older}\n") } else { format!("{l}\n") };
        std::fs::write(&path, text.lines().map(line).collect::<String>()).unwrap();
        let mut progress = |s: String, p: f32| println!("{p:.2} {s}");
        let r = update(&tools, Kind::One(tool), &Control::new(), &mut progress).unwrap();
        println!("{r:?}");
        assert!(matches!(r.tools[0].1, Outcome::Updated { .. }));
    }
    let qaac = overlay(tools.clone()).qaac;
    assert!(qaac.starts_with(dir.join("qaac")) && qaac.parent().unwrap().ends_with("bin"));
    assert!(synmux_core::tools::apple_dir(&qaac).join("CoreAudioToolbox.dll").is_file());
    for item in list(&tools, &Control::new()) {
        println!("{item:?}");
    }
    assert_eq!(originals(), before);
}
