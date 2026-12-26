// Which video an extra audio or subtitle file belongs to: by name, by episode number, or because there is only one.
use std::path::{Path, PathBuf};

use crate::media::files;
use crate::media::model::{stem, Kind, Track};

/// An external track of a row and how it got there.
#[derive(Clone, Debug, PartialEq)]
pub struct Pair {
    pub path: PathBuf,
    pub how: How,
    /// In seconds; 0 when unknown.
    pub length: f64,
    /// Accepted by hand: nothing more is asked of it.
    pub fine: bool,
}

/// An extra file no video took.
#[derive(Clone, Debug, PartialEq)]
pub struct Unused {
    pub path: PathBuf,
    /// Taken off by the user: never paired again on its own.
    pub hand: bool,
}

/// What a row of the list is judged by.
pub struct Checked<'a> {
    pub profile: Option<&'a str>,
    pub video_len: f64,
    pub tracks: &'a [Track],
    pub pairs: &'a [Pair],
}

/// Why a row is to be checked.
#[derive(Clone, Debug, PartialEq)]
pub enum Problem {
    Unsure(How),
    /// The extra's length minus the video's.
    Length(f64),
    /// Most of its group have such an extra file, and none of its own is of an unknown language.
    Missing(Kind, String),
}

/// What is to be checked in each row; `None` rows are not judged. `several`: more than one video is listed.
/// `missing`: the files are all in, so a row may be found to lack one.
pub fn to_check(rows: &[Option<Checked>], several: bool, missing: bool) -> Vec<Vec<Problem>> {
    let mut out: Vec<Vec<Problem>> = rows
        .iter()
        .map(|row| {
            let mut found = vec![];
            let Some(row) = row else { return found };
            for p in row.pairs.iter().filter(|p| !p.fine) {
                let Some(t) = row.tracks.iter().find(|t| t.file.as_deref() == Some(p.path.as_path())) else { continue };
                if matches!(p.how, How::Doubtful | How::Order) || (p.how == How::Only && several) {
                    found.push(Problem::Unsure(p.how));
                }
                found.extend(check(row.video_len, p.length, t.kind).map(Problem::Length));
            }
            found
        })
        .collect();
    if !missing {
        return out;
    }
    // per group: its size, and for each kind and language how many have it as an extra file
    type Group<'a> = (Option<&'a str>, usize, Vec<(Kind, &'a str, usize)>);
    let mut groups: Vec<Group> = vec![];
    for row in rows.iter().flatten() {
        let at = groups.iter().position(|g| g.0 == row.profile).unwrap_or_else(|| {
            groups.push((row.profile, 0, vec![]));
            groups.len() - 1
        });
        groups[at].1 += 1;
        let mut seen: Vec<(Kind, &str)> = vec![];
        for t in row.tracks.iter().filter(|t| t.file.is_some()) {
            if seen.contains(&(t.kind, t.lang.as_str())) {
                continue;
            }
            seen.push((t.kind, &t.lang));
            match groups[at].2.iter_mut().find(|k| k.0 == t.kind && k.1 == t.lang) {
                Some(k) => k.2 += 1,
                None => groups[at].2.push((t.kind, &t.lang, 1)),
            }
        }
    }
    for (row, found) in rows.iter().zip(&mut out) {
        let Some(row) = row else { continue };
        let Some(group) = groups.iter().find(|g| g.0 == row.profile && g.1 > 1) else { continue };
        for &(kind, lang, have) in &group.2 {
            if have * 2 >= group.1 && !row.tracks.iter().any(|t| t.kind == kind && (t.lang == lang || t.file.is_some() && [lang, &t.lang].contains(&"und"))) {
                found.push(Problem::Missing(kind, lang.to_string()));
            }
        }
    }
    out
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum How {
    Name,
    Episode,
    /// The same episode, but something else in the names differs: to check.
    Doubtful,
    /// The only video there is.
    Only,
    /// Put there by the user.
    Hand,
    /// Paired in natural order.
    Order,
}

/// Seconds an extra may be off before it is flagged.
const SLACK: f64 = 5.0;

const STOP: &[&str] = &["the", "a", "an", "of", "and"];
const SPECIAL: &[&str] = &["ova", "oad", "sp", "nc", "ncop", "nced", "special", "specials"];
const NOISE: &[&str] = &[
    "aac", "ac3", "amzn", "atmos", "audio", "av1", "avc", "bd", "bdrip", "bluray", "brrip", "cc", "cr", "dd", "ddp", "default", "dl",
    "dsnp", "dts", "dual", "dub", "dubbed", "dv", "dvd", "dvdrip", "eac3", "flac", "forced", "full", "h264", "h265", "hd", "hdr",
    "hdtv", "hevc", "hi10", "hi10p", "hq", "hulu", "ma", "mp3", "multi", "nf", "opus", "proper", "remux", "repack", "sdh", "sdr",
    "signs", "songs", "sub", "subbed", "subs", "truehd", "uhd", "uncensored", "v2", "v3", "web", "webdl", "webrip", "x264", "x265",
];
/// Noise that is also a plain word: part of the title when it stands before the episode.
const AMBIGUOUS: &[&str] = &[
    "audio", "cc", "cr", "default", "dl", "dual", "dub", "dubbed", "dv", "dvd", "forced", "full", "hd", "hq", "hulu", "ma", "multi",
    "nf", "proper", "repack", "sdh", "signs", "songs", "sub", "subbed", "subs", "uncensored", "web",
];
/// Codec names that carry the first digit of a channel layout: "DDP5.1".
const LAYOUT_CODECS: &[&str] = &["aac", "ac3", "dd", "ddp", "dts", "eac3", "flac", "opus", "truehd"];

struct Tok<'a> {
    s: &'a str,
    /// What stands between the previous token and this one.
    sep: &'a str,
    bracketed: bool,
    /// In round brackets.
    round: bool,
    /// Resolution, codec, year, channels...: never an episode or, mostly, a title word.
    noise: bool,
}

fn digits(s: &str) -> Option<u32> {
    (!s.is_empty() && s.len() <= 4 && s.bytes().all(|b| b.is_ascii_digit())).then(|| s.parse().ok()).flatten()
}

/// "03" or "03v2".
fn number(s: &str) -> Option<u32> {
    match s.split_once('v') {
        Some((n, v)) if digits(v).is_some() => digits(n),
        _ => digits(s),
    }
}

fn noise_word(s: &str, bracketed: bool) -> bool {
    if NOISE.contains(&s) {
        return true;
    }
    let ends = |suffix: &str| s.strip_suffix(suffix).and_then(digits);
    ends("p").or(ends("i")).is_some_and(|n| n >= 100)
        || ends("bit").or(ends("fps")).or(ends("k")).is_some()
        || s.split_once('x').is_some_and(|(w, h)| digits(w).is_some_and(|w| w >= 100) && digits(h).is_some_and(|h| h >= 100))
        || (s.len() == 8 && s.bytes().all(|b| b.is_ascii_hexdigit()) && s.bytes().any(|b| b.is_ascii_digit()))
        || LAYOUT_CODECS.iter().any(|c| s.strip_prefix(c).and_then(digits).is_some())
        || digits(s).is_some_and(|n| (1900..=2099).contains(&n) || (bracketed && matches!(n, 480 | 720 | 1080 | 2160)))
}

/// The words and numbers of a lowercase stem.
fn tokens(stem: &str) -> Vec<Tok<'_>> {
    let mut out: Vec<Tok> = Vec::new();
    let (mut depth, mut round, mut sep_at, mut start) = (0u32, 0u32, 0, None);
    for (i, c) in stem.char_indices().chain([(stem.len(), ' ')]) {
        if c.is_alphanumeric() && i < stem.len() {
            start.get_or_insert(i);
            continue;
        }
        if let Some(from) = start.take() {
            let s = &stem[from..i];
            let bracketed = depth > 0;
            out.push(Tok { s, sep: &stem[sep_at..from], bracketed, round: round > 0, noise: noise_word(s, bracketed) });
            sep_at = i;
        }
        match c {
            '(' => (depth, round) = (depth + 1, round + 1),
            ')' => (depth, round) = (depth.saturating_sub(1), round.saturating_sub(1)),
            '[' | '{' | '【' => depth += 1,
            ']' | '}' | '】' => depth = depth.saturating_sub(1),
            _ => {}
        }
    }
    // noise made of two tokens: "H.264", "5.1", "23.976", "10-bit", "60 fps"
    for i in 1..out.len() {
        let (a, b, sep) = (out[i - 1].s, out[i].s, out[i].sep);
        if matches!(b, "bit" | "fps") && digits(a).is_some() {
            out[i - 1].noise = true;
            out[i].noise = true;
        } else if matches!(a, "h" | "x") && matches!(b, "264" | "265") && matches!(sep, "." | "-" | " ") {
            out[i - 1].noise = true;
            out[i].noise = true;
        } else if sep == "." {
            let layout = matches!(b, "0" | "1")
                && (matches!(a, "1" | "2" | "5" | "6" | "7") || LAYOUT_CODECS.iter().any(|c| a.strip_prefix(c).and_then(digits).is_some()));
            if layout || matches!((a, b), ("23", "976" | "98") | ("29", "97") | ("59", "94")) {
                out[i - 1].noise = true;
                out[i].noise = true;
            }
        }
    }
    out
}

