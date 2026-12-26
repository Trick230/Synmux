// Finding the files to work on, pairing extras with videos, and choosing output names.
use std::cmp::Ordering;
use std::path::{Path, PathBuf};

use crate::media::model::{Container, Job, Options};

pub const VIDEO_EXT: &[&str] =
    &["mkv", "mp4", "m4v", "mov", "webm", "avi", "ts", "m2ts", "mts", "mpg", "mpeg", "vob", "wmv", "flv", "ogv"];
pub const EXTRA_EXT: &[&str] = &[
    "mka", "m4a", "aac", "ac3", "eac3", "dts", "thd", "flac", "opus", "ogg", "mp3", "wav", "srt", "ass", "ssa", "sup", "vtt", "idx",
];

const SUBTITLE_EXT: &[&str] = &["srt", "ass", "ssa", "sup", "vtt", "idx"];

fn ext_of(p: &Path) -> String {
    p.extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default()
}

/// Whether an extra file is a subtitle by its extension; else it is audio.
pub fn is_subtitle(p: &Path) -> bool {
    SUBTITLE_EXT.contains(&ext_of(p).as_str())
}

/// The kind of a script used as a source, from its extension.
pub fn script_format(p: &Path) -> Option<&'static str> {
    match ext_of(p).as_str() {
        "vpy" => Some("vpy"),
        "avs" => Some("avs"),
        _ => None,
    }
}

/// Natural order: digit runs compare as numbers (ep2 before ep10), the rest ignores case.
pub fn natural_cmp(a: &str, b: &str) -> Ordering {
    let (a, b): (Vec<char>, Vec<char>) = (a.chars().collect(), b.chars().collect());
    let (mut i, mut j) = (0, 0);
    while i < a.len() && j < b.len() {
        if a[i].is_ascii_digit() && b[j].is_ascii_digit() {
            let (si, sj) = (i, j);
            while i < a.len() && a[i].is_ascii_digit() {
                i += 1;
            }
            while j < b.len() && b[j].is_ascii_digit() {
                j += 1;
            }
            let na: String = a[si..i].iter().collect::<String>().trim_start_matches('0').to_string();
            let nb: String = b[sj..j].iter().collect::<String>().trim_start_matches('0').to_string();
            let o = na.len().cmp(&nb.len()).then_with(|| na.cmp(&nb));
            if o != Ordering::Equal {
                return o;
            }
        } else {
            let (ca, cb) = (a[i].to_lowercase().next().unwrap_or(a[i]), b[j].to_lowercase().next().unwrap_or(b[j]));
            if ca != cb {
                return ca.cmp(&cb);
            }
            i += 1;
            j += 1;
        }
    }
    (a.len() - i).cmp(&(b.len() - j))
}

fn add(p: PathBuf, videos: &mut Vec<PathBuf>, extras: &mut Vec<PathBuf>) {
    let e = ext_of(&p);
    let list = if VIDEO_EXT.contains(&e.as_str()) {
        videos
    } else if EXTRA_EXT.contains(&e.as_str()) {
        extras
    } else {
        return;
    };
    if !list.contains(&p) {
        list.push(p);
    }
}

/// Adds the videos and extras among a folder's files, in natural order, and counts the scripts left out.
pub fn add_folder(mut files: Vec<PathBuf>, videos: &mut Vec<PathBuf>, extras: &mut Vec<PathBuf>) -> usize {
    files.sort_by(|a, b| natural_cmp(&a.to_string_lossy(), &b.to_string_lossy()));
    let mut scripts = 0;
    for f in files {
        scripts += usize::from(script_format(&f).is_some());
        add(f, videos, extras);
    }
    scripts
}

/// Videos and extras in `paths`; a folder counts one level deep. Everything else is ignored. A script is a program:
/// it is a video only when named itself, never for being in a folder. The last value counts the scripts left out.
pub fn expand(paths: &[PathBuf]) -> (Vec<PathBuf>, Vec<PathBuf>, usize) {
    let (mut videos, mut extras, mut scripts) = (Vec::new(), Vec::new(), 0);
    for p in paths {
        if p.is_dir() {
            let files: Vec<PathBuf> = std::fs::read_dir(p)
                .map(|rd| rd.filter_map(|e| e.ok()).map(|e| e.path()).filter(|f| f.is_file()).collect())
                .unwrap_or_default();
            scripts += add_folder(files, &mut videos, &mut extras);
        } else if p.is_file() {
            if script_format(p).is_none() {
                add(p.clone(), &mut videos, &mut extras);
            } else if !videos.contains(p) {
                videos.push(p.clone());
            }
        }
    }
    (videos, extras, scripts)
}

fn lower_stem(p: &Path) -> String {
    crate::media::model::stem(p).to_lowercase()
}

/// What follows the video's stem in the extra's stem, when the extra belongs to that video.
pub(crate) fn tail<'a>(vs: &str, es: &'a str) -> Option<&'a str> {
    let rest = es.strip_prefix(vs)?;
    match rest.chars().next() {
        None => Some(rest),
        Some(c) if ".-_ [(".contains(c) => Some(rest),
        _ => None,
    }
}

