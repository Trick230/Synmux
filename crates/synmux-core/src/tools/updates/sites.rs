// What the sites offer: versions, dates and candidates.
use super::*;

const ASSET_MAX: u64 = 1_000_000_000;

// ---------- versions and dates ----------

pub(super) fn number(version: &str) -> Option<Vec<u64>> {
    version.split(['.', '+']).map(|p| p.parse().ok()).collect()
}

/// The version that follows `prefix` somewhere in `text`.
pub(super) fn version_in(text: &str, prefix: &str) -> Option<String> {
    text.match_indices(prefix).find_map(|(i, _)| {
        let rest = &text[i + prefix.len()..];
        let end = rest.find(|c: char| !(c.is_ascii_digit() || c == '.' || c == '+')).unwrap_or(rest.len());
        let v = rest[..end].trim_end_matches(['.', '+']);
        v.starts_with(|c: char| c.is_ascii_digit()).then(|| v.to_string())
    })
}

/// Unix time of a UTC date (Howard Hinnant's algorithm).
fn unix(y: u64, m: u64, d: u64, h: u64, min: u64, s: u64) -> Option<u64> {
    if !(1970..=9999).contains(&y) || !(1..=12).contains(&m) || !(1..=31).contains(&d) || h > 23 || min > 59 || s > 60 {
        return None;
    }
    let y = y - u64::from(m <= 2);
    let yoe = y % 400;
    let doy = (153 * ((m + 9) % 12) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    Some((y / 400 * 146_097 + doe - 719_468) * DAY + h * 3600 + min * 60 + s)
}

/// "2026-11-22T16:03:45Z"
fn date(s: &str) -> Option<u64> {
    let n = |a: usize, b: usize| s.get(a..b)?.parse::<u64>().ok();
    unix(n(0, 4)?, n(5, 7)?, n(8, 10)?, n(11, 13)?, n(14, 16)?, n(17, 19)?)
}

/// The time of an install, from its id.
pub(super) fn from_id(id: &str) -> Option<u64> {
    let n = |a: usize, b: usize| id.get(a..b)?.parse::<u64>().ok();
    unix(n(0, 4)?, n(4, 6)?, n(6, 8)?, n(9, 11)?, n(11, 13)?, n(13, 15)?)
}

pub(super) fn old_enough(time: Option<u64>, now: u64) -> bool {
    time.is_some_and(|t| t + AGE <= now)
}

// ---------- what the sites say ----------

#[derive(Debug)]
pub(super) struct Candidate {
    pub(super) version: String,
    pub(super) number: Vec<u64>,
    /// The archive's published hash. MKVToolNix's Linux build: "sha1 <hash>", the only one published.
    pub(super) sha256: String,
    pub(super) url: String,
    pub(super) max: u64,
}

/// A tag or a file name that can go into a URL and be compared.
fn plain(s: &str) -> bool {
    !s.is_empty() && !s.contains("..") && s.chars().all(|c| c.is_ascii_alphanumeric() || "._+-".contains(c))
}

fn digits(s: &str) -> bool {
    !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit())
}

/// The version part of an asset's name, if it is the one wanted; "" where the tag tells the version.
#[cfg(target_os = "macos")]
fn asset(tool: Tool, _: Cpu, name: &str) -> Option<&str> {
    let start = match tool {
        Tool::DoviTool => "dovi_tool-",
        Tool::Hdr10plusTool => "hdr10plus_tool-",
        Tool::SvtAv1 => return (name == "macOS_arm64_armv8.5-a+simd+crypto+apple-m3.tar.xz").then_some(""),
        _ => {
            let version = name.strip_prefix(tool.built()?)?.strip_prefix('-')?.strip_suffix("-macos-arm64.tar.xz");
            return version.filter(|v| number(v).is_some());
        }
    };
    name.strip_prefix(start)?.strip_suffix("-universal-macOS.zip").filter(|v| number(v).is_some()).map(|_| "")
}

