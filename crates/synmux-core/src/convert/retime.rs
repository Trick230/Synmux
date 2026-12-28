// Text subtitles and chapters held to the kept part of a trimmed job. Pure text editing, no process is started here.
// Times are seconds on the source file's own timeline.

/// `text` with its BOM and line ends, without the cues outside `from`..`to`; the ones across either are cut to it.
/// Also how many are left.
pub fn srt(text: &str, from: f64, to: Option<f64>) -> (String, usize) {
    let (bom, body) = text.strip_prefix('\u{feff}').map_or(("", text), |t| ("\u{feff}", t));
    let eol = if body.contains("\r\n") { "\r\n" } else { "\n" };
    let lines: Vec<&str> = body.lines().collect();
    let timing = |l: &str| {
        let (a, b) = l.split_once(" --> ")?;
        let (b, rest) = b.trim_start().split_once(' ').map_or((b.trim(), ""), |(b, r)| (b, r));
        Some((seconds(a.trim())?, seconds(b)?, rest.to_string()))
    };
    // where each cue begins: its number, else its timing line
    let cues: Vec<(usize, usize)> = (0..lines.len())
        .filter(|&i| timing(lines[i]).is_some())
        .map(|i| (if i > 0 && lines[i - 1].trim().parse::<u64>().is_ok() { i - 1 } else { i }, i))
        .collect();
    let from = (from * 1000.0 - 1e-6).ceil() as i64;
    let to = to.map(|t| (t * 1000.0).round() as i64);
    let stamp = |ms: i64| format!("{:02}:{:02}:{:02},{:03}", ms / 3_600_000, ms / 60_000 % 60, ms / 1000 % 60, ms % 1000);
    let (mut out, mut n) = (String::from(bom), 0);
    for (k, &(_, at)) in cues.iter().enumerate() {
        let Some((a, b, rest)) = timing(lines[at]) else { continue };
        let a = ((a * 1000.0).round() as i64).max(from);
        let b = to.map_or((b * 1000.0).round() as i64, |to| ((b * 1000.0).round() as i64).min(to));
        if b <= a || to.is_some_and(|to| a >= to) {
            continue;
        }
        n += 1;
        let next = cues.get(k + 1).map_or(lines.len(), |c| c.0);
        let mut said = &lines[at + 1..next];
        while said.last().is_some_and(|l| l.trim().is_empty()) {
            said = &said[..said.len() - 1];
        }
        let rest = if rest.is_empty() { rest } else { format!(" {rest}") };
        out += &format!("{n}{eol}{} --> {}{rest}{eol}", stamp(a), stamp(b));
        for l in said {
            out += l;
            out += eol;
        }
        out += eol;
    }
    (out, n)
}

/// The same for ASS and SSA: only the Dialogue lines change. The Format line of [Events] says where their times are.
pub fn ass(text: &str, from: f64, to: Option<f64>) -> (String, usize) {
    let from = (from * 100.0 - 1e-6).ceil() as i64;
    let to = to.map(|t| (t * 100.0).round() as i64);
    let stamp = |cs: i64| format!("{}:{:02}:{:02}.{:02}", cs / 360_000, cs / 6000 % 60, cs / 100 % 60, cs % 100);
    let (mut out, mut n) = (String::new(), 0);
    let (mut events, mut start, mut end, mut fields) = (false, 1, 2, 4);
    for line in text.split_inclusive('\n') {
        if line.starts_with('[') {
            events = line.trim().eq_ignore_ascii_case("[Events]");
        }
        if let Some(format) = line.strip_prefix("Format:").filter(|_| events) {
            let names: Vec<&str> = format.split(',').map(str::trim).collect();
            let at = |name: &str| names.iter().position(|x| x.eq_ignore_ascii_case(name));
            if let (Some(a), Some(b)) = (at("Start"), at("End")) {
                (start, end, fields) = (a, b, names.len());
            }
        }
        let Some(said) = line.strip_prefix("Dialogue:") else {
            out += line;
            continue;
        };
        // the last field is the text, commas and all
        let mut f: Vec<String> = said.splitn(fields, ',').map(str::to_string).collect();
        let times = f.get(start).and_then(|x| seconds(x.trim())).zip(f.get(end).and_then(|x| seconds(x.trim())));
        let Some((a, b)) = times else {
            out += line;
            continue;
        };
        let a = ((a * 100.0).round() as i64).max(from);
        let b = to.map_or((b * 100.0).round() as i64, |to| ((b * 100.0).round() as i64).min(to));
        if b > a && to.is_none_or(|to| a < to) {
            n += 1;
            (f[start], f[end]) = (stamp(a), stamp(b));
            // the space after the colon, when a time is the first field
            let space = if said.starts_with(' ') && !f[0].starts_with(' ') { " " } else { "" };
            out += &format!("Dialogue:{space}{}", f.join(","));
        }
    }
    (out, n)
}