/// The episodes a name stands for: `first..=last`, and the 5 of "01.5".
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Ep {
    season: Option<u32>,
    first: u32,
    last: u32,
    half: u32,
}

impl Ep {
    fn same_number(&self, o: &Ep) -> bool {
        (self.first, self.last, self.half) == (o.first, o.last, o.half)
    }

    fn other_season(&self, o: &Ep) -> bool {
        matches!((self.season, o.season), (Some(a), Some(b)) if a != b)
    }
}

/// "s01e03", "s01e01e02", "1x03", "e03", "ep03", "episode3": season, first, last.
fn marker(s: &str) -> Option<(Option<u32>, u32, u32)> {
    let s = match s.rsplit_once('v') {
        Some((head, v)) if digits(v).is_some() && head.ends_with(|c: char| c.is_ascii_digit()) => head,
        _ => s,
    };
    if let Some((season, rest)) = s.strip_prefix('s').and_then(|r| r.split_once('e')) {
        if let Some(season) = digits(season) {
            let mut eps = rest.split('e').map(digits);
            let first = eps.next()??;
            let last = eps.try_fold(first, |_, e| e)?;
            return Some((Some(season), first, last));
        }
    }
    if let Some((season, ep)) = s.split_once('x') {
        if season.len() <= 2 && (2..=3).contains(&ep.len()) {
            if let (Some(season), Some(ep)) = (digits(season), digits(ep)) {
                return Some((Some(season), ep, ep));
            }
        }
    }
    let n = ["episode", "ep", "e"].iter().find_map(|p| s.strip_prefix(p).and_then(digits))?;
    Some((None, n, n))
}

/// The season a token names on its own ("s2", "season 2", "2nd season"), with the tokens it takes.
fn season_at(t: &[Tok], i: usize) -> Option<(u32, usize)> {
    let s = t[i].s;
    if let Some(n) = s.strip_prefix('s').and_then(digits) {
        return Some((n, 1));
    }
    let next = t.get(i + 1)?;
    if s == "season" {
        return digits(next.s).filter(|_| !next.sep.contains('-')).map(|n| (n, 2));
    }
    let ordinal = ["st", "nd", "rd", "th"].iter().find_map(|x| s.strip_suffix(x).and_then(digits));
    ordinal.filter(|_| next.s == "season").map(|n| (n, 2))
}