/// The version part of an asset's name, if it is the one wanted; "" where the tag tells the version.
#[cfg(target_os = "linux")]
fn asset(tool: Tool, _: Cpu, name: &str) -> Option<&str> {
    let between = |start: &str, end: &str| name.strip_prefix(start)?.strip_suffix(end);
    let dotted = |v: &&str| number(v).is_some();
    match tool {
        Tool::Ffmpeg => {
            let (n, hash) = between("ffmpeg-N-", "-linux64-gpl.tar.xz")?.split_once("-g")?;
            (digits(n) && !hash.is_empty() && hash.bytes().all(|b| b.is_ascii_hexdigit())).then_some(n)
        }
        Tool::Nvencc => between("nvencc_", "_amd64.deb").filter(dotted).map(|_| ""),
        Tool::Vceencc => between("vceencc_", "_amd64.deb").filter(dotted).map(|_| ""),
        Tool::Qsvencc => between("qsvencc_", "_amd64.deb").filter(dotted).map(|_| ""),
        Tool::DoviTool => between("dovi_tool-", "-x86_64-unknown-linux-musl.tar.gz").filter(dotted).map(|_| ""),
        Tool::Hdr10plusTool => between("hdr10plus_tool-", "-x86_64-unknown-linux-musl.tar.gz").filter(dotted).map(|_| ""),
        // the Windows program, for Wine
        Tool::Qaac => between("qaac_", ".zip").filter(dotted).map(|_| ""),
        _ => between(tool.built()?, "-linux-x64.tar.xz")?.strip_prefix('-').filter(dotted),
    }
}

/// The version part of an asset's name, if it is the one wanted; "" where the tag tells the version.
#[cfg(windows)]
fn asset(tool: Tool, cpu: Cpu, name: &str) -> Option<&str> {
    let between = |start: &str, end: &str| name.strip_prefix(start)?.strip_suffix(end);
    let dotted = |v: &&str| number(v).is_some();
    match tool {
        Tool::Ffmpeg => {
            let (n, hash) = between("ffmpeg-N-", "-win64-gpl.zip")?.split_once("-g")?;
            (digits(n) && !hash.is_empty() && hash.bytes().all(|b| b.is_ascii_hexdigit())).then_some(n)
        }
        Tool::X264 => between("x264-", ".7z").filter(|m| m.contains("-x64-clang")).map(|_| ""),
        Tool::X265 => {
            let build = match cpu {
                Cpu::Avx2 => "-x64-avx2-clang",
                Cpu::Avx => "-x64-avx-clang",
                Cpu::Any => "-x64-x86-64-gcc",
            };
            between("x265-", ".7z").filter(|m| m.contains(build)).map(|_| "")
        }
        Tool::SvtAv1 => [
            "Windows_x86-64_x86-64-v3.tar.xz",
            "Windows_x86-64_x86-64-v3+znver2.tar.xz",
            "Windows_x86-64_ffms2_x86-64-v3.tar.xz",
            "Windows_x86-64_ffms2_x86-64-v3+znver2.tar.xz",
        ]
        .contains(&name)
        .then_some(""),
        Tool::Nvencc => between("NVEncC_", "_x64.7z").filter(dotted).map(|_| ""),
        Tool::Vceencc => between("VCEEncC_", "_x64.7z").filter(dotted).map(|_| ""),
        Tool::DoviTool => between("dovi_tool-", "-x86_64-pc-windows-msvc.zip").filter(dotted).map(|_| ""),
        Tool::Hdr10plusTool => between("hdr10plus_tool-", "-x86_64-pc-windows-msvc.zip").filter(dotted).map(|_| ""),
        Tool::Qsvencc => between("QSVEncC_", "_x64.7z").filter(dotted).map(|_| ""),
        Tool::Qaac => between("qaac_", ".zip").filter(dotted).map(|_| ""),
        Tool::Avisynth => {
            let (v, day) = between("AviSynthPlus_", "-filesonly.7z")?.split_once('_')?;
            (number(v).is_some() && digits(day)).then_some(v)
        }
        Tool::Bestsource => between("BestSource-R", "-win64-msvc.zip").filter(|v| digits(v)),
        Tool::Opus => between("winopusenc-", "-windows-x64.zip").filter(dotted),
        Tool::Mkvtoolnix => None,
    }
}

