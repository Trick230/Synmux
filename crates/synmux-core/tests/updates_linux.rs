// The tool updates on Linux: the site is a fake, tar and the programs are real. No network.
#![cfg(target_os = "linux")]
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

use synmux_core::convert::run::Control;
use synmux_core::tools::engine::{sha256_hex, Done, Error, Real, Steps};
use synmux_core::tools::updates::*;
use synmux_core::tools::Tools;

/// Answers curl for the releases it has; the rest runs.
struct Site(Vec<Release>);

struct Release {
    repo: &'static str,
    tag: String,
    file: String,
    data: Vec<u8>,
}

impl Release {
    fn url(&self) -> String {
        format!("https://github.com/{}/releases/download/{}/{}", self.repo, self.tag, self.file)
    }

    fn json(&self) -> String {
        let day = "2026-01-01T00:00:00Z";
        serde_json::json!([{
            "tag_name": self.tag, "draft": false, "prerelease": false, "published_at": day,
            "assets": [{ "name": self.file, "updated_at": day, "digest": format!("sha256:{}", sha256_hex(&self.data)),
                         "size": self.data.len(), "browser_download_url": self.url() }],
        }])
        .to_string()
    }
}

impl Steps for Site {
    fn run(&self, cmd: Command, name: &str, timeout: Duration, ctl: &Control) -> Result<Done, Error> {
        if cmd.get_program() != "curl" {
            return Real.run(cmd, name, timeout, ctl);
        }
        let args: Vec<String> = cmd.get_args().map(|a| a.to_string_lossy().into_owned()).collect();
        let (to, url) = (&args[args.iter().position(|a| a == "-o").unwrap() + 1], args.last().unwrap());
        let asked = |r: &&Release| url.contains(&format!("/repos/{}/releases?", r.repo));
        let data = match (self.0.iter().find(asked), self.0.iter().find(|r| r.url() == *url)) {
            (Some(r), _) => r.json().into_bytes(),
            (_, Some(r)) => r.data.clone(),
            _ => return Ok(Done { code: Some(22), stdout: String::new(), stderr: "404".into() }),
        };
        std::fs::write(to, data).unwrap();
        Ok(Done { code: Some(0), stdout: String::new(), stderr: String::new() })
    }

    fn cpu(&self) -> Cpu {
        Cpu::Avx2
    }

    fn run_input(&self, cmd: Command, input: &Path, name: &str, timeout: Duration, ctl: &Control) -> Result<Done, Error> {
        Real.run_input(cmd, input, name, timeout, ctl)
    }
}

struct Folder(PathBuf);

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// An empty tools folder but for ffmpeg; None without one.
fn folder(name: &str) -> Option<(Folder, Tools)> {
    let mut ffmpeg = Tools::find().ffmpeg;
    if !ffmpeg.is_file() {
        // the system's, which Synmux itself takes only where there is no room for its own
        let path = std::env::var_os("PATH").unwrap_or_default();
        let mut found = std::env::split_paths(&path).filter(|d| d.is_absolute()).map(|d| d.join("ffmpeg"));
        ffmpeg = found.find(|f| f.is_file()).unwrap_or(ffmpeg);
    }
    if !ffmpeg.is_file() {
        eprintln!("SKIP {name}: no ffmpeg");
        return None;
    }
    let dir = Folder(std::env::temp_dir().join(format!("synmux-updates-{}-{name}", std::process::id())));
    let _ = std::fs::remove_dir_all(&dir.0);
    std::fs::create_dir_all(dir.0.join("ffmpeg")).unwrap();
    std::os::unix::fs::symlink(ffmpeg, dir.0.join("ffmpeg/ffmpeg")).unwrap();
    let tools = Tools::at(&dir.0);
    Some((dir, tools))
}

/// A tar.gz with the script as `member`, "./name" or "name" as the real one has it.
fn archive(dir: &Path, member: &str, script: &str) -> Vec<u8> {
    use std::os::unix::fs::PermissionsExt;
    let at = dir.join("pack");
    std::fs::create_dir_all(&at).unwrap();
    std::fs::write(at.join(member), format!("#!/bin/sh\n{script}")).unwrap();
    std::fs::set_permissions(at.join(member), std::fs::Permissions::from_mode(0o755)).unwrap();
    let o = Command::new("tar").arg("-czC").arg(&at).arg(member).stdin(Stdio::null()).output().unwrap();
    assert!(o.status.success());
    std::fs::remove_dir_all(&at).unwrap();
    o.stdout
}

fn hdr10plus(dir: &Path, version: &str) -> Release {
    // "inject" keeps the data beside the clip, and "extract" gives it back
    let script = format!(
        "case $1 in\n--version) echo hdr10plus_tool {version} ;;\ninject) cp $3 $7; cp $5 kept ;;\nextract) cp kept $3 ;;\nesac\n"
    );
    Release {
        repo: "quietvoid/hdr10plus_tool",
        tag: version.into(),
        file: format!("hdr10plus_tool-{version}-x86_64-unknown-linux-musl.tar.gz"),
        data: archive(dir, "./hdr10plus_tool", &script),
    }
}

fn update(site: &Site, tools: &Tools, kind: Kind) -> Vec<(Tool, Outcome)> {
    update_with(site, tools, kind, &Control::new(), &mut |_, _| {}).unwrap().tools
}

