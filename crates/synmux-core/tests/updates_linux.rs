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
fn a_build_too_new_to_use_is_told_and_not_installed() {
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
    assert_eq!(r, [(Tool::Hdr10plusTool, Outcome::TooNew)]);
    assert!(!overlay(tools.clone()).hdr10plus_tool.is_file());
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
    let r = update(&site, &tools, Kind::All);
    let of = |t: Tool| &r.iter().find(|x| x.0 == t).unwrap().1;
    assert_eq!(*of(Tool::SvtAv1), Outcome::Skipped);
    assert_eq!(*of(Tool::DoviTool), Outcome::NotInstalled);
    assert!(r.iter().all(|x| x.0.managed()) && r.len() == 13, "{r:?}");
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
        let r = update(&site, &tools, Kind::All);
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
    let r = update_with(&Real, &Tools::at(&dir), Kind::All, &Control::new(), &mut |_, _| {}).unwrap().tools;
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
    let mut wanted = vec![&t.ffmpeg, &t.mkvmerge, &t.mkvextract, &t.x264, &t.x265, &t.opusenc];
    if cpu() == Cpu::Avx2 {
        wanted.push(&t.svtav1);
    }
    for f in wanted {
        assert!(f.starts_with(&dir) && f.is_file(), "{}", f.display());
    }
}

/// With the real Wine and archive, as above: what a stopped set-up left is made again, and what is whole stays.
#[test]
#[ignore]
fn an_unfinished_wine_folder_is_made_again() {
    let root = PathBuf::from(std::env::var_os("SYNMUX_TEST_ARCHIVES").expect("SYNMUX_TEST_ARCHIVES"));
    let Some((dir, tools)) = folder("wine") else { return };
    let data = std::fs::read(root.join("nu774/qaac/v3.09/qaac_3.09.zip")).unwrap();
    let site = Site(vec![Release { repo: "nu774/qaac", tag: "v3.09".into(), file: "qaac_3.09.zip".into(), data }]);
    let wine = dir.0.join("qaac/wine");
    std::fs::create_dir_all(wine.join("drive_c")).unwrap();
    std::fs::write(wine.join(".update-timestamp"), "1\n").unwrap();
    let outside = dir.0.join("outside");
    std::fs::create_dir(&outside).unwrap();
    std::fs::write(outside.join("kept"), "").unwrap();
    std::os::unix::fs::symlink(&outside, wine.join("z:")).unwrap();
    let r = update(&site, &tools, Kind::One(Tool::Qaac));
    assert_eq!(r, [(Tool::Qaac, Outcome::Updated { version: "3.09".into() })]);
    assert!(wine.join("synmux-ready").is_file() && !wine.join("z:").exists() && outside.join("kept").is_file());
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