/// The episode in a name, with the range of tokens it takes. Never a guess between several numbers.
fn episode(t: &[Tok]) -> Option<(Ep, usize, usize)> {
    let mut season = None;
    let mut used = vec![false; t.len()];
    for i in 0..t.len() {
        if let Some((n, len)) = season_at(t, i) {
            season = Some(n);
            used[i..i + len].fill(true);
        }
    }
    // a second episode right after: "-E02", "-02"
    let ranged = |ep: &mut Ep, mut end: usize| {
        if let Some(next) = t.get(end).filter(|n| matches!(n.sep, "-" | "") && !n.noise) {
            let n = digits(next.s).or_else(|| next.s.strip_prefix('e').and_then(digits));
            if let Some(n) = n.filter(|n| *n > ep.last) {
                ep.last = n;
                end += 1;
            }
        }
        end
    };
    let halved = |ep: &mut Ep, end: usize| match t.get(end) {
        Some(n) if n.sep == "." && n.s == "5" && !n.noise => {
            ep.half = 5;
            end + 1
        }
        _ => end,
    };
    let found = |season: Option<u32>, first: u32, last: u32| Ep { season, first, last, half: 0 };

    for seasoned in [true, false] {
        let first_of = |(i, x): (usize, &Tok)| marker(x.s).filter(|m| m.0.is_some() == seasoned).map(|m| (i, m));
        let Some((i, (s, first, last))) = t.iter().enumerate().find_map(first_of) else { continue };
        let mut ep = found(s.or(season), first, last);
        let mut end = halved(&mut ep, i + 1);
        // "-E02", "-S01E02", ".E02"
        loop {
            let next = ranged(&mut ep, end);
            if next != end {
                end = next;
                continue;
            }
            let Some(m) = t.get(end).filter(|n| matches!(n.sep, "-" | "." | "")).and_then(|n| marker(n.s)) else { break };
            if m.0.is_some_and(|s| Some(s) != ep.season) || m.1 <= ep.last {
                break;
            }
            ep.last = m.2;
            end += 1;
        }
        // another episode elsewhere in the name
        let other = t.iter().enumerate().filter(|(j, x)| (*j < i || *j >= end) && !x.noise).any(|(_, x)| {
            marker(x.s).is_some_and(|m| (m.1, m.2) != (first, last) || m.0.is_some_and(|x| Some(x) != s))
        });
        return (!other).then_some((ep, i, end));
    }
    for (i, pair) in t.windows(2).enumerate() {
        if let Some(n) = number(pair[1].s).filter(|_| matches!(pair[0].s, "e" | "ep" | "episode") && !pair[1].noise) {
            let mut ep = found(season, n, n);
            let end = halved(&mut ep, i + 2);
            let end = ranged(&mut ep, end);
            return Some((ep, i, end));
        }
    }
    let numbers: Vec<(usize, u32)> =
        t.iter().enumerate().filter(|(i, x)| !x.noise && !used[*i]).filter_map(|(i, x)| number(x.s).map(|n| (i, n))).collect();
    let at = |i: usize, n: u32| {
        let mut ep = found(season, n, n);
        let end = halved(&mut ep, i + 1);
        let end = ranged(&mut ep, end);
        (ep, i, end)
    };
    let dashed = |i: usize| t[i].sep.contains('-') && t[i].sep.contains([' ', '_']);
    let mut after_dash = numbers.iter().filter(|(i, _)| dashed(*i));
    if let Some(&(i, n)) = after_dash.next() {
        return after_dash.next().is_none().then(|| at(i, n));
    }
    // a lone number; one in brackets only when there is no other
    let bracketed = numbers.iter().all(|(i, _)| t[*i].bracketed);
    let mut lone: Vec<(Ep, usize, usize)> = Vec::new();
    let mut taken = 0;
    for &(i, n) in numbers.iter().filter(|(i, _)| t[*i].bracketed == bracketed) {
        if i >= taken {
            let one = at(i, n);
            taken = one.2;
            lone.push(one);
        }
    }
    (lone.len() == 1).then(|| lone[0])
}

/// Where the episode number stands in a name, as a range of its characters.
pub fn episode_at(stem: &str) -> Option<(usize, usize)> {
    let lower = stem.to_lowercase();
    let t = tokens(&lower);
    let (_, i, end) = episode(&t)?;
    let at = |s: &str| lower[..s.as_ptr() as usize - lower.as_ptr() as usize].chars().count();
    let last = t[end - 1].s;
    Some((at(t[i].s), at(last) + last.chars().count()))
}

#[derive(Default)]
struct Parsed {
    ep: Option<Ep>,
    /// Title words in their order: those before the episode, outside square brackets; the bracketed ones when there is
    /// nothing else. Without an episode, the words up to the year or the resolution.
    title: Vec<String>,
    numbers: Vec<u32>,
    years: Vec<u32>,
    special: Vec<&'static str>,
    /// Words after the episode, sorted.
    after: Vec<String>,
}

fn special_kind(s: &str) -> Option<&'static str> {
    let s = s.trim_end_matches(|c: char| c.is_ascii_digit());
    SPECIAL.iter().find(|k| **k == s).map(|&k| if k.starts_with("special") { "sp" } else { k })
}

/// "pt-BR", "en-US", "en.hi": what follows a language and only narrows it.
fn region(t: &[Tok], i: usize) -> bool {
    let Some(before) = i.checked_sub(1).map(|j| t[j].s).filter(|b| language(b).is_some()) else { return false };
    let x = &t[i];
    x.s == "hi" || (x.sep == "-" && x.s.len() == 2) || (x.s == "br" && before == "pt")
}

/// The same words in any order, or the same once joined: "Spider-Man", "Spiderman".
fn same_words<S: AsRef<str>>(a: &[S], b: &[S]) -> bool {
    let joined = |w: &[S]| w.iter().map(AsRef::as_ref).collect::<String>();
    let all_in = |a: &[S], b: &[S]| a.iter().all(|x| b.iter().any(|y| x.as_ref() == y.as_ref()));
    joined(a) == joined(b) || (all_in(a, b) && all_in(b, a))
}

impl Parsed {
    /// The title words as `other` sees them: a language it lacks is not part of the title.
    fn title_beside<'a>(&'a self, other: &Parsed) -> Vec<&'a str> {
        self.title.iter().filter(|w| language(w).is_none() || other.title.contains(w)).map(String::as_str).collect()
    }

    fn same_title(&self, o: &Parsed) -> bool {
        same_words(&self.title_beside(o), &o.title_beside(self)) && self.numbers == o.numbers
    }

    fn years_agree(&self, o: &Parsed) -> bool {
        self.years.is_empty() || o.years.is_empty() || self.years == o.years
    }
}