#[test]
fn a_tool_is_installed_used_and_updated() {
    let Some((dir, tools)) = folder("install") else { return };
    let one = Kind::One(Tool::Hdr10plusTool);
    let new = |v: &str| vec![(Tool::Hdr10plusTool, Outcome::Updated { version: v.into() })];
    let mut site = Site(vec![hdr10plus(&dir.0, "1.7.2")]);
    assert_eq!(update(&site, &tools, one), new("1.7.2"));
    let used = overlay(tools.clone());
    assert!(used.hdr10plus_tool.starts_with(dir.0.join("hdr10plus_tool")) && used.hdr10plus_tool.is_file());
    let item = list_with(&site, &tools, &Control::new()).into_iter().find(|i| i.tool == Tool::Hdr10plusTool).unwrap();
    assert!((item.present, item.system) == (true, false) && item.version == "1.7.2" && item.status == Status::Current, "{item:?}");
    assert_eq!(update(&site, &tools, one), [(Tool::Hdr10plusTool, Outcome::UpToDate)]);
    // the version in use stays until it is let go of
    site.0 = vec![hdr10plus(&dir.0, "1.8.0")];
    assert_eq!(update(&site, &tools, one), new("1.8.0"));
    assert!(used.hdr10plus_tool.is_file());
    let old = used.hdr10plus_tool.clone();
    drop(used);
    clean(&tools);
    assert!(!old.exists() && overlay(tools.clone()).hdr10plus_tool.is_file());
    // what was changed on the way is refused
    site.0 = vec![hdr10plus(&dir.0, "1.9.0")];
    struct Changed(Site);
    impl Steps for Changed {
        fn run(&self, cmd: Command, name: &str, timeout: Duration, ctl: &Control) -> Result<Done, Error> {
            let to = cmd.get_args().skip_while(|a| *a != "-o").nth(1).map(PathBuf::from);
            let archive = cmd.get_program() == "curl" && cmd.get_args().last().is_some_and(|u| u.to_string_lossy().ends_with(".tar.gz"));
            let done = self.0.run(cmd, name, timeout, ctl)?;
            if archive {
                std::fs::write(to.unwrap(), "another file").unwrap();
            }
            Ok(done)
        }
    }
    let r = update_with(&Changed(site), &tools, one, &Control::new(), &mut |_, _| {}).unwrap().tools;
    assert!(matches!(&r[0].1, Outcome::Failed(m) if m.contains("does not match its sha256")), "{r:?}");
}

#[test]
fn a_click_installs_a_build_published_just_now() {
    let Some((dir, tools)) = folder("young") else { return };
    /// The releases as published just now.
    struct Young(Site);
    impl Steps for Young {
        fn run(&self, cmd: Command, name: &str, timeout: Duration, ctl: &Control) -> Result<Done, Error> {
            let to = cmd.get_args().skip_while(|a| *a != "-o").nth(1).map(PathBuf::from);
            let asked = cmd.get_program() == "curl" && cmd.get_args().last().is_some_and(|u| u.to_string_lossy().contains("/releases?"));
            let done = self.0.run(cmd, name, timeout, ctl)?;
            if asked {
                let to = to.unwrap();
                let json = std::fs::read_to_string(&to).unwrap().replace("2026-01-01", "2999-01-01");
                std::fs::write(to, json).unwrap();
            }
            Ok(done)
        }
    }
    let site = Young(Site(vec![hdr10plus(&dir.0, "1.7.2")]));
    let one = Kind::One(Tool::Hdr10plusTool);
    let r = update_with(&site, &tools, one, &Control::new(), &mut |_, _| {}).unwrap().tools;
    assert_eq!(r, [(Tool::Hdr10plusTool, Outcome::Updated { version: "1.7.2".into() })]);
    assert!(overlay(tools.clone()).hdr10plus_tool.is_file());
}

#[test]
fn a_young_appimage_without_its_hash_or_its_right_file_gives_way() {
    let Some((_dir, tools)) = folder("appimage") else { return };
    /// MKVToolNix's site: 99.0 just published, 98.0 old; no download matches its sha1.
    struct Mkv {
        hashed: Vec<&'static str>,
        downloads: std::cell::RefCell<Vec<String>>,
    }
    impl Steps for Mkv {
        fn run(&self, cmd: Command, name: &str, timeout: Duration, ctl: &Control) -> Result<Done, Error> {
            if cmd.get_program() != "curl" {
                return Real.run(cmd, name, timeout, ctl);
            }
            let to = PathBuf::from(cmd.get_args().skip_while(|a| *a != "-o").nth(1).unwrap());
            let url = cmd.get_args().last().unwrap().to_string_lossy().into_owned();
            let done = |code| Ok(Done { code: Some(code), stdout: String::new(), stderr: String::new() });
            let text = if url.ends_with("/appimage/") {
                [("99.0", "2999-01-01"), ("98.0", "2020-01-01")]
                    .map(|(v, day)| format!("<tr><td><a href=\"./MKVToolNix_GUI-{v}-x86_64.AppImage\">x</a></td><td><time datetime=\"{day}T00:00:00Z\">"))
                    .concat()
            } else if url.ends_with(".zsync") {
                if !self.hashed.iter().any(|v| url.contains(&format!("-{v}-"))) {
                    return done(22);
                }
                format!("SHA-1: {}\n\n", "0".repeat(40))
            } else {
                self.downloads.borrow_mut().push(url);
                "other".into()
            };
            std::fs::write(to, text).unwrap();
            done(0)
        }
        fn cpu(&self) -> Cpu {
            Cpu::Avx2
        }
    }
    let of = |hashed: &[&'static str]| {
        let site = Mkv { hashed: hashed.to_vec(), downloads: Default::default() };
        let r = update_with(&site, &tools, Kind::One(Tool::Mkvtoolnix), &Control::new(), &mut |_, _| {}).unwrap().tools;
        let asked = site.downloads.borrow().iter().map(|u| u.split('-').nth(1).unwrap().to_string()).collect::<Vec<_>>();
        (r[0].1.clone(), asked)
    };
    let (outcome, asked) = of(&["98.0"]);
    assert!(matches!(&outcome, Outcome::Failed(m) if m.contains("sha1")), "{outcome:?}");
    assert_eq!(asked, ["98.0"]);
    assert_eq!(of(&["99.0", "98.0"]).1, ["99.0", "98.0"]);
    // an aged one without its hash is an error
    let (outcome, asked) = of(&[]);
    assert!(matches!(&outcome, Outcome::Failed(m) if m.contains("Download")), "{outcome:?}");
    assert!(asked.is_empty());
}