/// When each picture of a PGS stream is on screen: its packets have no duration of their own.
pub fn pgs(sup: &[u8]) -> Vec<(f64, f64)> {
    let (mut out, mut at, mut on) = (Vec::new(), 0, None);
    // "PG", time, decode time, kind, size
    while let Some(head) = sup.get(at..at + 13).filter(|h| h.starts_with(b"PG")) {
        let time = f64::from(u32::from_be_bytes([head[2], head[3], head[4], head[5]])) / 90000.0;
        let size = usize::from(u16::from_be_bytes([head[11], head[12]]));
        // a composition takes over from the one before; it lists how many objects it shows
        if head[10] == 0x16 {
            if let Some(from) = on.take() {
                out.push((from, time));
            }
            on = sup.get(at + 13 + 10).filter(|&&n| n > 0).map(|_| time);
        }
        at += 13 + size;
    }
    out.extend(on.map(|from| (from, f64::INFINITY)));
    out
}

/// The time of a PGS stream's first composition, and of those that start an epoch: only from such a one can a
/// decoder draw everything.
pub fn pgs_starts(sup: &[u8]) -> (f64, Vec<f64>) {
    let (mut first, mut starts, mut at) = (None, Vec::new(), 0);
    while let Some(head) = sup.get(at..at + 13).filter(|h| h.starts_with(b"PG")) {
        if head[10] == 0x16 {
            let time = f64::from(u32::from_be_bytes([head[2], head[3], head[4], head[5]])) / 90000.0;
            first.get_or_insert(time);
            if sup.get(at + 13 + 7) == Some(&0x80) {
                starts.push(time);
            }
        }
        at += 13 + usize::from(u16::from_be_bytes([head[11], head[12]]));
    }
    (first.unwrap_or(0.0), starts)
}

/// "[h:]mm:ss" with a fraction after a comma or a dot.
fn seconds(s: &str) -> Option<f64> {
    s.split(':').try_fold(0.0, |sum, x| Some(sum * 60.0 + x.replace(',', ".").parse::<f64>().ok()?))
}

enum Item {
    Line(String),
    Node(Node),
}

/// An EditionEntry, a ChapterAtom or the whole file: its lines, with those two elements inside it apart.
struct Node {
    name: &'static str,
    items: Vec<Item>,
}