/// The versions among a repository's releases to use, in the order to try: the greatest (of any age on a click,
/// else 3 days old) and, when that one is young, the greatest 3 days old. Apart, for SVT-AV1, the greatest one
/// 3 days old of an older series (the first two numbers).
pub(super) fn github(tool: Tool, cpu: Cpu, json: &str, now: u64, clicked: bool) -> Result<(Vec<Candidate>, Option<Candidate>), String> {
    let v: Value = serde_json::from_str(json).map_err(|e| format!("Unexpected answer from GitHub: {e}"))?;
    let list = v.as_array().ok_or("Unexpected answer from GitHub")?;
    let repo = tool.source().0;
    // None: an undated one, never used
    let old = |v: &Value| v.as_str().and_then(date).map(|t| old_enough(Some(t), now));
    let release = |r: &Value| {
        if r["draft"].as_bool() != Some(false) || r["prerelease"].as_bool() != Some(false) {
            return None;
        }
        let published = old(&r["published_at"])?;
        let tag = r["tag_name"].as_str().filter(|t| plain(t))?;
        let wanted = r["assets"].as_array()?.iter().filter_map(|a| {
            let name = a["name"].as_str()?;
            Some((a, name, asset(tool, cpu, name)?))
        });
        let mut wanted: Vec<_> = wanted.collect();
        // a build without ffms2 is preferred to one with it
        let ffms2 = |name: &str| name.contains("_ffms2_");
        if wanted.iter().any(|w| !ffms2(w.1)) {
            wanted.retain(|w| !ffms2(w.1));
        }
        let [(a, name, in_name)] = wanted[..] else { return None };
        if !plain(name) {
            return None;
        }
        // not judged on a click: a slow clock must not hide a release
        let aged = old(&a["updated_at"])? && published;
        (clicked || aged).then_some(())?;
        let version = if in_name.is_empty() { tag.strip_prefix('v').unwrap_or(tag) } else { in_name };
        // told as it is read from the program
        let version = if tool == Tool::Opus { &libopus(version)? } else { version };
        let sha = a["digest"].as_str()?.strip_prefix("sha256:").filter(|s| hex64(s))?;
        let url = a["browser_download_url"].as_str()?;
        let want = format!("https://github.com/{repo}/releases/download/{tag}/{name}");
        let max = a["size"].as_u64().filter(|n| (1..=ASSET_MAX).contains(n))?;
        (url.replace("%2B", "+") == want).then_some(())?;
        let found = Candidate {
            number: number(version)?,
            version: version.to_string(),
            sha256: sha.to_ascii_lowercase(),
            url: url.to_string(),
            max,
        };
        Some((aged, found))
    };
    // the names may have changed: that must show
    let named = |a: &Value| a["name"].as_str().is_some_and(|n| asset(tool, cpu, n).is_some());
    if !list.iter().any(|r| r["assets"].as_array().is_some_and(|a| a.iter().any(named))) {
        return Err("No usable release found on GitHub".into());
    }
    let mut usable: Vec<_> = list.iter().filter_map(release).collect();
    usable.sort_by(|a, b| a.1.number.cmp(&b.1.number));
    let mut found = Vec::new();
    let mut older = None;
    if let Some((aged, newest)) = usable.pop() {
        let mut rest = usable.into_iter().rev().filter(|c| c.0).map(|c| c.1);
        let second = if aged { None } else { rest.next() };
        if let Some(n) = second.as_ref().or(aged.then_some(&newest)).filter(|_| tool == Tool::SvtAv1) {
            older = rest.find(|c| c.number.iter().take(2).lt(n.number.iter().take(2)));
        }
        found.push(newest);
        found.extend(second);
    }
    Ok((found, older))
}

/// The versions MKVToolNix's listing has folders for, the greatest first.
pub(super) fn mkv_versions(html: &str) -> Vec<(Vec<u64>, String)> {
    let mut out: Vec<(Vec<u64>, String)> = html
        .split("href=\"./")
        .skip(1)
        .filter_map(|rest| {
            let v = rest.split('"').next()?.strip_suffix('/')?;
            let ok = v.chars().all(|c| c.is_ascii_digit() || c == '.');
            Some((number(v).filter(|_| ok)?, v.to_string()))
        })
        .collect();
    out.sort_by(|a, b| b.0.cmp(&a.0));
    out.dedup();
    out
}

/// The versions MKVToolNix's listing has Linux builds of, the greatest first.
pub(super) fn mkv_appimages(html: &str) -> Vec<(Vec<u64>, String)> {
    let version = |rest: &str| {
        let v = rest.split('"').next()?.strip_prefix("MKVToolNix_GUI-")?.strip_suffix("-x86_64.AppImage")?;
        Some((number(v)?, v.to_string()))
    };
    let mut out: Vec<(Vec<u64>, String)> = html.split("href=\"./").skip(1).filter_map(version).collect();
    out.sort_by(|a, b| b.0.cmp(&a.0));
    out.dedup();
    out
}