#[test]
fn a_build_for_a_newer_linux_says_so_and_is_not_tried_again_by_itself() {
    let Some((dir, tools)) = folder("glibc") else { return };
    let script = "echo \"$0: /lib/libm.so.6: version \\`GLIBC_9.99' not found (required by $0)\" >&2\nexit 1\n";
    let site = Site(vec![Release {
        repo: "Trick230/synmux-tools",
        tag: "svtav1-4.3.1".into(),
        file: "svtav1-4.3.1-linux-x64.tar.xz".into(),
        data: archive(&dir.0, "SvtAv1EncApp", script), // tar looks at what it is, not at its name
    }]);
    let r = update(&site, &tools, Kind::One(Tool::SvtAv1));
    assert!(matches!(&r[0].1, Outcome::Failed(m) if m.ends_with("it needs a newer Linux than this one (glibc 9.99)")), "{r:?}");
    let mut other = hdr10plus(&dir.0, "1.7.2");
    let script = "echo \"$0: error while loading shared libraries: libva.so.2: cannot open shared object file\" >&2\nexit 127\n";
    other.data = archive(&dir.0, "./hdr10plus_tool", script);
    let r = update(&Site(vec![other]), &tools, Kind::One(Tool::Hdr10plusTool));
    assert!(matches!(&r[0].1, Outcome::Failed(m) if m.ends_with("it needs libva.so.2, which this system does not have")), "{r:?}");
    let r = update(&site, &tools, Kind::Install);
    let of = |t: Tool| &r.iter().find(|x| x.0 == t).unwrap().1;
    assert_eq!(*of(Tool::SvtAv1), Outcome::Skipped);
    assert!(matches!(of(Tool::DoviTool), Outcome::Failed(_)), "{r:?}");
    assert!(r.iter().all(|x| x.0.managed()) && r.len() == 13, "{r:?}");
}

#[test]
fn install_tools_asks_for_the_encoder_of_each_card_there_is_and_for_the_hdr_tools() {
    struct Cards(Site, bool, bool);
    impl Steps for Cards {
        fn run(&self, cmd: Command, name: &str, timeout: Duration, ctl: &Control) -> Result<Done, Error> {
            self.0.run(cmd, name, timeout, ctl)
        }
        fn cpu(&self) -> Cpu {
            Cpu::Avx2
        }
        fn nvenc(&self) -> bool {
            false
        }
        fn graphics(&self, tool: Tool) -> bool {
            match tool {
                Tool::Vceencc => self.1,
                Tool::Qsvencc => self.2,
                _ => false,
            }
        }
    }
    let Some((_dir, tools)) = folder("cards") else { return };
    for (amd, intel) in [(true, false), (false, true), (true, true), (false, false)] {
        // nothing is there to answer: what is asked of GitHub fails, and the rest still has its turn
        let site = Cards(Site(Vec::new()), amd, intel);
        let r = update_with(&site, &tools, Kind::Install, &Control::new(), &mut |_, _| {}).unwrap().tools;
        let asked = |t: Tool| matches!(r.iter().find(|x| x.0 == t).unwrap().1, Outcome::Failed(_));
        assert_eq!((asked(Tool::Vceencc), asked(Tool::Qsvencc)), (amd, intel), "{r:?}");
        assert!(asked(Tool::DoviTool) && asked(Tool::Hdr10plusTool), "{r:?}");
    }
}

#[test]
fn update_all_tries_a_missing_required_tool_again() {
    let Some((dir, tools)) = folder("retry") else { return };
    std::fs::remove_file(&tools.ffmpeg).unwrap();
    let site = Site(vec![Release {
        repo: "FFmpeg-Builds/FFmpeg-Builds",
        tag: "autobuild".into(),
        file: "ffmpeg-N-100-gabc-linux64-gpl.tar.xz".into(),
        data: b"not an archive".to_vec(),
    }]);
    for _ in 0..2 {
        let r = update(&site, &tools, Kind::Install);
        let of = &r.iter().find(|x| x.0 == Tool::Ffmpeg).unwrap().1;
        assert!(matches!(of, Outcome::Failed(m) if m.contains("unpacking")), "{r:?}");
    }
    assert!(!std::fs::read_to_string(dir.0.join("ffmpeg/state.txt")).unwrap().contains("skip=\n"));
}