fn parse(stem: &str) -> Parsed {
    let t = tokens(stem);
    let mut p = Parsed { special: t.iter().filter_map(|x| special_kind(x.s)).collect(), ..Default::default() };
    p.special.sort();
    p.special.dedup();
    let found = episode(&t);
    p.ep = found.map(|f| f.0);
    // each with its brackets: none, round, others
    let mut words: Vec<(u8, &str)> = Vec::new();
    let mut i = 0;
    while i < found.map_or(t.len(), |f| f.1) {
        if let Some((_, len)) = season_at(&t, i) {
            i += len;
            continue;
        }
        let x = &t[i];
        i += 1;
        if let Some(year) = digits(x.s).filter(|n| (1900..=2099).contains(n)) {
            p.years.push(year);
        }
        // a film's name ends at its year or its resolution
        if found.is_none() && x.noise && !x.bracketed && words.iter().any(|w| w.0 == 0) {
            break;
        }
        let word = found.is_some() && !x.bracketed && AMBIGUOUS.contains(&x.s);
        if (x.noise && !word) || STOP.contains(&x.s) || special_kind(x.s).is_some() {
            continue;
        }
        match digits(x.s) {
            Some(n) if !x.bracketed => p.numbers.push(n),
            Some(_) => {}
            None => words.push((if x.round { 1 } else { 2 * u8::from(x.bracketed) }, x.s)),
        }
    }
    let outside = words.iter().any(|w| w.0 == 0);
    p.title = words.iter().filter(|w| !outside || w.0 < 2).map(|w| w.1.to_string()).collect();
    p.numbers.sort();
    if let Some((_, _, end)) = found {
        let plain = |i: &usize| {
            let x = &t[*i];
            !x.bracketed && language(x.s).is_none() && number(x.s).is_none() && !STOP.contains(&x.s) && !region(&t, *i)
        };
        p.after = (end..t.len()).take_while(|&i| !t[i].noise).filter(plain).map(|i| t[i].s.to_string()).collect();
        p.after.sort();
    }
    p
}

/// Every number that may be an episode, markers included.
fn all_numbers(s: &str) -> impl Iterator<Item = u32> + '_ {
    tokens(s).into_iter().filter(|t| !t.noise).filter_map(|t| {
        // "(2)" is a copy's counter
        let plain = number(t.s).filter(|_| !t.bracketed || t.s.len() > 1);
        plain.or_else(|| marker(t.s).map(|m| m.1))
    })
}

/// Words that are neither a language nor noise in what follows a video's name.
fn has_words(tail: &str) -> bool {
    let t = tokens(tail);
    (0..t.len()).any(|i| {
        let x = &t[i];
        !x.noise
            && (!x.bracketed || x.round)
            && number(x.s).is_none()
            && language(x.s).is_none()
            && !matches!(x.s, "chs" | "cht")
            && !region(&t, i)
    })
}

/// The "2_English" form: a number that is no episode's.
fn numbered_language(stem: &str) -> bool {
    let t = tokens(stem);
    t.len() > 1
        && number(t[0].s).is_some()
        && t[1].sep.contains('_')
        && t[1..].iter().all(|x| x.noise || language(x.s).is_some())
}

/// The language a whole word or code stands for.
fn language(s: &str) -> Option<&'static str> {
    files::LANGS.iter().find(|l| s == l.0 || s == l.1 || s == l.2 || s == l.3).map(|l| l.0)
}

struct Video {
    path: PathBuf,
    stem: String,
    parsed: Parsed,
    numbers: Vec<u32>,
}

/// Whether a pair made like this is matched again when there are more videos.
pub fn retried(how: How, fine: bool) -> bool {
    !fine && matches!(how, How::Only | How::Doubtful)
}

/// Whether a retried pair takes its new match: one there for want of another video takes any.
pub fn moves(old: How, new: How) -> bool {
    old == How::Only || matches!(new, How::Name | How::Episode)
}

/// The `how` of a saved pair that names none known here.
pub fn unsaid(video: &Path, extra: &Path) -> How {
    if files::matches(video, extra) {
        How::Name
    } else {
        How::Hand
    }
}

/// The videos to match against, their names read once.
pub struct Videos(Vec<Video>);

impl Videos {
    /// `paths` are distinct.
    pub fn new(paths: &[PathBuf]) -> Videos {
        let read = |p: &PathBuf| {
            let stem = stem(p).to_lowercase();
            Video { path: p.clone(), parsed: parse(&stem), numbers: all_numbers(&stem).collect(), stem }
        };
        Videos(paths.iter().map(read).collect())
    }

    /// The video `extra` belongs to and why. `only`: the only video takes what nothing else places (not on a retry).
    pub fn find(&self, extra: &Path, only: bool) -> Option<(usize, How)> {
        let es = stem(extra).to_lowercase();
        let named: Vec<usize> = (0..self.0.len()).filter(|&i| self.0[i].named(&es)).collect();
        if let Some(longest) = named.iter().map(|&i| self.0[i].stem.len()).max() {
            let mut best: Vec<usize> = named.into_iter().filter(|&i| self.0[i].stem.len() == longest).collect();
            if best.len() > 1 {
                let folder = extra.parent().unwrap_or(Path::new(""));
                best.retain(|&i| files::same_path(self.0[i].path.parent().unwrap_or(Path::new("")), folder));
            }
            return (best.len() == 1).then(|| self.by_name(best[0], &es));
        }
        let p = parse(&es);
        if let Some(found) = self.same_episode(&p, &es) {
            return Some(found);
        }
        let [v] = &self.0[..] else { return None };
        let differs = matches!((v.parsed.ep, p.ep), (Some(a), Some(b)) if !a.same_number(&b) || a.other_season(&b));
        (only && !differs).then_some((0, How::Only))
    }

    /// How sure the name match with video `i` is; a film whose whole title the extra has takes it instead.
    fn by_name(&self, i: usize, es: &str) -> (usize, How) {
        let v = &self.0[i];
        let tail = files::tail(&v.stem, es).unwrap_or("");
        let worded = v.parsed.ep.is_none() && has_words(tail);
        if worded {
            let p = parse(es);
            let titled = |o: &Video| {
                o.parsed.ep.is_none() && !p.title_beside(&o.parsed).is_empty() && p.same_title(&o.parsed) && p.years_agree(&o.parsed)
            };
            let mut same = (0..self.0.len()).filter(|&j| j != i && titled(&self.0[j]));
            if let (None, Some(j), None) = (p.ep, same.next(), same.next()) {
                return (j, How::Name);
            }
        }
        (i, if worded || all_numbers(tail).next().is_some() { How::Doubtful } else { How::Name })
    }

    /// "03" is "S01E03" unless the list has the title in another season. `e` is the episode of `v`, a video.
    fn same_season(&self, v: &Parsed, e: Ep, ep: Ep) -> bool {
        e.season == ep.season
            || (matches!((e.season, ep.season), (None, Some(1)) | (Some(1), None))
                && !self.0.iter().any(|o| o.parsed.ep.and_then(|e| e.season).is_some_and(|s| s != 1) && o.parsed.same_title(v)))
    }

