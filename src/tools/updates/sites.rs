// What the sites offer: versions, dates and candidates.
use super::*;

const ASSET_MAX: u64 = 1_000_000_000;
const OPUS_MAX: u64 = 30_000_000;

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
    /// The archive's published hash. opusenc has none: "unverified <URL> <date>", which only tells one download from
    /// another and is never compared with the file. MKVToolNix's Linux build: "sha1 <hash>", the only one published.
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
#[cfg(not(windows))]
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
        Tool::Mkvtoolnix | Tool::Opus => None,
    }
}

/// The greatest version among a repository's releases that can be used.
pub(super) fn github(tool: Tool, cpu: Cpu, json: &str, now: u64) -> Result<Option<Candidate>, String> {
    let v: Value = serde_json::from_str(json).map_err(|e| format!("Unexpected answer from GitHub: {e}"))?;
    let list = v.as_array().ok_or("Unexpected answer from GitHub")?;
    let repo = tool.source().0;
    let old = |v: &Value| old_enough(v.as_str().and_then(date), now);
    let release = |r: &Value| {
        if r["draft"].as_bool() != Some(false) || r["prerelease"].as_bool() != Some(false) || !old(&r["published_at"]) {
            return None;
        }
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
        if !plain(name) || !old(&a["updated_at"]) {
            return None;
        }
        let version = if in_name.is_empty() { tag.strip_prefix('v').unwrap_or(tag) } else { in_name };
        // told as it is read from the program
        let version = if tool == Tool::Opus { &libopus(version)? } else { version };
        let sha = a["digest"].as_str()?.strip_prefix("sha256:").filter(|s| hex64(s))?;
        let url = a["browser_download_url"].as_str()?;
        let want = format!("https://github.com/{repo}/releases/download/{tag}/{name}");
        let max = a["size"].as_u64().filter(|n| (1..=ASSET_MAX).contains(n))?;
        (url.replace("%2B", "+") == want).then_some(())?;
        Some(Candidate {
            number: number(version)?,
            version: version.to_string(),
            sha256: sha.to_ascii_lowercase(),
            url: url.to_string(),
            max,
        })
    };
    // the names may have changed: that must show
    let named = |a: &Value| a["name"].as_str().is_some_and(|n| asset(tool, cpu, n).is_some());
    if !list.iter().any(|r| r["assets"].as_array().is_some_and(|a| a.iter().any(named))) {
        return Err("No usable release found on GitHub".into());
    }
    Ok(list.iter().filter_map(release).max_by(|a, b| a.number.cmp(&b.number)))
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

/// The x64 zips of RareWares' page; of those old enough, the one with the greatest libopus.
pub(super) fn rarewares(html: &str, now: u64) -> Result<Option<Candidate>, String> {
    let none = || "No usable release found on rarewares.org".to_string();
    let files = format!("{RAREWARES}files/opus/");
    let mut found = Vec::new();
    for item in html.split("<div class=\"item\">").skip(1) {
        for href in item.split("href=\"").skip(1).filter_map(|r| Some(r.split_once('"')?.0)) {
            let name = href.strip_prefix(&files).and_then(|n| n.strip_prefix("opus-tools-")?.strip_suffix(")-x64.zip"));
            let Some((tools, lib)) = name.and_then(|n| n.split_once("(using libopus ")) else { continue };
            if !plain(tools) || !plain(lib) {
                continue;
            }
            let day = item.split_once("<span class=\"itemDate\">").and_then(|(_, r)| Some(r.split_once("</span>")?.0));
            let day = day.filter(|d| d.len() == 10).ok_or_else(none)?;
            // the page gives no time: counted from the end of that day
            let published = date(&format!("{day}T00:00:00Z")).ok_or_else(none)? + DAY;
            let version = libopus(lib).ok_or_else(none)?;
            let url = format!("{files}opus-tools-{tools}(using%20libopus%20{lib})-x64.zip");
            let sha256 = format!("unverified {url} {day}");
            let number = number(&version).ok_or_else(none)?;
            found.push((published, Candidate { version, number, sha256, url, max: OPUS_MAX }));
        }
    }
    if found.is_empty() {
        return Err(none());
    }
    let old = found.into_iter().filter(|(published, _)| old_enough(Some(*published), now));
    Ok(old.map(|(_, c)| c).max_by(|a, b| a.number.cmp(&b.number)))
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;

    const X64: &str = "https://www.rarewares.org/files/opus/opus-tools-0.2-52-g5f894e9(using libopus 1.6.1-11-g788cc89)-x64.zip";

    fn item(date: &str, links: &[&str]) -> String {
        let links: String = links.iter().map(|l| format!("<li><a href=\"{l}\">Download</a></li>\n")).collect();
        format!(
            "<div class=\"item\">\n   <a name=\"opus-tools\"></a><h3><a href=\"#opus-tools\">opus-tools-0.2-52-g5f894e9</a></h3>\n   \
             <span class=\"itemDate\">{date}</span>\n{links}</div>\n"
        )
    }

    #[test]
    fn rarewares_page_gives_the_x64_zip() {
        let now = unix(2026, 12, 23, 0, 0, 0).unwrap();
        let page = item("2026-03-30", &[&X64.replace("-x64", "-win32"), X64]);
        let c = rarewares(&page, now).unwrap().unwrap();
        let url = X64.replace(' ', "%20");
        assert_eq!((c.version.as_str(), &c.number), ("1.6.1+11", &vec![1, 6, 1, 11]));
        assert_eq!((c.sha256, c.url), (format!("unverified {url} 2026-03-30"), url));
        // the greatest that is old enough, whatever the order
        let other = |lib: &str| X64.replace("1.6.1-11-g788cc89", lib);
        let two = item("2026-03-30", &[X64]) + &item("2026-04-30", &[&other("1.7")]);
        assert_eq!(rarewares(&two, now).unwrap().unwrap().version, "1.7.0+0");
        let two = item("2026-12-20", &[&other("1.7")]) + &item("2026-03-30", &[X64]);
        assert_eq!(rarewares(&two, now).unwrap().unwrap().version, "1.6.1+11");
        // three days from the end of its day
        let page = item("2026-03-30", &[X64]);
        let end = unix(2026, 3, 31, 0, 0, 0).unwrap();
        assert!(rarewares(&page, end + 3 * DAY - 1).unwrap().is_none());
        assert!(rarewares(&page, end + 3 * DAY).unwrap().is_some());
    }

    #[test]
    fn a_changed_rarewares_page_is_an_error() {
        let now = unix(2026, 12, 23, 0, 0, 0).unwrap();
        let bad = [
            String::new(),
            item("2026-03-30", &[]),
            item("2026-03-30", &[&X64.replace("-x64", "-win32")]),
            item("", &[X64]),
            item("30-03-2026", &[X64]),
            item("2026-03-30", &[&X64.replace("www.rarewares.org", "example.com")]),
            item("2026-03-30", &[&X64.replace("https:", "http:")]),
            item("2026-03-30", &[&X64.replace("g5f894e9", "g5f894e9;x")]),
            item("2026-03-30", &[&X64.replace("g5f894e9", "../x")]),
            item("2026-03-30", &[&X64.replace("1.6.1-11-g788cc89", "1.6.1-rc1")]),
            // the date of another item is not this one's
            item("2026-03-30", &[]) + &format!("<div class=\"item\"><a href=\"{X64}\">x</a></div>"),
        ];
        for page in bad {
            assert!(rarewares(&page, now).is_err(), "{page}");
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