/// The extra's stem equals the video's, or starts with it and then one of `. _ - space [ (`.
/// The caller picks the longest matching video stem when several match.
pub fn matches(video: &Path, extra: &Path) -> bool {
    let v = lower_stem(video);
    !v.is_empty() && tail(&v, &lower_stem(extra)).is_some()
}

// (ISO 639-2/B code, ISO 639-1 code, ISO 639-2/T code, English name)
pub(crate) const LANGS: &[(&str, &str, &str, &str)] = &[
    ("eng", "en", "eng", "english"),
    ("jpn", "ja", "jpn", "japanese"),
    ("spa", "es", "spa", "spanish"),
    ("fre", "fr", "fra", "french"),
    ("ger", "de", "deu", "german"),
    ("ita", "it", "ita", "italian"),
    ("por", "pt", "por", "portuguese"),
    ("rus", "ru", "rus", "russian"),
    ("chi", "zh", "zho", "chinese"),
    ("kor", "ko", "kor", "korean"),
    ("ara", "ar", "ara", "arabic"),
    ("hin", "hi", "hin", "hindi"),
    ("dut", "nl", "nld", "dutch"),
    ("swe", "sv", "swe", "swedish"),
    ("nor", "no", "nor", "norwegian"),
    ("dan", "da", "dan", "danish"),
    ("fin", "fi", "fin", "finnish"),
    ("pol", "pl", "pol", "polish"),
    ("cze", "cs", "ces", "czech"),
    ("tur", "tr", "tur", "turkish"),
    ("gre", "el", "ell", "greek"),
    ("heb", "he", "heb", "hebrew"),
    ("hun", "hu", "hun", "hungarian"),
    ("tha", "th", "tha", "thai"),
    ("vie", "vi", "vie", "vietnamese"),
    ("ind", "id", "ind", "indonesian"),
    ("ukr", "uk", "ukr", "ukrainian"),
    ("rum", "ro", "ron", "romanian"),
    ("bul", "bg", "bul", "bulgarian"),
    ("hrv", "hr", "hrv", "croatian"),
    ("srp", "sr", "srp", "serbian"),
    ("slo", "sk", "slk", "slovak"),
    ("cat", "ca", "cat", "catalan"),
    ("per", "fa", "fas", "persian"),
    ("may", "ms", "msa", "malay"),
];

/// The language named after the video's stem in the extra's file name ("ep1.en.srt", "ep1 - Portuguese.ass",
/// "ep1.pt-BR.srt"): ISO 639-2 code, or "pt-BR"; "und" when there is none.
pub fn lang_of(video: &Path, extra: &Path) -> String {
    let v = lower_stem(video);
    let es = lower_stem(extra);
    let Some(rest) = tail(&v, &es) else { return "und".into() };
    let toks: Vec<&str> = rest.split(|c: char| !c.is_alphanumeric()).filter(|t| !t.is_empty()).collect();
    for (i, t) in toks.iter().enumerate() {
        if *t == "pt" && toks.get(i + 1) == Some(&"br") {
            return "pt-BR".into();
        }
        if let Some(l) = LANGS.iter().find(|l| *t == l.0 || *t == l.1 || *t == l.2 || *t == l.3) {
            return l.0.into();
        }
    }
    "und".into()
}

const BAD_CHARS: &str = "<>:\"/\\|?*";