/// The SHA-1 a .zsync gives for its file, in the lines before its blocks.
pub(super) fn zsync_sha1(text: &str) -> Option<String> {
    let head = text.split_once("\n\n")?.0;
    let sha = head.lines().find_map(|l| l.strip_prefix("SHA-1: "))?.trim();
    (sha.len() == 40 && sha.bytes().all(|b| b.is_ascii_hexdigit())).then(|| sha.to_ascii_lowercase())
}

/// The date a folder's listing gives for `file`.
pub(super) fn mkv_date(html: &str, file: &str) -> Option<u64> {
    let row = html.split_once(&format!("href=\"./{file}\""))?.1;
    let row = row.split("<tr").next()?;
    date(row.split_once("datetime=\"")?.1)
}

pub(super) fn mkv_sha(sums: &str, file: &str) -> Option<String> {
    sums.lines().find_map(|l| {
        let mut w = l.split_whitespace();
        let (sha, name) = (w.next()?, w.next()?);
        (name.trim_start_matches('*') == file && hex64(sha)).then(|| sha.to_ascii_lowercase())
    })
}

/// The version of the libopus an opus-tools names: "1.6.1-11-g788cc89" -> "1.6.1+11".
pub(super) fn libopus(name: &str) -> Option<String> {
    let mut parts = name.split('-');
    let mut release: Vec<&str> = parts.next()?.split('.').collect();
    if release.len() == 2 {
        release.push("0");
    }
    let hash = |g: &str| g.strip_prefix('g').is_some_and(|h| !h.is_empty() && h.bytes().all(|b| b.is_ascii_hexdigit()));
    let commits = match (parts.next(), parts.next(), parts.next()) {
        (None, ..) => "0",
        (Some(n), Some(g), None) if digits(n) && hash(g) => n,
        _ => return None,
    };
    (release.len() == 3 && release.iter().all(|p| digits(p))).then(|| format!("{}+{commits}", release.join(".")))
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;

    #[test]
    fn opusenc_comes_from_synmux_tools() {
        let one = |name| asset(Tool::Opus, Cpu::Avx2, name);
        assert_eq!(one("winopusenc-1.6.1-windows-x64.zip"), Some("1.6.1"));
        for name in ["opusenc-1.6.1-linux-x64.tar.xz", "winopusenc-1.6.1-source.tar.xz", "winopusenc--windows-x64.zip"] {
            assert_eq!(one(name), None, "{name}");
        }
    }

    #[test]
    fn libopus_versions() {
        for (name, version) in [("1.6.1-11-g788cc89", "1.6.1+11"), ("1.6.1", "1.6.1+0"), ("1.7", "1.7.0+0")] {
            assert_eq!(libopus(name).as_deref(), Some(version));
        }
        for name in ["", "1", "1.6.1.2", "1.6-rc", "1.6.1-11", "1.6.1-11-788cc89", "1.6.1-x-g788cc89", "1.6.1-11-g788cc89-dirty"] {
            assert_eq!(libopus(name), None, "{name}");
        }
        let n = |name: &str| number(&libopus(name).unwrap()).unwrap();
        assert!(n("1.6.1") < n("1.6.1-2-gab") && n("1.6.1-2-gab") < n("1.6.1-11-gab") && n("1.6.1-11-gab") < n("1.7"));
    }
}

#[cfg(all(test, not(windows)))]
mod tests {
    use super::*;