    /// Whether a pair made by its episode is no longer sure: the list now has another season of the title.
    pub fn season_unsure(&self, video: &Path, extra: &Path) -> bool {
        let Some(v) = self.0.iter().find(|v| v.path == video) else { return false };
        let ep = parse(&stem(extra).to_lowercase()).ep;
        matches!((v.parsed.ep, ep), (Some(e), Some(ep)) if !self.same_season(&v.parsed, e, ep))
    }

    fn same_episode(&self, x: &Parsed, es: &str) -> Option<(usize, How)> {
        let ep = x.ep?;
        let found: Vec<(usize, &Parsed, Ep)> = self
            .0
            .iter()
            .enumerate()
            .filter_map(|(i, v)| v.parsed.ep.map(|e| (i, &v.parsed, e)))
            .filter(|(_, _, e)| e.same_number(&ep) && !e.other_season(&ep))
            .collect();
        let shares = |v: &Parsed| {
            let (ours, theirs) = (x.title_beside(v), v.title_beside(x));
            !ours.is_empty() && (ours.iter().any(|w| theirs.contains(w)) || ours.concat() == theirs.concat())
        };
        // the one whose title is the very same, when several share words
        let fits = |v: &Parsed, e: Ep| {
            !x.title_beside(v).is_empty() && x.same_title(v) && e.season == ep.season && v.special == x.special
        };
        let one = |keep: &dyn Fn(&Parsed, Ep) -> bool| {
            let mut it = found.iter().filter(|(_, v, e)| keep(v, *e));
            it.next().filter(|_| it.next().is_none())
        };
        let &(i, v, e) = one(&|_, _| true)
            .or_else(|| one(&|v, _| shares(v)))
            .or_else(|| one(&|v, e| fits(v, e) && v.years == x.years))
            .or_else(|| one(&|v, e| fits(v, e) && v.years_agree(x)))?;
        let title = if x.title_beside(v).is_empty() && x.numbers.is_empty() {
            // no title: nothing else in the list or in the names may say otherwise
            self.0.iter().all(|o| o.parsed.same_title(v) && o.parsed.years_agree(v))
                && !numbered_language(es)
                && (x.after.is_empty() || v.after.is_empty() || same_words(&x.after, &v.after))
        } else {
            x.same_title(v)
        };
        let sure = title && x.years_agree(v) && self.same_season(v, e, ep) && v.special == x.special;
        Some((i, if sure { How::Episode } else { How::Doubtful }))
    }
}

impl Video {
    /// `files::matches`, unless what follows the video's name is another episode number.
    fn named(&self, es: &str) -> bool {
        if self.stem.is_empty() {
            return false;
        }
        let Some(tail) = files::tail(&self.stem, es) else { return false };
        let half = self.stem.ends_with(|c: char| c.is_ascii_digit())
            && tail.strip_prefix(".5").is_some_and(|r| !r.starts_with(|c: char| c.is_alphanumeric()) && !r.starts_with(".1") && !r.starts_with(".0"));
        !half && all_numbers(tail).all(|n| self.numbers.contains(&n))
    }
}

/// The language in what follows the episode number; `titled` (a film matched by its title): the last word. A two-letter
/// code counts only at the end: "It" is a word too.
fn lang_after(es: &str, titled: bool) -> Option<&'static str> {
    let t = tokens(es);
    let end = match episode(&t) {
        Some((_, _, end)) => end,
        None if titled => {
            let j = t.iter().rposition(|x| !x.noise)?;
            j - usize::from(region(&t, j))
        }
        None => return None,
    };
    let mut last = true;
    for i in (end..t.len()).rev() {
        let s = t[i].s;
        if s == "br" && i > end && t[i - 1].s == "pt" {
            return Some("pt-BR");
        }
        if i > end && region(&t, i) {
            continue;
        }
        if let Some(l) = language(s).filter(|_| last || s.len() > 2) {
            return Some(l);
        }
        last &= t[i].noise || number(s).is_some();
    }
    None
}

/// The language of `extra` as paired with `video`: from its name, else from a folder named after a language, else "und".
pub fn lang(video: &Path, extra: &Path, how: How) -> String {
    let from_name = if files::matches(video, extra) {
        Some(files::lang_of(video, extra)).filter(|l| l != "und")
    } else {
        lang_after(&stem(extra).to_lowercase(), how == How::Name).map(String::from)
    };
    from_name.unwrap_or_else(|| {
        let folder = extra.parent().and_then(Path::file_name).map(|f| f.to_string_lossy().to_lowercase()).unwrap_or_default();
        match folder.as_str() {
            "pt-br" | "pt_br" => "pt-BR".into(),
            f => language(f).unwrap_or("und").into(),
        }
    })
}