impl Node {
    fn read<'a>(name: &'static str, lines: &mut impl Iterator<Item = &'a str>) -> Node {
        let mut items = Vec::new();
        while let Some(l) = lines.next() {
            let t = l.trim();
            match ["EditionEntry", "ChapterAtom"].into_iter().find(|n| t == format!("<{n}>")) {
                Some(n) => items.push(Item::Node(Node::read(n, lines))),
                None => {
                    items.push(Item::Line(l.to_string()));
                    if t == format!("</{name}>") {
                        break;
                    }
                }
            }
        }
        Node { name, items }
    }

    /// The value of this element's own `tag`.
    fn time(&self, tag: &str) -> Option<f64> {
        self.items.iter().find_map(|i| match i {
            Item::Line(l) => seconds(l.trim().strip_prefix(&format!("<{tag}>"))?.split('<').next()?),
            Item::Node(_) => None,
        })
    }

    /// Drops the chapters outside `from`..`to` and moves the others so that `from` is 0. `end`: where the parent ends.
    fn cut(&mut self, from: f64, to: f64, end: f64) {
        let starts: Vec<f64> = self.items.iter().filter_map(|i| match i {
            Item::Node(n) => n.time("ChapterTimeStart"),
            Item::Line(_) => None,
        }).collect();
        self.items.retain_mut(|i| {
            let Item::Node(n) = i else { return true };
            if n.name == "EditionEntry" {
                n.cut(from, to, end);
                return n.items.iter().any(|i| matches!(i, Item::Node(_)));
            }
            let start = n.time("ChapterTimeStart").unwrap_or(0.0);
            // without an end of its own it lasts until the next one
            let next = starts.iter().copied().filter(|&s| s > start).fold(end, f64::min);
            let last = n.time("ChapterTimeEnd").unwrap_or(next);
            if start >= to - 0.0005 || (start < from && last <= from + 0.0005) {
                return false;
            }
            n.cut(from, to, last);
            for i in &mut n.items {
                let Item::Line(l) = i else { continue };
                for tag in ["ChapterTimeStart", "ChapterTimeEnd"] {
                    let open = format!("<{tag}>");
                    let Some(at) = l.find(&open).map(|at| at + open.len()) else { continue };
                    let Some((len, t)) = l[at..].find('<').and_then(|len| Some((len, seconds(&l[at..at + len])?))) else { continue };
                    let ns = ((t.clamp(from, to) - from) * 1e9).round() as u64;
                    let new = format!("{:02}:{:02}:{:02}.{:09}", ns / 3_600_000_000_000, ns / 60_000_000_000 % 60, ns / 1_000_000_000 % 60, ns % 1_000_000_000);
                    l.replace_range(at..at + len, &new);
                }
            }
            true
        });
    }

    fn write(&self, out: &mut String, eol: &str) {
        if !self.name.is_empty() {
            *out += &format!("<{}>{eol}", self.name);
        }
        for i in &self.items {
            match i {
                Item::Line(l) => {
                    *out += l;
                    *out += eol;
                }
                Item::Node(n) => n.write(out, eol),
            }
        }
    }
}