#[test]
fn the_systems_own_tools_are_listed_and_not_updated() {
    let Some((dir, tools)) = folder("system") else { return };
    // also where Synmux cannot write: "tmp" is a file
    let bin = dir.0.join("bin");
    std::fs::create_dir(&bin).unwrap();
    std::fs::write(dir.0.join("tmp"), "").unwrap();
    std::fs::write(bin.join("x264"), "#!/bin/sh\necho x264 0.165.3222 abc\n").unwrap();
    std::fs::set_permissions(bin.join("x264"), std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
    let path = std::env::var_os("PATH").unwrap_or_default();
    std::env::set_var("PATH", std::env::join_paths(std::iter::once(bin).chain(std::env::split_paths(&path))).unwrap());
    /// A disk with this much free space.
    struct Space(Site, u64);
    impl Steps for Space {
        fn run(&self, cmd: Command, name: &str, timeout: Duration, ctl: &Control) -> Result<Done, Error> {
            self.0.run(cmd, name, timeout, ctl)
        }

        fn free_space(&self, _: &Path) -> Option<u64> {
            Some(self.1)
        }
    }
    // with room for Synmux's own they are not looked at
    let items = list_with(&Space(Site(Vec::new()), u64::MAX), &tools, &Control::new());
    let x264 = items.iter().find(|i| i.tool == Tool::X264).unwrap();
    assert!(!x264.present && !x264.system, "{x264:?}");
    let items = list_with(&Space(Site(Vec::new()), 0), &tools, &Control::new());
    assert!(!items.iter().any(|i| i.tool == Tool::Bestsource));
    let x264 = items.iter().find(|i| i.tool == Tool::X264).unwrap();
    assert!(x264.present && x264.system && x264.version == "0.165.3222", "{x264:?}");
    let e = update_with(&Site(Vec::new()), &tools, Kind::One(Tool::Bestsource), &Control::new(), &mut |_, _| {});
    assert!(matches!(&e, Err(Error::Failed(m)) if m == "BestSource comes with the filter engine"), "{e:?}");
}

/// The archives of the real releases, in the folder $SYNMUX_TEST_ARCHIVES as <owner>/<repo>/<tag>/<file>. Those of
/// synmux-tools share a repository: their tags start with the tool's name.
#[test]
#[ignore]
fn the_real_archives_install() {
    let root = PathBuf::from(std::env::var_os("SYNMUX_TEST_ARCHIVES").expect("SYNMUX_TEST_ARCHIVES"));
    let Some((_dir, tools)) = folder("real") else { return };
    let repos = [
        (Tool::Ffmpeg, "FFmpeg-Builds/FFmpeg-Builds"),
        (Tool::X264, "Trick230/synmux-tools"),
        (Tool::X265, "Trick230/synmux-tools"),
        (Tool::SvtAv1, "Trick230/synmux-tools"),
        (Tool::Opus, "Trick230/synmux-tools"),
        (Tool::Nvencc, "rigaya/NVEnc"),
        (Tool::Vceencc, "rigaya/VCEEnc"),
        (Tool::Qsvencc, "rigaya/QSVEnc"),
        (Tool::DoviTool, "quietvoid/dovi_tool"),
        (Tool::Hdr10plusTool, "quietvoid/hdr10plus_tool"),
        (Tool::Qaac, "nu774/qaac"),
        (Tool::Avisynth, "Trick230/synmux-tools"),
    ];
    let name = |p: &Path| p.file_name().unwrap().to_string_lossy().into_owned();
    for (tool, repo) in repos {
        let start = match tool {
            Tool::X264 => "x264-",
            Tool::X265 => "x265-",
            Tool::SvtAv1 => "svtav1-",
            Tool::Opus => "opusenc-",
            Tool::Avisynth => "avisynth-",
            _ => "",
        };
        let tags = std::fs::read_dir(root.join(repo)).into_iter().flatten().map(|e| e.unwrap().path());
        let Some(tag) = tags.into_iter().find(|t| name(t).starts_with(start)) else { continue };
        let file = std::fs::read_dir(&tag).unwrap().next().unwrap().unwrap().path();
        let site = Site(vec![Release { repo, tag: name(&tag), file: name(&file), data: std::fs::read(&file).unwrap() }]);
        eprintln!("{:?}", update(&site, &tools, Kind::One(tool)));
    }
    for i in list_with(&Site(Vec::new()), &tools, &Control::new()) {
        eprintln!("{i:?}");
    }
}

/// From mkvtoolnix.download itself.
#[test]
#[ignore]
fn mkvtoolnix_installs_from_its_site() {
    let Some((_dir, tools)) = folder("mkv") else { return };
    let r = update_with(&Real, &tools, Kind::One(Tool::Mkvtoolnix), &Control::new(), &mut |_, _| {}).unwrap().tools;
    assert!(matches!(&r[0].1, Outcome::Updated { .. }), "{r:?}");
    eprintln!("{r:?} {}", overlay(tools).mkvmerge.display());
}

/// From their own sites into the folder $SYNMUX_TEST_TOOLS, which the package tests then use.
#[test]
#[ignore]
fn ffmpeg_and_mkvtoolnix_install() {
    let dir = PathBuf::from(std::env::var_os("SYNMUX_TEST_TOOLS").expect("SYNMUX_TEST_TOOLS"));
    for tool in [Tool::Ffmpeg, Tool::Mkvtoolnix] {
        let r = update_with(&Real, &Tools::at(&dir), Kind::One(tool), &Control::new(), &mut |_, _| {}).unwrap().tools;
        assert!(matches!(&r[0].1, Outcome::Updated { .. }), "{r:?}");
    }
}

/// Every tool "Update all" brings, from their own sites into $SYNMUX_TEST_INSTALL, an empty folder.
#[test]
#[ignore]
fn a_new_folder_gets_the_tools() {
    let dir = PathBuf::from(std::env::var_os("SYNMUX_TEST_INSTALL").expect("SYNMUX_TEST_INSTALL"));
    std::fs::create_dir_all(&dir).unwrap();
    assert!(std::fs::read_dir(&dir).unwrap().next().is_none(), "{} is not empty", dir.display());
    let began = std::time::Instant::now();
    let r = update_with(&Real, &Tools::at(&dir), Kind::Install, &Control::new(), &mut |_, _| {}).unwrap().tools;
    let took = began.elapsed();
    for (tool, outcome) in &r {
        eprintln!("{tool:?}: {outcome:?}");
    }
    fn size(dir: &Path) -> u64 {
        let entries = std::fs::read_dir(dir).unwrap().map(|e| e.unwrap());
        entries.map(|e| if e.file_type().unwrap().is_dir() { size(&e.path()) } else { e.metadata().unwrap().len() }).sum()
    }
    eprintln!("{} bytes in {took:?}", size(&dir));
    let t = overlay(Tools::at(&dir));
    let mut wanted = vec![&t.ffmpeg, &t.mkvmerge, &t.mkvextract, &t.x264, &t.x265, &t.opusenc, &t.dovi_tool, &t.hdr10plus_tool];
    if cpu() == Cpu::Avx2 {
        wanted.push(&t.svtav1);
    }
    for f in wanted {
        assert!(f.starts_with(&dir) && f.is_file(), "{}", f.display());
    }
}

/// What the fake wineboot does.
const BOOT: &str = "mkdir -p \"$WINEPREFIX/drive_c\"";

/// A fake wine: qaac in it says the version that its exe holds and, asked for a check, that it has no Apple files.
fn wine_script(boot: &str) -> String {
    format!(
        "#!/bin/sh\nmkdir -p \"$WINEPREFIX\"\nif [ $1 = wineboot ]; then {boot}; exit; fi\n\
         case $2 in --check) echo 'ERROR: CoreAudioToolbox.dll' >&2; exit 2 ;; *) echo qaac $(cat $1) ;; esac\n"
    )
}

fn program(file: &Path, script: &str) {
    use std::os::unix::fs::PermissionsExt;
    std::fs::write(file, script).unwrap();
    std::fs::set_permissions(file, std::fs::Permissions::from_mode(0o755)).unwrap();
}

/// A tar.xz laid out like the Wine build, with scripts for wine and wineserver.
fn wine_archive(dir: &Path, programs: &[&str], boot: &str) -> Vec<u8> {
    let (at, top) = (dir.join("pack"), "wine-11.23-amd64-wow64");
    for d in ["bin", "lib/wine/i386-windows", "include", "share/man"] {
        std::fs::create_dir_all(at.join(top).join(d)).unwrap();
    }
    for name in programs {
        let script = if *name == "wine" { wine_script(boot) } else { "#!/bin/sh\n".into() };
        program(&at.join(top).join("bin").join(name), &script);
    }
    let o = Command::new("tar").arg("-cJC").arg(&at).arg(top).stdin(Stdio::null()).output().unwrap();
    assert!(o.status.success());
    std::fs::remove_dir_all(&at).unwrap();
    o.stdout
}

fn qaac(version: &str) -> Release {
    use std::io::Write;
    let mut w = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
    let stored = zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
    w.start_file(format!("qaac_{version}/x64/qaac64.exe"), stored).unwrap();
    w.write_all(version.as_bytes()).unwrap();
    let data = w.finish().unwrap().into_inner();
    Release { repo: "nu774/qaac", tag: format!("v{version}"), file: format!("qaac_{version}.zip"), data }
}

/// The site with a Wine of this sha256; it counts the downloads of it.
struct Winery {
    site: Site,
    sha256: String,
    downloads: std::cell::Cell<u32>,
}

impl Winery {
    fn new(version: &str, wine: Vec<u8>) -> Winery {
        let sha256 = sha256_hex(&wine);
        let file = "wine-11.23-amd64-wow64.tar.xz".to_string();
        let wine = Release { repo: "Kron4ek/Wine-Builds", tag: "11.23".into(), file, data: wine };
        Winery { site: Site(vec![qaac(version), wine]), sha256, downloads: Default::default() }
    }
}

impl Steps for Winery {
    fn run(&self, cmd: Command, name: &str, timeout: Duration, ctl: &Control) -> Result<Done, Error> {
        if cmd.get_program() == "curl" && cmd.get_args().last().is_some_and(|u| u.to_string_lossy().contains("Kron4ek")) {
            self.downloads.set(self.downloads.get() + 1);
        }
        self.site.run(cmd, name, timeout, ctl)
    }

    fn cpu(&self) -> Cpu {
        Cpu::Avx2
    }

    fn wine_sha256(&self) -> String {
        self.sha256.clone()
    }
}

/// What is in qaac's folder besides the state.
fn folders(dir: &Path) -> Vec<String> {
    let entries = std::fs::read_dir(dir.join("qaac")).into_iter().flatten().flatten();
    let mut names: Vec<_> = entries.filter(|e| e.path().is_dir()).map(|e| e.file_name().to_string_lossy().into_owned()).collect();
    names.sort();
    names
}

#[test]
fn qaac_gets_a_wine_of_its_own() {
    let path = std::env::var_os("PATH").unwrap_or_default();
    if std::env::split_paths(&path).any(|d| d.join("wine").is_file()) {
        eprintln!("SKIP: the system's Wine would stand in");
        return;
    }
    let Some((dir, tools)) = folder("own-wine") else { return };
    let one = Kind::One(Tool::Qaac);
    let run = |steps: &Winery, kind| update_with(steps, &tools, kind, &Control::new(), &mut |_, _| {});
    let of = |steps: &Winery, kind| run(steps, kind).unwrap().tools.into_iter().find(|x| x.0 == Tool::Qaac).unwrap().1;
    let item = |steps: &Winery| list_with(steps, &tools, &Control::new()).into_iter().find(|i| i.tool == Tool::Qaac).unwrap();
    let whole = wine_archive(&dir.0, &["wine", "wineserver"], BOOT);
    let mut wrong = Winery::new("3.09", whole.clone());
    wrong.sha256 = "0".repeat(64);
    let r = of(&wrong, one);
    assert!(matches!(&r, Outcome::Failed(m) if m.contains("does not match its sha256")), "{r:?}");
    let r = of(&Winery::new("3.09", wine_archive(&dir.0, &["wineserver"], BOOT)), one);
    assert!(matches!(&r, Outcome::Failed(m) if m.contains("no bin/wine")), "{r:?}");
    // cancelled while wineboot runs
    let booting = dir.0.join("booting");
    let boot = format!("{BOOT}; : > '{}'; exec sleep 30", booting.display());
    let stopped = Winery::new("3.09", wine_archive(&dir.0, &["wine", "wineserver"], &boot));
    let control = Control::new();
    std::thread::scope(|s| {
        s.spawn(|| {
            for _ in 0..2000 {
                if booting.exists() {
                    break;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            control.cancel();
        });
        let r = update_with(&stopped, &tools, one, &control, &mut |_, _| {});
        assert!(matches!(r, Err(Error::Cancelled)));
    });
    assert!(booting.exists());
    assert!(folders(&dir.0).is_empty(), "{:?}", folders(&dir.0));

    // neither button for all of them installs it
    let site = Winery::new("3.09", whole.clone());
    for kind in [Kind::All, Kind::Install] {
        assert_eq!(of(&site, kind), Outcome::NotInstalled);
    }
    assert_eq!(site.downloads.get(), 0);
    assert_eq!(of(&site, one), Outcome::Updated { version: "3.09".into() });
    let wine = dir.0.join("qaac/wine-11.23");
    assert!(wine.join("prefix/drive_c").is_dir() && !wine.join("lib/wine/i386-windows").exists());
    assert!(!wine.join("include").exists() && !wine.join("share/man").exists());
    let used = overlay(tools.clone());
    assert_eq!(synmux_core::tools::command(&used.qaac).get_program(), wine.join("bin/wine"));
    let found = item(&site);
    assert!(found.needs_files && !found.needs_wine && found.version == "3.09", "{found:?}");
    assert_eq!((of(&site, one), site.downloads.get()), (Outcome::UpToDate, 1));
    for (version, kind) in [("3.10", Kind::All), ("3.11", Kind::Install)] {
        assert_eq!(of(&Winery::new(version, whole.clone()), kind), Outcome::Updated { version: version.into() });
    }
    // without it: said, and a click brings it back with nothing newer
    std::fs::remove_dir_all(&wine).unwrap();
    // the daily check, due and with a newer qaac, fetches none
    let state = dir.0.join("qaac/state.txt");
    let text = std::fs::read_to_string(&state).unwrap();
    let current = text.lines().find_map(|l| l.strip_prefix("current=")).unwrap();
    let old = "20260101-000000";
    std::fs::rename(dir.0.join("qaac").join(current), dir.0.join("qaac").join(old)).unwrap();
    let lines = text.lines().map(|l| match l.split_once('=') {
        Some(("current", _)) => format!("current={old}\n"),
        Some(("checked", _)) => "checked=0\n".into(),
        _ => format!("{l}\n"),
    });
    std::fs::write(&state, lines.collect::<String>()).unwrap();
    let newer = Winery::new("3.12", whole.clone());
    let r = of(&newer, Kind::Check);
    assert!(matches!(&r, Outcome::Failed(m) if m.contains("Wine")), "{r:?}");
    assert_eq!(newer.downloads.get(), 0);
    let site = Winery::new("3.11", whole.clone());
    assert!(item(&site).needs_wine);
    assert_eq!((of(&site, one), site.downloads.get()), (Outcome::UpToDate, 1));
    assert!(wine.join("bin/wine").is_file() && !item(&site).needs_wine);

    // one that lost bin/wine is made again
    std::fs::remove_file(wine.join("bin/wine")).unwrap();
    std::fs::write(wine.join("stray"), "").unwrap();
    let before = folders(&dir.0);
    let site = Winery::new("3.11", whole.clone());
    assert_eq!((of(&site, one), site.downloads.get()), (Outcome::UpToDate, 1));
    assert!(wine.join("bin/wine").is_file() && !wine.join("stray").exists());
    assert_eq!(folders(&dir.0), before);

    // a link of that name is left alone, and said before any download
    std::fs::remove_dir_all(&wine).unwrap();
    let outside = dir.0.join("outside");
    std::fs::create_dir(&outside).unwrap();
    std::os::unix::fs::symlink(&outside, &wine).unwrap();
    let site = Winery::new("3.11", whole);
    let r = of(&site, one);
    assert!(matches!(&r, Outcome::Failed(m) if m.contains("wine-11.23 is not a folder")), "{r:?}");
    assert!(site.downloads.get() == 0 && wine.is_symlink() && outside.is_dir());
}

/// Runs itself again with a fake system's Wine first in the PATH, which the other tests share and keep.
#[test]
fn the_systems_wine_stands_in() {
    const BIN: &str = "SYNMUX_TEST_SYSTEM_WINE";
    let Some((dir, tools)) = folder("system-wine") else { return };
    if std::env::var_os(BIN).is_none() {
        let bin = dir.0.join("bin");
        std::fs::create_dir(&bin).unwrap();
        program(&bin.join("wine"), &wine_script(BOOT));
        let path = std::env::var_os("PATH").unwrap_or_default();
        let path = std::env::join_paths(std::iter::once(bin.clone()).chain(std::env::split_paths(&path))).unwrap();
        let mut c = Command::new(std::env::current_exe().unwrap());
        c.args(["--exact", "the_systems_wine_stands_in", "--nocapture"]).env("PATH", path).env(BIN, bin);
        let o = c.output().unwrap();
        let said = String::from_utf8_lossy(&o.stdout);
        assert!(o.status.success() && said.contains("1 passed"), "{said}{}", String::from_utf8_lossy(&o.stderr));
        return;
    }
    let one = Kind::One(Tool::Qaac);
    let of = |steps: &Winery| update_with(steps, &tools, one, &Control::new(), &mut |_, _| {}).unwrap().tools;
    let whole = wine_archive(&dir.0, &["wine", "wineserver"], BOOT);
    // our Wine cannot be set up
    let mut wrong = Winery::new("3.09", whole.clone());
    wrong.sha256 = "0".repeat(64);
    assert_eq!(of(&wrong), [(Tool::Qaac, Outcome::Updated { version: "3.09".into() })]);
    assert_eq!(wrong.downloads.get(), 1);
    assert!(dir.0.join("qaac/wine/synmux-ready").is_file() && !dir.0.join("qaac/wine-11.23").exists());
    // installed, it can do with that one
    let site = Winery::new("3.09", whole);
    assert_eq!(of(&site), [(Tool::Qaac, Outcome::UpToDate)]);
    assert_eq!(site.downloads.get(), 0);
}

#[test]
fn update_all_leaves_a_missing_tool_alone() {
    let Some((_dir, tools)) = folder("all") else { return };
    // nothing is there to answer: what is asked of GitHub fails
    for (kind, asked) in [(Kind::All, false), (Kind::Install, true)] {
        let r = update(&Site(Vec::new()), &tools, kind);
        let of = |t: Tool| &r.iter().find(|x| x.0 == t).unwrap().1;
        assert_eq!(matches!(of(Tool::X264), Outcome::Failed(_)), asked, "{r:?}");
        assert_eq!(*of(Tool::Qaac), Outcome::NotInstalled);
    }
}

/// The real releases of qaac and Wine from $SYNMUX_TEST_ARCHIVES, laid out as above, into $SYNMUX_TEST_INSTALL, an
/// empty folder. The PATH is to hold curl, tar and xz, and neither wine nor unzip.
#[test]
#[ignore]
fn a_new_folder_gets_qaac_with_its_wine() {
    let var = |n: &str| PathBuf::from(std::env::var_os(n).expect(n));
    let (root, dir) = (var("SYNMUX_TEST_ARCHIVES"), var("SYNMUX_TEST_INSTALL"));
    let path = std::env::var_os("PATH").unwrap_or_default();
    assert!(!std::env::split_paths(&path).any(|d| d.join("wine").exists() || d.join("unzip").exists()));
    std::fs::create_dir_all(dir.join("ffmpeg")).unwrap();
    assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1, "{} is not empty", dir.display());
    std::os::unix::fs::symlink("/usr/bin/ffmpeg", dir.join("ffmpeg/ffmpeg")).unwrap();
    let release = |repo: &'static str, tag: &str, file: &str| {
        let data = std::fs::read(root.join(repo).join(tag).join(file)).unwrap();
        Release { repo, tag: tag.into(), file: file.into(), data }
    };
    let site = Site(vec![
        release("nu774/qaac", "v3.09", "qaac_3.09.zip"),
        release("Kron4ek/Wine-Builds", "11.23", "wine-11.23-amd64-wow64.tar.xz"),
    ]);
    let tools = Tools::at(&dir);
    fn size(dir: &Path) -> u64 {
        let entries = std::fs::read_dir(dir).into_iter().flatten().map(|e| e.unwrap());
        entries.map(|e| if e.file_type().unwrap().is_dir() { size(&e.path()) } else { e.metadata().unwrap().len() }).sum()
    }
    let one = Kind::One(Tool::Qaac);
    let began = std::time::Instant::now();
    assert_eq!(update(&site, &tools, one), [(Tool::Qaac, Outcome::Updated { version: "3.09".into() })]);
    eprintln!("installed in {:?}", began.elapsed());
    let wine = dir.join("qaac/wine-11.23");
    eprintln!("wine {} bytes, its prefix {} of them; qaac's folder {} bytes", size(&wine), size(&wine.join("prefix")), size(&dir.join("qaac")));
    // the folder was made under another name: it has to work under this one
    let mut c = synmux_core::tools::command(&overlay(tools.clone()).qaac);
    assert_eq!(c.get_program(), wine.join("bin/wine"));
    let o = c.arg("--check").output().unwrap();
    let said = String::from_utf8_lossy(&o.stderr);
    eprintln!("--check: {:?}\n{said}", o.status.code());
    let errors: Vec<_> = said.lines().filter(|l| l.starts_with("ERROR:")).collect();
    assert!(o.status.code() == Some(2) && errors.len() == 1 && errors[0].contains("CoreAudioToolbox.dll"));
    let item = list_with(&site, &tools, &Control::new()).into_iter().find(|i| i.tool == Tool::Qaac).unwrap();
    assert!(item.needs_files && !item.needs_wine && item.version == "3.09", "{item:?}");
    let before = folders(&dir);
    eprintln!("{before:?}");
    assert_eq!(before.len(), 3, "the version, QTfiles64 and Wine");
    /// Fails at any download of an archive.
    struct Once(Site);
    impl Steps for Once {
        fn run(&self, cmd: Command, name: &str, timeout: Duration, ctl: &Control) -> Result<Done, Error> {
            let url = cmd.get_args().last().unwrap_or_default().to_string_lossy().into_owned();
            assert!(cmd.get_program() != "curl" || !url.contains("/releases/download/"), "{url}");
            self.0.run(cmd, name, timeout, ctl)
        }
    }
    let began = std::time::Instant::now();
    let r = update_with(&Once(site), &tools, one, &Control::new(), &mut |_, _| {}).unwrap().tools;
    assert_eq!(r, [(Tool::Qaac, Outcome::UpToDate)]);
    eprintln!("again in {:?}", began.elapsed());
    assert_eq!(folders(&dir), before);
}

/// With the real Wine and archives, as above: what a stopped set-up left is removed, without following its links, and
/// Wine is made whole.
#[test]
#[ignore]
fn an_unfinished_wine_folder_is_made_again() {
    let root = PathBuf::from(std::env::var_os("SYNMUX_TEST_ARCHIVES").expect("SYNMUX_TEST_ARCHIVES"));
    let Some((dir, tools)) = folder("wine") else { return };
    let release = |repo: &'static str, tag: &str, file: &str| {
        let data = std::fs::read(root.join(repo).join(tag).join(file)).unwrap();
        Release { repo, tag: tag.into(), file: file.into(), data }
    };
    let site = Site(vec![
        release("nu774/qaac", "v3.09", "qaac_3.09.zip"),
        release("Kron4ek/Wine-Builds", "11.23", "wine-11.23-amd64-wow64.tar.xz"),
    ]);
    let aside = dir.0.join("qaac/20260101-000000");
    let prefix = aside.join("tmp/wine/prefix");
    std::fs::create_dir_all(prefix.join("drive_c")).unwrap();
    std::fs::write(aside.join("synmux-tool.txt"), "").unwrap();
    let outside = dir.0.join("outside");
    std::fs::create_dir(&outside).unwrap();
    std::fs::write(outside.join("kept"), "").unwrap();
    std::os::unix::fs::symlink(&outside, prefix.join("z:")).unwrap();
    let r = update(&site, &tools, Kind::One(Tool::Qaac));
    assert_eq!(r, [(Tool::Qaac, Outcome::Updated { version: "3.09".into() })]);
    let wine = dir.0.join("qaac/wine-11.23");
    assert!(wine.join("prefix/drive_c").is_dir() && !aside.exists() && outside.join("kept").is_file());
}