fn is_reserved(stem: &str) -> bool {
    let s = stem.to_ascii_uppercase();
    matches!(s.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        || ((s.starts_with("COM") || s.starts_with("LPT")) && s.len() == 4 && s.as_bytes()[3].is_ascii_digit())
}

/// A file name safe on Windows from untrusted text: no path parts, no refused characters,
/// no reserved device names, no trailing dots or spaces; "" when nothing is left.
pub fn clean_name(raw: &str) -> String {
    let last = raw.rsplit(['/', '\\']).next().unwrap_or("");
    let mut s: String = last.chars().map(|c| if c.is_control() || BAD_CHARS.contains(c) { '_' } else { c }).collect();
    s = s.trim_end_matches(['.', ' ']).trim_start().to_string();
    if s.is_empty() {
        return String::new();
    }
    let stem = s.split('.').next().unwrap_or("");
    if is_reserved(stem.trim_end()) {
        s.insert(0, '_');
    }
    if s.chars().count() > 120 {
        // keep a short extension, cut the middle
        let (st, ex) = match s.rfind('.') {
            Some(i) if s.len() - i <= 12 => (s[..i].to_string(), s[i..].to_string()),
            _ => (s.clone(), String::new()),
        };
        let keep = 120usize.saturating_sub(ex.chars().count());
        s = st.chars().take(keep).collect::<String>().trim_end_matches(['.', ' ']).to_string() + &ex;
    }
    s
}

/// Names for attachments: cleaned, never empty, no duplicates (compared without case).
pub fn attachment_names(raw: &[(u32, String)]) -> Vec<String> {
    let mut used: Vec<String> = Vec::new();
    let mut out = Vec::new();
    for (id, name) in raw {
        let mut c = clean_name(name);
        if c.is_empty() {
            c = format!("attachment-{id}");
        }
        let mut cand = c.clone();
        let mut k = 2;
        while used.contains(&cand.to_lowercase()) {
            cand = with_counter(&c, k);
            k += 1;
        }
        used.push(cand.to_lowercase());
        out.push(cand);
    }
    out
}

/// "name.ext" -> "name (n).ext"
pub fn with_counter(name: &str, n: usize) -> String {
    match name.rfind('.') {
        Some(i) if i > 0 => format!("{} ({}){}", &name[..i], n, &name[i..]),
        _ => format!("{name} ({n})"),
    }
}

pub fn same_path(a: &Path, b: &Path) -> bool {
    a.to_string_lossy().to_lowercase().replace('\\', "/") == b.to_string_lossy().to_lowercase().replace('\\', "/")
}

/// The folder results go to: `out_dir`, or the source's folder.
pub fn out_folder(job: &Job, o: &Options) -> PathBuf {
    folder_for(&job.media.path, o)
}

/// `out_folder` for a source that is only a path.
pub fn folder_for(source: &Path, o: &Options) -> PathBuf {
    if o.out_dir.trim().is_empty() {
        source.parent().map(Path::to_path_buf).filter(|p| !p.as_os_str().is_empty()).unwrap_or_else(|| PathBuf::from("."))
    } else {
        PathBuf::from(o.out_dir.trim())
    }
}

/// The first name tried for a source's result: its stem + .mkv/.mp4.
pub fn result_name(source: &Path, container: Container) -> String {
    let ext = match container {
        Container::Mkv => "mkv",
        Container::Mp4 => "mp4",
    };
    let c = clean_name(&crate::media::model::stem(source));
    let stem = if c.is_empty() { "output" } else { &c };
    format!("{stem}.{ext}")
}

/// The result's path: `result_name` in the output folder; "stem (2).mkv" ... when that exists,
/// is in `taken` or is the source itself. Never an existing file.
pub fn output_path(job: &Job, o: &Options, taken: &[PathBuf]) -> PathBuf {
    let dir = out_folder(job, o);
    let first = result_name(&job.media.path, o.container);
    let mut n = 1;
    loop {
        let name = if n == 1 { first.clone() } else { with_counter(&first, n) };
        let p = dir.join(name);
        if !p.exists() && !taken.iter().any(|t| same_path(t, &p)) && !same_path(&p, &job.media.path) {
            return p;
        }
        n += 1;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn natural_order() {
        let mut v = vec!["ep10.mkv", "ep2.mkv", "Ep1.mkv", "ep02b.mkv"];
        v.sort_by(|a, b| natural_cmp(a, b));
        assert_eq!(v, ["Ep1.mkv", "ep2.mkv", "ep02b.mkv", "ep10.mkv"]);
    }

    #[test]
    fn matching() {
        let v = Path::new("D:/x/Show 01.mkv");
        assert!(matches(v, Path::new("D:/x/Show 01.srt")));
        assert!(matches(v, Path::new("D:/x/show 01.en.srt")));
        assert!(matches(v, Path::new("D:/x/Show 01 - English.ass")));
        assert!(matches(v, Path::new("D:/x/Show 01_pt-BR.srt")));
        assert!(matches(v, Path::new("D:/x/Show 01[forced].srt")));
        assert!(!matches(v, Path::new("D:/x/Show 010.srt")));
        assert!(!matches(v, Path::new("D:/x/Other.srt")));
    }

    #[test]
    fn languages() {
        let v = Path::new("a.mkv");
        assert_eq!(lang_of(v, Path::new("a.en.srt")), "eng");
        assert_eq!(lang_of(v, Path::new("a.pt-BR.srt")), "pt-BR");
        assert_eq!(lang_of(v, Path::new("a_PT_br.srt")), "pt-BR");
        assert_eq!(lang_of(v, Path::new("a - Japanese.ass")), "jpn");
        assert_eq!(lang_of(v, Path::new("a.fre.srt")), "fre");
        assert_eq!(lang_of(v, Path::new("a.srt")), "und");
        assert_eq!(lang_of(v, Path::new("a.forced.srt")), "und");
    }

    #[test]
    fn names_are_cleaned() {
        assert_eq!(clean_name("..\\..\\evil.txt"), "evil.txt");
        assert_eq!(clean_name("a/b/c<d>.ttf"), "c_d_.ttf");
        assert_eq!(clean_name("con.txt"), "_con.txt");
        assert_eq!(clean_name("LPT1"), "_LPT1");
        assert_eq!(clean_name("name. . "), "name");
        assert_eq!(clean_name(".."), "");
        assert_eq!(clean_name(""), "");
        assert!(clean_name(&"x".repeat(500)).chars().count() <= 120);
        let n = attachment_names(&[(1, "A.ttf".into()), (2, "a.TTF".into()), (3, "".into()), (4, "..".into())]);
        assert_eq!(n, ["A.ttf", "a (2).TTF", "attachment-3", "attachment-4"]);
    }
}