/// mkvextract's chapter XML held to `from`..`to`, with `from` as 0; None: no chapter is left.
pub fn chapters(xml: &str, from: f64, to: f64) -> Option<String> {
    let eol = if xml.contains("\r\n") { "\r\n" } else { "\n" };
    let mut all = Node::read("", &mut xml.lines());
    all.cut(from, to, f64::INFINITY);
    let left = all.items.iter().any(|i| matches!(i, Item::Node(_)));
    left.then(|| {
        let mut out = String::new();
        all.write(&mut out, eol);
        out
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn srt_cues_are_dropped_and_cut() {
        let cue = |n: u32, a: &str, b: &str, t: &str| format!("{n}\r\n{a} --> {b}\r\n{t}\r\n\r\n");
        let text = String::from("\u{feff}")
            + &cue(1, "00:00:01,000", "00:00:02,000", "before")
            + &cue(2, "00:00:09,000", "00:00:11,000", "across the start")
            + &cue(3, "00:00:12,000", "00:00:13,000", "inside\r\n\r\n2nd part")
            + &cue(4, "00:00:19,000", "00:00:22,000", "across the end")
            + &cue(5, "00:00:20,000", "00:00:21,000", "after");
        let want = String::from("\u{feff}")
            + &cue(1, "00:00:10,001", "00:00:11,000", "across the start")
            + &cue(2, "00:00:12,000", "00:00:13,000", "inside\r\n\r\n2nd part")
            + &cue(3, "00:00:19,000", "00:00:20,000", "across the end");
        assert_eq!(srt(&text, 10.0002, Some(20.0)), (want, 3));
        assert_eq!(srt(&text, 30.0, None).1, 0);
    }

    #[test]
    fn ass_changes_only_the_dialogue_lines() {
        let text = "[Script Info]\n; note\n[Events]\nDialogue: 0,0:00:01.00,0:00:02.00,D,,0,0,0,,a, b\nDialogue: 0,0:00:09.00,0:00:11.00,D,,0,0,0,,c, d\nComment: 0,0:00:01.00,0:00:02.00,D,,0,0,0,,x\n";
        let want = "[Script Info]\n; note\n[Events]\nDialogue: 0,0:00:10.01,0:00:10.50,D,,0,0,0,,c, d\nComment: 0,0:00:01.00,0:00:02.00,D,,0,0,0,,x\n";
        assert_eq!(ass(text, 10.001, Some(10.5)), (want.to_string(), 1));
        let format = "[V4+ Styles]\nFormat: Name, Fontname\n[Events]\nFormat: Start, Style, End, Text\n";
        let text = format!("{format}Dialogue: 0:00:01.00,D,0:00:02.00,a, b\nDialogue: 0:00:09.00,D,0:00:11.00,c, d\n");
        let want = format!("{format}Dialogue: 0:00:10.00,D,0:00:11.00,c, d\n");
        assert_eq!(ass(&text, 10.0, None), (want, 1));
    }

    #[test]
    fn pgs_pictures_end_where_the_next_composition_starts() {
        let set = |seconds: u32, objects: u8| {
            let mut s = b"PG".to_vec();
            s.extend((seconds * 90000).to_be_bytes());
            s.extend([0, 0, 0, 0, 0x16, 0, 11]);
            s.extend([0; 10]);
            s.push(objects);
            s
        };
        let sup = [set(1, 1), set(2, 0), set(3, 1), set(5, 1)].concat();
        assert_eq!(pgs(&sup), [(1.0, 2.0), (3.0, 5.0), (5.0, f64::INFINITY)]);
        // the state byte: 0x80 starts an epoch, 0x40 only repeats it
        let mut states = sup.clone();
        for (n, state) in [(0, 0), (1, 0x80), (2, 0x40), (3, 0x80)] {
            states[n * 24 + 13 + 7] = state;
        }
        assert_eq!(pgs_starts(&states), (1.0, vec![2.0, 5.0]));
    }

    #[test]
    fn chapters_keep_the_one_in_progress_nesting_and_editions() {
        let atom = |a: &str, b: &str, name: &str, inner: &str| {
            let end = if b.is_empty() { String::new() } else { format!("<ChapterTimeEnd>00:00:{b}.000000000</ChapterTimeEnd>\n") };
            format!("<ChapterAtom>\n<ChapterTimeStart>00:00:{a}.000000000</ChapterTimeStart>\n{end}<ChapterString>{name}</ChapterString>\n{inner}</ChapterAtom>\n")
        };
        let all = |x: &str| format!("<Chapters>\n<EditionEntry>\n{x}</EditionEntry>\n<EditionEntry>\n{}</EditionEntry>\n</Chapters>\n", atom("00", "05", "gone", ""));
        let inner = atom("06", "", "a1", "") + &atom("12", "", "a2", "");
        let text = all(&(atom("00", "", "first", "") + &atom("05", "30", "a", &inner) + &atom("30", "40", "after", "")));
        let inner = atom("00", "", "a1", "") + &atom("02", "", "a2", "");
        let want = format!("<Chapters>\n<EditionEntry>\n{}</EditionEntry>\n</Chapters>\n", atom("00", "15", "a", &inner));
        assert_eq!(chapters(&text, 10.0, 25.0), Some(want));
        assert_eq!(chapters(&text, 50.0, 60.0), None);
    }
}