/// The real iTunes installer in $SYNMUX_TEST_ITUNES gives a real qaac what it needs.
#[test]
#[ignore]
fn an_itunes_installer_gives_qaac_its_files() {
    let var = |n: &str| PathBuf::from(std::env::var_os(n).expect(n));
    let Some((dir, tools)) = folder("itunes") else { return };
    let data = std::fs::read(var("SYNMUX_TEST_ARCHIVES").join("nu774/qaac/v3.09/qaac_3.09.zip")).unwrap();
    let site = Site(vec![Release { repo: "nu774/qaac", tag: "v3.09".into(), file: "qaac_3.09.zip".into(), data }]);
    assert!(matches!(update(&site, &tools, Kind::One(Tool::Qaac))[0].1, Outcome::Updated { .. }));
    let needs = || list_with(&site, &tools, &Control::new()).into_iter().find(|i| i.tool == Tool::Qaac).unwrap().needs_files;
    assert!(needs());
    let mut said = Vec::new();
    let mut take = |from: &Path, ctl: &Control| apple_files(&tools, from, ctl, &mut |s, f| said.push((s, f)));
    let e = take(&dir.0.join("ffmpeg/ffmpeg"), &Control::new()).unwrap_err().to_string();
    assert!(e.contains("not the 64-bit iTunes installer"), "{e}");
    let stopped = Control::new();
    stopped.cancel();
    assert!(matches!(take(&var("SYNMUX_TEST_ITUNES"), &stopped), Err(Error::Cancelled)));
    let files = dir.0.join("qaac/QTfiles64");
    let count = || std::fs::read_dir(&files).unwrap().count();
    assert_eq!(count(), 0);
    let began = std::time::Instant::now();
    take(&var("SYNMUX_TEST_ITUNES"), &Control::new()).unwrap();
    eprintln!("{:?}", began.elapsed());
    assert!(!needs() && count() == 8 && !dir.0.join("tmp/itunes.msi").exists() && !dir.0.join("qaac/QTfiles64.new").exists());
    assert!(said.windows(2).all(|w| w[0].1 <= w[1].1 || w[1].1 == 0.05), "{said:?}");
}