/// The extra's length minus the video's, in seconds, when it is to be flagged: audio off either way, subtitles that
/// run past the end. 0 is unknown and says nothing.
pub fn check(video_len: f64, extra_len: f64, kind: Kind) -> Option<f64> {
    if video_len <= 0.0 || extra_len <= 0.0 {
        return None;
    }
    let d = extra_len - video_len;
    match kind {
        Kind::Audio => (d.abs() > SLACK).then_some(d),
        Kind::Subtitle => (d > SLACK).then_some(d),
        Kind::Video => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn another_season_makes_an_episode_unsure() {
        let unsure = |list: &[&str], extra: &str| {
            let list: Vec<PathBuf> = list.iter().map(PathBuf::from).collect();
            Videos::new(&list).season_unsure(&list[0], Path::new(extra))
        };
        assert!(!unsure(&["Show S01E03.mkv", "Show S01E04.mkv", "Other S02E03.mkv"], "Show - 03.srt"));
        assert!(unsure(&["Show S01E03.mkv", "Show S02E03.mkv"], "Show - 03.srt"));
        assert!(!unsure(&["Show S01E03.mkv", "Show S02E03.mkv"], "Show.S01E03.por.srt"));
        assert!(unsure(&["Show - 03.mkv", "Show S02E03.mkv"], "Show.S01E03.srt"));
    }

    fn videos(names: &[&str]) -> Videos {
        Videos::new(&names.iter().map(PathBuf::from).collect::<Vec<_>>())
    }

    fn find(names: &[&str], extra: &str) -> Option<(usize, How)> {
        videos(names).find(Path::new(extra), true)
    }

    fn ep(name: &str) -> Option<(Option<u32>, u32, u32, u32)> {
        parse(&name.to_lowercase()).ep.map(|e| (e.season, e.first, e.last, e.half))
    }

    #[test]
    fn episodes() {
        let one = |s: Option<u32>, n: u32| Some((s, n, n, 0));
        let table: &[(&str, Option<(Option<u32>, u32, u32, u32)>)] = &[
            ("Show.S01E03.1080p.WEB-DL", one(Some(1), 3)),
            ("Show 1x03", one(Some(1), 3)),
            ("Show S01 E03", one(Some(1), 3)),
            ("Show S01E03v2", one(Some(1), 3)),
            ("Show E03", one(None, 3)),
            ("Show Ep 03", one(None, 3)),
            ("Show Episode 3", one(None, 3)),
            ("Show - 03", one(None, 3)),
            ("Show_-_03", one(None, 3)),
            ("Show - 103", one(None, 103)),
            ("Show 2 - 03", one(None, 3)),
            ("Mob Psycho 100 - 03", one(None, 3)),
            ("Show S2 - 03", one(Some(2), 3)),
            ("Show 2nd Season - 03", one(Some(2), 3)),
            ("Show Season 2 - 03", one(Some(2), 3)),
            ("03", one(None, 3)),
            ("Show 03v2", one(None, 3)),
            ("[Group] Show - 03 [1080p][ABCD1234]", one(None, 3)),
            ("[Group] Show [03][1080]", one(None, 3)),
            ("Show 03 480p 1920x1080 x264 h265 10bit 8-bit 2.0 5.1 7.1 2019", one(None, 3)),
            ("Show.03.H.264.DDP5.1.60fps.23.976", one(None, 3)),
            ("Show 03 [12345678]", one(None, 3)),
            ("Фрирен - 03", one(None, 3)),
            ("Show - 01.5", Some((None, 1, 1, 5))),
            ("Show S01E01-E02", Some((Some(1), 1, 2, 0))),
            ("Show S01E01E02", Some((Some(1), 1, 2, 0))),
            ("Show S01E07.5", Some((Some(1), 7, 7, 5))),
            ("Show S01E01-S01E02", Some((Some(1), 1, 2, 0))),
            ("Show S01E01.E02", Some((Some(1), 1, 2, 0))),
            ("Show S01E03 S01E05", None),
            ("Show S01E03 E07 x", None),
            ("Show - 01-02", Some((None, 1, 2, 0))),
            ("Show", None),
            ("Show 2 03", None),
            ("Show - 2 - 03", None),
            ("Movie (2019) 1080p", None),
            ("", None),
        ];
        for (name, want) in table {
            assert_eq!(ep(name), *want, "{name}");
        }
    }

    #[test]
    fn one_video_among_episodes() {
        use How::*;
        let table: &[(&[&str], &str, Option<(usize, How)>)] = &[
            // names
            (&["Show - 01.mkv", "Show - 02.mkv"], "Show - 02.eng.srt", Some((1, Name))),
            (&["Show.mkv", "Show - 01.mkv"], "Show - 01.eng.srt", Some((1, Name))),
            (&["Show.mkv", "Other.mkv"], "Show.eng.5.1.ac3", Some((0, Name))),
            (&["a/Show.mkv", "b/Show.mkv"], "b/Show.srt", Some((1, Name))),
            (&["a/Show.mkv", "b/Show.mkv"], "c/Show.srt", None),
            (&["Show.mkv", "Other.mkv"], "Show - 06.srt", None),
            (&["Show - 01.mkv", "Other.mkv"], "Show - 01.5.srt", None),
            (&["Show 5 - 01.mkv", "Other.mkv"], "Show 5 - 01.5.srt", None),
            (&["Show - 01.mkv", "Show - 01.5.mkv"], "Show - 01.5.eng.srt", Some((1, Name))),
            // episodes
            (&["Show - 03.mkv", "Show - 04.mkv"], "03.srt", Some((0, Episode))),
            (&["[Group] Show - 03 [1080p][ABCD1234].mkv", "[Group] Show - 04 [1080p].mkv"], "Show 03.por.ass", Some((0, Episode))),
            (&["Show - 103.mkv", "Show - 104.mkv"], "Show 104.srt", Some((1, Episode))),
            (&["Show - 03.mkv", "Show - 04.mkv"], "Show - 03v2.srt", Some((0, Episode))),
            (&["Show S01E03.mkv", "Show S01E04.mkv"], "Show 1x03.srt", Some((0, Episode))),
            (&["Show.S01E03.The.Beginning.mkv"], "Show.S01E03.srt", Some((0, Episode))),
            (&["Show.S01E03.The.Beginning.mkv", "x.mkv"], "Show 1x03.srt", Some((0, Episode))),
            (&["The Show - 03.mkv", "x.mkv"], "Show 03.srt", Some((0, Episode))),
            (&["Фрирен - 03.mkv", "Фрирен - 04.mkv"], "фрирен 04.srt", Some((1, Episode))),
            (&["[Grp] Show - 03 [1080p].mkv", "x.mkv"], "Show.S01E03.srt", Some((0, Episode))),
            (&["Show S01E03.mkv", "x.mkv"], "Show - 03.srt", Some((0, Episode))),
            // doubtful
            (&["Show - 03.mkv", "x.mkv"], "Show.S02E03.srt", Some((0, Doubtful))),
            (&["Show - 03.mkv", "Show S02E04.mkv"], "Show.S01E03.srt", Some((0, Doubtful))),
            (&["Show - 03.mkv", "x.mkv"], "Other 03.srt", Some((0, Doubtful))),
            (&["Show - 03.mkv", "x.mkv"], "Show Zero - 03.srt", Some((0, Doubtful))),
            (&["Show 2 - 03.mkv", "x.mkv"], "Show - 03.srt", Some((0, Doubtful))),
            (&["Show - 03.mkv", "x.mkv"], "Show OVA - 03.srt", Some((0, Doubtful))),
            (&["Show SP - 03.mkv", "x.mkv"], "Show - 03.srt", Some((0, Doubtful))),
            (&["03.mkv", "x.mkv"], "Show - 03.srt", Some((0, Doubtful))),
            // two shows
            (&["Alpha - 01.mkv", "Beta - 01.mkv"], "Beta 01.srt", Some((1, Episode))),
            (&["Alpha - 01.mkv", "Beta - 01.mkv"], "01.srt", None),
            (&["Alpha - 01.mkv", "Beta - 01.mkv"], "Gamma 01.srt", None),
            (&["Cat - 01.mkv", "Dog - 01.mkv"], "Cat 01.srt", Some((0, Episode))),
            (&["Show - 03.mkv", "Show 2 - 03.mkv"], "Show 03.srt", Some((0, Episode))),
            (&["Show - 03.mkv", "Show S2 - 03.mkv"], "Show S2 03.srt", Some((1, Episode))),
            (&["a/01.mkv", "b/01.mkv"], "x 01.srt", None),
            // a wrong season or range
            (&["Show S01E03.mkv", "x.mkv"], "Show S02E03.srt", None),
            (&["Show S01E03.mkv"], "Show S02E03.srt", None),
            (&["Show S01E01-E02.mkv", "x.mkv"], "Show S01E01.srt", None),
            (&["Show S01E01-E02.mkv", "x.mkv"], "Show 1x01-02.srt", Some((0, Episode))),
            // the only video
            (&["Movie.mkv"], "subs.srt", Some((0, Only))),
            (&["Movie.mkv"], "Show - 06.srt", Some((0, Only))),
            (&["Show - 03.mkv"], "Show - 04.srt", None),
            (&["Movie.mkv", "Other.mkv"], "subs.srt", None),
            (&["", "x.mkv"], "subs.srt", None),
            (&["Show.mkv", "x.mkv"], "", None),
            (&[], "Show.srt", None),
            // brackets and years
            (&["Hunter x Hunter (1999) - 03.mkv", "x.mkv"], "Hunter x Hunter (2011) - 03.srt", Some((0, Doubtful))),
            (&["The Office (US) S01E03.mkv", "x.mkv"], "The Office (UK) S01E03.srt", Some((0, Doubtful))),
            (&["[Grp][Frieren][03].mkv", "x.mkv"], "[Grp][Dungeon Meshi][03].srt", Some((0, Doubtful))),
            (&["Show (2011) - S01E03.mkv", "x.mkv"], "Show.S01E03.en.srt", Some((0, Episode))),
            (&["Show (2011) - S01E03.mkv", "Show (1999) - S01E03.mkv"], "Show.S01E03.en.srt", None),
            (&["Show (2011) - S01E03.mkv", "Show (1999) - S01E03.mkv"], "Show.1999.S01E03.srt", Some((1, Episode))),
            // noise that is a word
            (&["Full House S01E03.mkv", "x.mkv"], "House S01E03.srt", Some((0, Doubtful))),
            // halves
            (&["Show S01E07.mkv"], "Show S01E07.5.srt", None),
            (&["Show S01E07.mkv", "x.mkv"], "Show 1x07.5.srt", None),
            // names with something more
            (&["Show 2.mkv", "x.mkv"], "Show 2 - 02.srt", Some((0, Doubtful))),
            (&["Alien.mkv"], "Alien Covenant.srt", Some((0, Doubtful))),
            (&["Alien.mkv", "Alien.Covenant.2017.mkv"], "Alien Covenant.srt", Some((1, Name))),
            (&["Alien.mkv", "Alien.Covenant.2017.1080p.BluRay.mkv"], "Alien Covenant.eng.srt", Some((1, Name))),
            (&["Alien.mkv"], "Alien.en.srt", Some((0, Name))),
            (&["Alien.mkv"], "Alien.forced.srt", Some((0, Name))),
            (&["Alien.mkv"], "Alien.sdh.srt", Some((0, Name))),
            (&["Alien.mkv"], "Alien - Portuguese.srt", Some((0, Name))),
            (&["Alien.mkv"], "Alien.eng.signs.ass", Some((0, Name))),
            (&["Alien.mkv"], "Alien.en-US.hi.srt", Some((0, Name))),
            (&["Alien (1979).mkv"], "Alien (1979).pt-BR.srt", Some((0, Name))),
            (&["Alien.mkv"], "Alien - Director's commentary.ac3", Some((0, Doubtful))),
            // no title
            (&["Show - 02.mkv", "Show - 03.mkv"], "2_English.srt", Some((0, Doubtful))),
            (&["01 - Iron Man.mkv", "x.mkv"], "01 - Batman.srt", Some((0, Doubtful))),
            (&["03 - Episode Title.mkv", "x.mkv"], "03 - Episode Title.ass", Some((0, Name))),
            (&["Show - 03.mkv", "Other - 04.mkv"], "03.srt", Some((0, Doubtful))),
            (&["Show - 03.mkv", "x.mkv"], "por_03.srt", Some((0, Doubtful))),
            // kinds of special
            (&["Show NCOP - 01.mkv", "x.mkv"], "Show NCED - 01.srt", Some((0, Doubtful))),
            (&["Show OVA - 01.mkv", "x.mkv"], "Show SP - 01.srt", Some((0, Doubtful))),
            // one title written two ways
            (&["Grey's Anatomy S01E03.mkv", "x.mkv"], "Greys.Anatomy.S01E03.srt", Some((0, Episode))),
            (&["Spider-Man - 03.mkv", "Batman - 03.mkv"], "Spiderman - 03.srt", Some((0, Episode))),
        ];
        for (names, extra, want) in table {
            assert_eq!(find(names, extra), *want, "{extra} in {names:?}");
        }
    }

    #[test]
    fn a_retry_leaves_the_only_video_out() {
        let v = videos(&["Movie.mkv"]);
        assert_eq!(v.find(Path::new("subs.srt"), false), None);
        assert_eq!(v.find(Path::new("Movie.srt"), false), Some((0, How::Name)));
    }

    #[test]
    fn many_files() {
        let names: Vec<PathBuf> = (1..=200).map(|i| PathBuf::from(format!("[Grp] Show - {i:02} [1080p].mkv"))).collect();
        let v = Videos::new(&names);
        for i in 1..=200 {
            assert_eq!(v.find(Path::new(&format!("Show {i:02}.por.ass")), true), Some((i - 1, How::Episode)));
        }
    }

    #[test]
    fn languages() {
        use How::*;
        let table = [
            ("Show - 03.mkv", "Show - 03.pt-BR.srt", Name, "pt-BR"),
            ("Show - 03.mkv", "Show 03.por.ass", Episode, "por"),
            ("[G] Show - 03 [1080p].mkv", "Show - 03 [720p] English.ass", Episode, "eng"),
            ("x.mkv", "Show 03 pt_br forced.srt", Doubtful, "pt-BR"),
            ("x.mkv", "Show.S01E03.It.Begins.srt", Episode, "und"),
            ("x.mkv", "Show.S01E03.No.Way.eng.srt", Episode, "eng"),
            ("x.mkv", "Show 03.en.forced.srt", Episode, "eng"),
            ("x.mkv", "Subs/Portuguese/03.srt", Episode, "por"),
            ("x.mkv", "Subs/pt-BR/03.srt", Episode, "pt-BR"),
            ("03.mkv", "Subs/fre/03.srt", Name, "fre"),
            ("x.mkv", "Subs/Portuguese/03.eng.srt", Episode, "eng"),
            ("x.mkv", "Subs/My English subs/03.srt", Episode, "und"),
            ("x.mkv", "Por 03.srt", Episode, "und"),
            ("Movie.mkv", "subs.srt", Only, "und"),
            ("x.mkv", "Show 03.en.hi.srt", Episode, "eng"),
            ("x.mkv", "Show 03.fr-CA.srt", Episode, "fre"),
            ("x.mkv", "Show 03.en-US.srt", Episode, "eng"),
            ("x.mkv", "Show 03.hi.srt", Episode, "hin"),
            ("Alien.Covenant.2017.mkv", "Alien Covenant.eng.srt", Name, "eng"),
        ];
        for (video, extra, how, want) in table {
            assert_eq!(lang(Path::new(video), Path::new(extra), how), want, "{extra}");
        }
    }

    fn track(kind: Kind, lang: &str, file: Option<&str>) -> Track {
        Track {
            kind,
            index: 0,
            mkv_id: None,
            file: file.map(PathBuf::from),
            codec: String::new(),
            lang: lang.into(),
            title: String::new(),
            channels: 0,
            hz: 0,
            bits16: false,
            default: false,
            forced: false,
            video: None,
            duration: 0.0,
            keep: true,
            audio: None,
            burn: false,
        }
    }

    fn pair(path: &str, how: How, length: f64) -> Pair {
        Pair { path: path.into(), how, length, fine: false }
    }

    fn row<'a>(tracks: &'a [Track], pairs: &'a [Pair], profile: Option<&'a str>) -> Option<Checked<'a>> {
        Some(Checked { profile, video_len: 100.0, tracks, pairs })
    }

    #[test]
    fn which_pairs_are_matched_again() {
        assert!(retried(How::Only, false) && retried(How::Doubtful, false));
        assert!(!retried(How::Only, true) && !retried(How::Doubtful, true));
        assert!([How::Name, How::Episode, How::Hand, How::Order].into_iter().all(|h| !retried(h, false)));
        assert!(moves(How::Only, How::Doubtful) && moves(How::Doubtful, How::Name) && moves(How::Doubtful, How::Episode));
        assert!(!moves(How::Doubtful, How::Doubtful));
    }

    #[test]
    fn a_pair_saved_without_how_is_by_name_or_by_hand() {
        assert_eq!(unsaid(Path::new("Show - 01.mkv"), Path::new("Show - 01.en.srt")), How::Name);
        assert_eq!(unsaid(Path::new("Show - 01.mkv"), Path::new("Show 01.srt")), How::Hand);
    }

    #[test]
    fn what_is_to_be_checked() {
        let srt = [track(Kind::Audio, "jpn", None), track(Kind::Subtitle, "por", Some("a.srt"))];
        let bare = [track(Kind::Audio, "jpn", None)];
        let own = [track(Kind::Subtitle, "por", None)];
        let none: Vec<Vec<Problem>> = vec![vec![], vec![]];
        for (how, several, want) in [
            (How::Name, true, None),
            (How::Episode, true, None),
            (How::Hand, true, None),
            (How::Doubtful, false, Some(How::Doubtful)),
            (How::Order, false, Some(How::Order)),
            (How::Only, false, None),
            (How::Only, true, Some(How::Only)),
        ] {
            let pairs = [pair("a.srt", how, 50.0)];
            let got = to_check(&[row(&srt[..], &pairs[..], None)], several, true);
            assert_eq!(got[0], want.map(Problem::Unsure).into_iter().collect::<Vec<_>>(), "{how:?} {several}");
        }
        let mut long = [pair("a.srt", How::Doubtful, 290.0)];
        let got = to_check(&[row(&srt[..], &long[..], None), None], true, true);
        assert_eq!(got[0], [Problem::Unsure(How::Doubtful), Problem::Length(190.0)]);
        long[0].fine = true;
        assert_eq!(to_check(&[row(&srt[..], &long[..], None), None], true, true), none);
        // half of a group have it; the other one of the group lacks it, unless it has a track of its own
        let pairs = [pair("a.srt", How::Name, 0.0)];
        let got = to_check(&[row(&srt[..], &pairs[..], None), row(&bare[..], &[], None)], true, true);
        assert_eq!(got, [vec![], vec![Problem::Missing(Kind::Subtitle, "por".into())]]);
        assert_eq!(to_check(&[row(&srt[..], &pairs[..], None), row(&own[..], &[], None)], true, true), none);
        let unknown = [track(Kind::Subtitle, "und", Some("b.srt"))];
        assert_eq!(to_check(&[row(&srt[..], &pairs[..], None), row(&unknown[..], &[], None)], true, true), none);
        assert_eq!(to_check(&[row(&srt[..], &pairs[..], Some("a")), row(&bare[..], &[], None)], true, true), none);
        assert_eq!(to_check(&[row(&srt[..], &pairs[..], None), row(&bare[..], &[], None)], true, false), none);
        let three = [row(&srt[..], &pairs[..], None), row(&bare[..], &[], None), row(&bare[..], &[], None)];
        assert!(to_check(&three, true, true).iter().all(Vec::is_empty));
    }

    #[test]
    fn lengths() {
        let table = [
            (100.0, 105.0, Kind::Audio, None),
            (100.0, 106.0, Kind::Audio, Some(6.0)),
            (100.0, 90.0, Kind::Audio, Some(-10.0)),
            (100.0, 10.0, Kind::Subtitle, None),
            (100.0, 105.0, Kind::Subtitle, None),
            (100.0, 290.0, Kind::Subtitle, Some(190.0)),
            (0.0, 290.0, Kind::Audio, None),
            (100.0, 0.0, Kind::Audio, None),
            (100.0, 290.0, Kind::Video, None),
        ];
        for (video, extra, kind, want) in table {
            assert_eq!(check(video, extra, kind), want, "{video} {extra} {kind:?}");
        }
    }
}