    #[test]
    fn mkvtoolnix_builds_for_linux() {
        let row = |f: &str, day: &str| format!("<tr><td><a href=\"./{f}\">x</a></td><td><time datetime=\"{day}T10:00:00Z\"></time></td></tr>\n");
        let page = row("MKVToolNix_GUI-9.9-x86_64.AppImage", "2020-01-01")
            + &row("MKVToolNix_GUI-99.0-x86_64.AppImage", "2026-05-24")
            + &row("MKVToolNix_GUI-99.0-x86_64.AppImage.zsync", "2026-05-25")
            + &row("MKVToolNix_GUI-100.0-i686.AppImage", "2026-05-26")
            + &row("MKVToolNix_GUI-continuous-x86_64.AppImage", "2026-05-27");
        let versions: Vec<String> = mkv_appimages(&page).into_iter().map(|v| v.1).collect();
        assert_eq!(versions, ["99.0", "9.9"]);
        assert_eq!(mkv_date(&page, "MKVToolNix_GUI-99.0-x86_64.AppImage"), unix(2026, 5, 24, 10, 0, 0));
        let sha = "b0450734ca800c8c8fa7082fd2589760163710f6";
        assert_eq!(zsync_sha1(&format!("zsync: 0.6.2\nLength: 1\nSHA-1: {sha}\n\n\u{fffd}x")).as_deref(), Some(sha));
        // not from the blocks, nor cut
        assert_eq!(zsync_sha1(&format!("zsync: 0.6.2\n\nSHA-1: {sha}\n\n")), None);
        assert_eq!(zsync_sha1("SHA-1: b0450734\n\n"), None);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn the_macos_builds() {
        let one = |tool, name| asset(tool, Cpu::Avx2, name);
        assert_eq!(one(Tool::DoviTool, "dovi_tool-2.3.5-universal-macOS.zip"), Some(""));
        assert_eq!(one(Tool::Hdr10plusTool, "hdr10plus_tool-1.7.2-universal-macOS.zip"), Some(""));
        assert_eq!(one(Tool::SvtAv1, "macOS_arm64_armv8.5-a+simd+crypto+apple-m3.tar.xz"), Some(""));
        for (tool, name, version) in [
            (Tool::Ffmpeg, "mac-ffmpeg-130976-macos-arm64.tar.xz", "130976"),
            (Tool::X264, "mac-x264-0.165.3223+44-macos-arm64.tar.xz", "0.165.3223+44"),
            (Tool::X265, "mac-x265-4.3+22+73-macos-arm64.tar.xz", "4.3+22+73"),
            (Tool::Opus, "mac-opusenc-1.6.1-macos-arm64.tar.xz", "1.6.1"),
            (Tool::Avisynth, "mac-avisynth-3.7.6-macos-arm64.tar.xz", "3.7.6"),
        ] {
            assert_eq!(one(tool, name), Some(version), "{name}");
        }
        for (tool, name) in [
            (Tool::X264, "x264-0.165.3223+44-macos-arm64.tar.xz"),
            (Tool::X265, "mac-x264-0.165.3223+44-macos-arm64.tar.xz"),
            (Tool::Ffmpeg, "mac-ffmpeg-N-130976-macos-arm64.tar.xz"),
            (Tool::SvtAv1, "macOS_arm64_armv8.5-a+simd+crypto.tar.xz"),
            (Tool::Mkvtoolnix, "MKVToolNix-99.0-1-arm64.dmg"),
            (Tool::DoviTool, "hdr10plus_tool-1.7.2-universal-macOS.zip"),
            (Tool::DoviTool, "dovi_tool-2.3.5-x86_64-unknown-linux-musl.tar.gz"),
            (Tool::Ffmpeg, "ffmpeg-N-130956-g65a7c554fe-linux64-gpl.tar.xz"),
            (Tool::X264, "x264-0.165.3223+44-linux-x64.tar.xz"),
        ] {
            assert_eq!(one(tool, name), None, "{name}");
        }
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn macos_versions_and_dates() {
        let file = "MKVToolNix-99.0-1-arm64.dmg";
        let page = format!("<a href=\"./99.0/\">99.0/</a><tr><td><a href=\"./{file}\">x</a></td><td><time datetime=\"2026-05-24T10:00:00Z\"></time></td></tr>");
        assert_eq!(mkv_versions(&page), [(vec![99, 0], "99.0".to_string())]);
        assert_eq!(mkv_date(&page, file), unix(2026, 5, 24, 10, 0, 0));
        let sha = "a".repeat(64);
        assert_eq!(mkv_sha(&format!("{sha}  {file}\n"), file), Some(sha));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_click_takes_a_young_build() {
        let now = unix(2026, 6, 10, 0, 0, 0).unwrap();
        let (old, young) = ("2026-06-01T00:00:00Z", "2026-06-09T00:00:00Z");
        let release = |repo: &str, tag: &str, name: String, at: &str| {
            let url = format!("https://github.com/{repo}/releases/download/{tag}/{name}");
            let digest = format!("sha256:{}", "a".repeat(64));
            serde_json::json!({"draft": false, "prerelease": false, "tag_name": tag, "published_at": at,
                "assets": [{"name": name, "updated_at": at, "digest": digest, "size": 1, "browser_download_url": url}]})
        };
        let x264 = |v: &str, at| release("Trick230/synmux-tools", v, format!("x264-{v}-linux-x64.tar.xz"), at);
        let dovi = |v: &str, at| release("quietvoid/dovi_tool", v, format!("dovi_tool-{v}-x86_64-unknown-linux-musl.tar.gz"), at);
        let found = |tool, list: Vec<Value>, clicked| {
            let found = github(tool, Cpu::Avx2, &Value::from(list).to_string(), now, clicked).unwrap().0;
            found.into_iter().map(|c| c.version).collect::<Vec<_>>()
        };
        assert_eq!(found(Tool::X264, vec![x264("2", young)], true), ["2"]);
        assert!(found(Tool::X264, vec![x264("2", young)], false).is_empty());
        assert_eq!(found(Tool::X264, vec![x264("1", old), x264("2", young)], true), ["2", "1"]);
        assert_eq!(found(Tool::X264, vec![x264("1", old), x264("2", young)], false), ["1"]);
        assert_eq!(found(Tool::DoviTool, vec![dovi("2.3.5", young)], true), ["2.3.5"]);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn the_linux_builds() {
        let one = |tool, name| asset(tool, Cpu::Avx2, name);
        assert_eq!(one(Tool::Ffmpeg, "ffmpeg-N-130956-g65a7c554fe-linux64-gpl.tar.xz"), Some("130956"));
        for (tool, name) in [
            (Tool::Nvencc, "nvencc_9.45_amd64.deb"),
            (Tool::Vceencc, "vceencc_9.25_amd64.deb"),
            (Tool::Qsvencc, "qsvencc_8.41_amd64.deb"),
            (Tool::DoviTool, "dovi_tool-2.3.5-x86_64-unknown-linux-musl.tar.gz"),
            (Tool::Hdr10plusTool, "hdr10plus_tool-1.7.2-x86_64-unknown-linux-musl.tar.gz"),
        ] {
            assert_eq!(one(tool, name), Some(""), "{name}");
        }
        assert_eq!(one(Tool::X264, "x264-0.165.3223+44-linux-x64.tar.xz"), Some("0.165.3223+44"));
        assert_eq!(one(Tool::X265, "x265-4.3+22+73-linux-x64.tar.xz"), Some("4.3+22+73"));
        assert_eq!(one(Tool::SvtAv1, "svtav1-4.3.261231-linux-x64.tar.xz"), Some("4.3.261231"));
        assert_eq!(one(Tool::Opus, "opusenc-1.6.1-linux-x64.tar.xz"), Some("1.6.1"));
        assert_eq!(one(Tool::Avisynth, "avisynth-3.7.6-linux-x64.tar.xz"), Some("3.7.6"));
        assert_eq!(one(Tool::Qaac, "qaac_3.09.zip"), Some(""));
        for (tool, name) in [
            (Tool::X264, "x265-4.3+22+73-linux-x64.tar.xz"),
            (Tool::X265, "x265-4.3+22+73-source.tar.xz"),
            (Tool::Mkvtoolnix, "mkvtoolnix-96.0-linux-x64.tar.xz"),
            (Tool::Ffmpeg, "ffmpeg-N-130956-g65a7c554fe-linux64-gpl-shared.tar.xz"),
            (Tool::Ffmpeg, "ffmpeg-N-130956-g65a7c554fe-linuxarm64-gpl.tar.xz"),
            (Tool::Ffmpeg, "ffmpeg-n8.1.4-49-gaa9f7a5289-linux64-gpl-8.1.tar.xz"),
            (Tool::SvtAv1, "Linux_x86-64_x86-64-v3+znver2.tar.xz"),
            (Tool::Vceencc, "VCEEncC_9.25_x64.7z"),
            (Tool::DoviTool, "dovi_tool-2.3.5-aarch64-unknown-linux-musl.tar.gz"),
            (Tool::X264, "x264-0.165-x64-clang.7z"),
        ] {
            assert_eq!(one(tool, name), None, "{name}");
        }
    }
}
