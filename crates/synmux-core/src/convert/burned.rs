// Burned-in subtitles on a cropped or HDR picture: where they go and what their files are to say. Pure, no process is
// started here.

/// The picture before the crop in the output's pixels, and where the output is in it: width, height, x, y. `input`:
/// the picture after the crop and the turn; `kept`: what was taken off its left, top, right and bottom.
pub fn full_picture(input: (u32, u32), kept: [u32; 4], out: (u32, u32)) -> (u32, u32, u32, u32) {
    if kept == [0; 4] {
        return (out.0, out.1, 0, 0);
    }
    let axis = |input: u32, before: u32, after: u32, out: u32| {
        let even = |v: u32| (v as f64 * out as f64 / input as f64 / 2.0).round() as u32 * 2;
        let full = even(input + before + after).max(out);
        (full, even(before).min(full - out))
    };
    let (w, x) = axis(input.0, kept[0], kept[2], out.0);
    let (h, y) = axis(input.1, kept[1], kept[3], out.1);
    (w, h, x, y)
}

/// The display aspect of the `full` picture, its pixels shaped like those of the `out` picture.
pub fn full_dar(dar: Option<(u32, u32)>, out: (u32, u32), full: (u32, u32)) -> Option<(u32, u32)> {
    dar.map(|(n, d)| {
        let (a, b) = (n as u64 * out.1 as u64 * full.0 as u64, d as u64 * out.0 as u64 * full.1 as u64);
        let (mut x, mut y) = (a, b);
        while y > 0 {
            (x, y) = (y, x % y);
        }
        ((a / x.max(1)) as u32, (b / x.max(1)) as u32)
    })
}

/// A time and the corners of what is drawn then: x1, y1, x2, y2, all inclusive; None: nothing.
pub type Boxes = Vec<(f64, Option<[i32; 4]>)>;

/// What `metadata=print` wrote of `bbox`.
pub fn parse_boxes(text: &str) -> Boxes {
    let mut out = Boxes::new();
    for l in text.lines() {
        if let Some((_, t)) = l.split_once("pts_time:") {
            if let Ok(t) = t.trim().parse() {
                out.push((t, None));
            }
        } else if let Some((key, v)) = l.strip_prefix("lavfi.bbox.").and_then(|l| l.split_once('=')) {
            let at = ["x1", "y1", "x2", "y2"].iter().position(|&k| k == key);
            if let (Some(at), Ok(v), Some(last)) = (at, v.trim().parse(), out.last_mut()) {
                last.1.get_or_insert([0; 4])[at] = v;
            }
        }
    }
    out
}

/// How far what is at `lo`..`hi` has to move to be inside `size`, `margin` from the edge; even.
fn shift(lo: i32, hi: i32, size: i32, margin: i32) -> i32 {
    if lo >= 0 && hi <= size {
        0
    } else if hi - lo + 2 * margin > size {
        ((size - (hi - lo)) as f64 / 2.0 - lo as f64).div_euclid(2.0) as i32 * 2
    } else if lo < 0 {
        (margin - lo + 1).div_euclid(2) * 2
    } else {
        (size - margin - hi).div_euclid(2) * 2
    }
}

/// How the halves of the drawn picture, at `at` on an `out` picture, move over time: upper x and y, lower x and y.
/// `upper` and `lower`: what each half has, the lower one from its own top, `half` rows down. None: nothing moves.
pub fn moves(upper: &Boxes, lower: &Boxes, half: i32, at: (i32, i32), out: (u32, u32)) -> Option<[Vec<(f64, i32)>; 4]> {
    let mut all: Vec<(f64, usize, Option<[i32; 4]>)> = upper.iter().map(|b| (b.0, 0, b.1)).chain(lower.iter().map(|b| (b.0, 1, b.1))).collect();
    all.sort_by(|a, b| a.0.total_cmp(&b.0));
    let (w, h) = (out.0 as i32, out.1 as i32);
    let mut said: [Vec<(f64, i32)>; 4] = Default::default();
    for same in all.chunk_by(|a, b| a.0 == b.0) {
        let mut halves = [None; 2];
        for &(_, k, b) in same {
            halves[k] = b;
        }
        // cut in two by the halving: one thing
        if let [Some(u), Some(l)] = halves {
            if u[3] == half - 1 && l[1] == 0 {
                let both = [u[0].min(l[0]), u[1], u[2].max(l[2]), l[3] + half];
                halves = [Some(both), Some([both[0], both[1] - half, both[2], both[3] - half])];
            }
        }
        for (k, b) in halves.into_iter().enumerate() {
            let Some([x1, y1, x2, y2]) = b else { continue };
            let y = at.1 + k as i32 * half;
            let by = [shift(x1 + at.0, x2 + 1 + at.0, w, w / 40), shift(y1 + y, y2 + 1 + y, h, h / 40)];
            for (axis, v) in by.into_iter().enumerate() {
                let steps = &mut said[2 * k + axis];
                if steps.last().is_none_or(|s| s.1 != v) {
                    steps.push((same[0].0, v));
                }
            }
        }
    }
    said.iter().flatten().any(|s| s.1 != 0).then_some(said)
}

/// `base` plus the shift at time t, as an ffmpeg expression.
pub fn step(base: i32, steps: &[(f64, i32)]) -> String {
    let mut out = (base + steps.first().map_or(0, |s| s.1)).to_string();
    let mut terms: Vec<String> = steps.windows(2).map(|w| format!("gte(t,{:.6})*{}", w[1].0 - 0.00002, w[1].1 - w[0].1)).collect();
    // ffmpeg's expressions are slow to read, and fail beyond a depth: sums of sums
    while terms.len() > 20 {
        terms = terms.chunks(20).map(|g| format!("({})", g.join("+"))).collect();
    }
    if !terms.is_empty() {
        out += &format!("+({})", terms.join("+"));
    }
    out
}

/// Whether `transfer` is PQ or HLG.
pub fn is_hdr(transfer: Option<u8>) -> bool {
    matches!(transfer, Some(16 | 18))
}

/// The filters that turn picture subtitles' sRGB into BT.2020 with white at 203 nits.
pub fn hdr_filters(transfer: u8) -> String {
    let lut = |e: &str| format!("lutrgb=r='{e}':g='{e}':b='{e}'");
    let linear = r"if(lte(val/65535\,.04045)\,val/65535/12.92\,pow((val/65535+.055)/1.055\,2.4))";
    let out = if transfer == 18 {
        r"65535*if(lte(val/65535*.2650\,1/12)\,sqrt(3*val/65535*.2650)\,.17883277*log(12*val/65535*.2650-.28466892)+.55991073)"
    } else {
        r"65535*pow((.8359375+18.8515625*pow(val/65535*.0203\,.1593017578125))/(1+18.6875*pow(val/65535*.0203\,.1593017578125))\,78.84375)"
    };
    format!(
        "format=gbrap16,{},colorchannelmixer=.6274:.3293:.0433:0:.0691:.9195:.0114:0:.0164:.0880:.8956,{},",
        lut(&format!("65535*{linear}")),
        lut(out)
    )
}

/// The same for one colour.
pub fn hdr_rgb(rgb: [u8; 3], transfer: u8) -> [u8; 3] {
    let [r, g, b] = rgb.map(|v| {
        let v = v as f64 / 255.0;
        if v <= 0.04045 { v / 12.92 } else { ((v + 0.055) / 1.055).powf(2.4) }
    });
    let mixed = [0.6274 * r + 0.3293 * g + 0.0433 * b, 0.0691 * r + 0.9195 * g + 0.0114 * b, 0.0164 * r + 0.0880 * g + 0.8956 * b];
    mixed.map(|v| {
        let e = if transfer == 18 {
            let l = v * 0.2650;
            if l <= 1.0 / 12.0 { (3.0 * l).sqrt() } else { 0.17883277 * (12.0 * l - 0.28466892).ln() + 0.55991073 }
        } else {
            let p = (v * 0.0203).powf(0.1593017578125);
            ((0.8359375 + 18.8515625 * p) / (1.0 + 18.6875 * p)).powf(78.84375)
        };
        (e * 255.0).round().clamp(0.0, 255.0) as u8
    })
}

/// A 0xBBGGRR colour as ASS has it.
pub fn hdr_bgr(bgr: u32, transfer: u8) -> u32 {
    let [_, b, g, r] = bgr.to_be_bytes();
    let [r, g, b] = hdr_rgb([r, g, b], transfer);
    u32::from_be_bytes([0, b, g, r])
}

/// The colour of a style: &HAABBGGRR, &HBBGGRR or a number.
fn style_colour(field: &str, transfer: u8) -> Option<String> {
    let s = field.trim();
    let v = match s.strip_prefix("&H").or_else(|| s.strip_prefix("&h")) {
        Some(hex) => u32::from_str_radix(hex.trim_end_matches('&'), 16).ok()?,
        None => s.parse::<i64>().ok()? as u32,
    };
    Some(format!("&H{:08X}", v & 0xff00_0000 | hdr_bgr(v & 0xff_ffff, transfer)))
}

/// `line` with the colours its override tags set.
fn tag_colours(line: &str, transfer: u8) -> String {
    let (mut out, mut block) = (String::new(), false);
    let mut rest = line;
    while let Some(c) = rest.chars().next() {
        block = (block || c == '{') && c != '}';
        out.push(c);
        rest = &rest[c.len_utf8()..];
        if !block || c != '\\' {
            continue;
        }
        let tag = rest.strip_prefix(['1', '2', '3', '4']).unwrap_or(rest);
        let Some(value) = tag.strip_prefix('c') else { continue };
        let hex = value.trim_start_matches(['(', '&', 'H', 'h', ' ']);
        let len = hex.find(|c: char| !c.is_ascii_hexdigit()).unwrap_or(hex.len());
        let Ok(v) = u32::from_str_radix(&hex[..len], 16) else { continue };
        out += &rest[..rest.len() - hex.len()];
        out += &format!("{:06X}", hdr_bgr(v & 0xff_ffff, transfer));
        rest = &hex[len..];
    }
    out
}

/// A script with its colours changed for HDR. Its matrix is said to be none: the video's is used, exactly.
pub fn ass_colours(text: &str, transfer: u8) -> String {
    let eol = if text.contains("\r\n") { "\r\n" } else { "\n" };
    let matrix = format!("YCbCr Matrix: None{eol}");
    let said = text.lines().any(|l| l.starts_with("YCbCr Matrix:"));
    let (mut out, mut section, mut columns) = (String::new(), String::new(), vec![3, 4, 5, 6]);
    // an event whose style is unknown uses the one named Default, or else libass's own, at full white
    let default = {
        let (mut styles, mut name, mut found) = (false, 0, false);
        for line in text.lines() {
            let bare = line.trim_start_matches('\u{feff}');
            if bare.starts_with('[') {
                styles = bare.trim().to_ascii_lowercase().ends_with("styles]");
            } else if let Some(format) = line.strip_prefix("Format:").filter(|_| styles) {
                name = format.split(',').position(|x| x.trim().eq_ignore_ascii_case("Name")).unwrap_or(0);
            } else if let Some(style) = line.strip_prefix("Style:").filter(|_| styles) {
                found |= style.split(',').nth(name).is_some_and(|n| n.trim().trim_start_matches('*') == "Default");
            }
        }
        !found
    };
    for line in text.split_inclusive('\n') {
        let bare = line.trim_start_matches('\u{feff}');
        if bare.starts_with('[') {
            section = bare.trim().to_ascii_lowercase();
            out += line;
            if section == "[script info]" && !said {
                out += &matrix;
            }
            continue;
        }
        let styles = section.ends_with("styles]");
        if line.starts_with("YCbCr Matrix:") {
            out += &matrix;
        } else if let Some(format) = line.strip_prefix("Format:").filter(|_| styles) {
            let names = ["PrimaryColour", "SecondaryColour", "OutlineColour", "TertiaryColour", "BackColour"];
            columns = format.split(',').enumerate().filter(|(_, x)| names.iter().any(|n| n.eq_ignore_ascii_case(x.trim()))).map(|x| x.0).collect();
            out += line;
            if default {
                // libass's own style, in this file's column order
                let fields: Vec<String> = format.split(',').map(|x| {
                    let white = || style_colour("&H00FFFFFF", transfer).unwrap_or_default();
                    match x.trim().to_ascii_lowercase().as_str() {
                        "name" => "Default".into(),
                        "fontname" => "Arial".into(),
                        "fontsize" => "18".into(),
                        "primarycolour" | "secondarycolour" => white(),
                        "outlinecolour" | "tertiarycolour" => "&H00000000".into(),
                        "backcolour" => "&H80000000".into(),
                        "scalex" | "scaley" => "100".into(),
                        "borderstyle" | "encoding" => "1".into(),
                        "outline" | "alignment" => "2".into(),
                        "shadow" => "3".into(),
                        "marginl" | "marginr" | "marginv" => "20".into(),
                        _ => "0".into(),
                    }
                }).collect();
                out += &format!("Style: {}{eol}", fields.join(","));
            }
        } else if let Some(style) = line.strip_prefix("Style:").filter(|_| styles) {
            let body = style.trim_end_matches(['\r', '\n']);
            let fields: Vec<String> = body.split(',').enumerate().map(|(i, f)| {
                columns.contains(&i).then(|| style_colour(f, transfer)).flatten().unwrap_or_else(|| f.to_string())
            }).collect();
            out += &format!("Style:{}{}", fields.join(","), &style[body.len()..]);
        } else if line.starts_with("Dialogue:") {
            out += &tag_colours(line, transfer);
        } else {
            out += line;
        }
    }
    out
}

/// "h:mm:ss" and a fraction, in units of that fraction.
fn clock(text: &str) -> Option<u64> {
    let mut parts = text.trim().split([':', ',', '.']);
    let [h, m, s, f] = [parts.next()?, parts.next()?, parts.next()?, parts.next()?];
    let unit = 10u64.pow(f.len() as u32);
    Some(((h.parse::<u64>().ok()? * 60 + m.parse::<u64>().ok()?) * 60 + s.parse::<u64>().ok()?) * unit + f.parse::<u64>().ok()?)
}

/// SRT with the colours of its font tags changed, without the empty lines that would end a cue early. Also how many
/// cues have text. `ass`: the same cues as a script; where one has a place of its own, the SRT has lost it and kept
/// only its {\an5}, which alone would put it in the middle.
pub fn srt_colours(text: &str, ass: &str, transfer: u8) -> (String, usize) {
    // times in 1/100 s
    let placed: Vec<(u64, u64)> = ass.lines().filter(|l| l.starts_with("Dialogue:") && l.contains("\\pos(")).filter_map(|l| {
        let mut fields = l.split(',').skip(1);
        Some((clock(fields.next()?)?, clock(fields.next()?)?))
    }).collect();
    let lines: Vec<&str> = text.lines().collect();
    let mut unplace = false;
    let timed = |i: usize| lines.get(i).is_some_and(|l| l.contains(" --> "));
    let number = |i: usize| timed(i + 1) && lines[i].trim().parse::<u64>().is_ok();
    let (mut out, mut cues, mut empty) = (String::new(), 0, false);
    for (i, line) in lines.iter().enumerate() {
        let line = if unplace && !timed(i) && line.contains("{\\an5}") {
            unplace = false;
            line.replacen("{\\an5}", "", 1)
        } else {
            line.to_string()
        };
        if let Some((from, to)) = line.split_once(" --> ") {
            let cs = |x: &str| clock(x.split_whitespace().next()?);
            unplace = cs(from).zip(cs(to)).is_some_and(|(a, b)| placed.iter().any(|p| a.abs_diff(p.0 * 10) <= 10 && b.abs_diff(p.1 * 10) <= 10));
        }
        if number(i) || timed(i) {
            if number(i) || i == 0 || !number(i - 1) {
                out += "\n";
            }
            empty = timed(i);
        } else if line.trim().is_empty() {
            continue;
        } else if empty {
            (cues, empty) = (cues + 1, false);
        }
        let mut rest = line.as_str();
        while let Some((before, colour)) = rest.split_once("color=\"#") {
            out += before;
            out += "color=\"#";
            rest = colour;
            if let Some(v) = colour.get(..6).and_then(|x| u32::from_str_radix(x, 16).ok()) {
                let [_, r, g, b] = v.to_be_bytes();
                let [r, g, b] = hdr_rgb([r, g, b], transfer);
                out += &format!("{r:02x}{g:02x}{b:02x}");
                rest = &colour[6..];
            }
        }
        out += rest;
        out += "\n";
    }
    (out, cues)
}

/// The override tags of a line's text.
fn tags(text: &str) -> String {
    text.split('{').skip(1).filter_map(|x| x.split_once('}')).map(|x| x.0).collect()
}

/// Whether the line's place is its own: it stays on what it labels.
fn placed_by_itself(tags: &str) -> bool {
    let drawing = tags.split("\\p").skip(1).any(|x| x.starts_with(|c: char| ('1'..='9').contains(&c)));
    ["\\move(", "\\clip(", "\\iclip("].iter().any(|t| tags.contains(t)) || drawing
}

/// `text` with the numbers of its \pos tags changed by `moved`.
fn move_pos(text: &str, moved: impl Fn(f64, f64) -> (f64, f64)) -> String {
    let mut parts = text.split("\\pos(");
    let mut out = parts.next().unwrap_or("").to_string();
    for part in parts {
        out += "\\pos(";
        let said = part.split_once(')').and_then(|(inside, rest)| {
            let (x, y) = inside.split_once(',')?;
            Some((x.trim().parse().ok()?, y.trim().parse().ok()?, rest))
        });
        match said {
            Some((x, y, rest)) => {
                let (x, y) = moved(x, y);
                let short = |v: f64| (v * 1000.0).round() / 1000.0;
                out += &format!("{},{}){rest}", short(x), short(y));
            }
            None => out += part,
        }
    }
    out
}

/// A script for a cropped picture, in two: the signs, drawn on the `full` picture, and the other lines, drawn on the
/// cropped `out` one. None: no such lines.
pub fn split_ass(text: &str, full: (u32, u32, u32, u32), out: (u32, u32)) -> (Option<String>, Option<String>) {
    let (fw, fh, x, y) = full;
    let value = |name: &str| text.lines().find_map(|l| l.strip_prefix(name)?.strip_prefix(':')?.trim().parse::<u32>().ok()).filter(|&v| v > 0);
    // libass's own guesses
    let (rx, ry) = match (value("PlayResX"), value("PlayResY")) {
        (Some(x), Some(y)) => (x, y),
        (None, Some(1024)) | (Some(1280), None) => (1280, 1024),
        (None, Some(y)) => (y * 4 / 3, y),
        (Some(x), None) => (x, x * 3 / 4),
        (None, None) => (384, 288),
    };
    let scaled = |v: u32, out: u32, full: u32| (v as f64 * out as f64 / full as f64).round() as u32;
    let (top, bottom) = (y as f64 * ry as f64 / fh as f64, (y + out.1) as f64 * ry as f64 / fh as f64);
    let left = x as f64 * rx as f64 / fw as f64;
    let new_ry = scaled(ry, out.1, fh) as f64;
    let eol = if text.contains("\r\n") { "\r\n" } else { "\n" };
    let res =|x: u32, y: u32| format!("PlayResX: {x}{eol}PlayResY: {y}{eol}");
    let info = |l: &str| l.trim_start_matches('\u{feff}').trim().eq_ignore_ascii_case("[Script Info]");
    let (mut signs, mut lines) = (String::new(), String::new());
    if !text.lines().any(info) {
        signs = format!("[Script Info]{eol}{}", res(rx, ry));
        lines = format!("[Script Info]{eol}{}", res(scaled(rx, out.0, fw), scaled(ry, out.1, fh)));
    }
    let (mut n_signs, mut n_lines, mut events, mut fields) = (0, 0, false, 10);
    for line in text.split_inclusive('\n') {
        if line.starts_with('[') {
            events = line.trim().eq_ignore_ascii_case("[Events]");
        }
        if let Some(format) = line.strip_prefix("Format:").filter(|_| events) {
            fields = format.split(',').count();
        }
        if info(line) {
            signs += line;
            signs += &res(rx, ry);
            lines += line;
            lines += &res(scaled(rx, out.0, fw), scaled(ry, out.1, fh));
            continue;
        }
        if line.starts_with("PlayResX:") || line.starts_with("PlayResY:") {
            continue;
        }
        if let Some((name, v)) = line.split_once(':').filter(|x| matches!(x.0, "LayoutResX" | "LayoutResY")) {
            signs += line;
            let (out, full) = if name.ends_with('X') { (out.0, fw) } else { (out.1, fh) };
            match v.trim().parse() {
                Ok(v) => lines += &format!("{name}: {}{eol}", scaled(v, out, full)),
                Err(_) => lines += line,
            }
            continue;
        }
        let Some(said) = line.strip_prefix("Dialogue:") else {
            signs += line;
            lines += line;
            continue;
        };
        // the last field is the text, commas and all
        let body = said.splitn(fields, ',').nth(fields - 1).unwrap_or("");
        let tags = tags(body);
        let pos = tags.split_once("\\pos(").and_then(|x| x.1.split_once(')')?.0.split_once(',')?.1.trim().parse::<f64>().ok());
        // text above its anchor (1-3, and none) or below it (7-9) may hang into a bar the anchor is not in
        let an = tags.split("\\an").skip(1).find_map(|x| x.chars().next()?.to_digit(10)).unwrap_or(2);
        let cut = pos.filter(|_| !placed_by_itself(&tags)).and_then(|v| {
            let above = v < top || (top > 0.0 && an <= 3 && v < top + ry as f64 / 18.0);
            let below = v > bottom || (bottom < ry as f64 && an >= 7 && v > bottom - ry as f64 / 18.0);
            (above || below).then_some(below)
        });
        if let Some(below) = cut {
            // dialogue put in the black bar, which is gone: as far from the picture's edge as it was from the old one
            let moved = |x: f64, y: f64| (x - left, if below { new_ry - (ry as f64 - y) } else { y });
            lines += &format!("{}{}", &line[..line.len() - body.len()], move_pos(body, moved));
            n_lines += 1;
        } else if pos.is_some() || tags.contains("\\pos(") || placed_by_itself(&tags) {
            signs += line;
            n_signs += 1;
        } else {
            lines += line;
            n_lines += 1;
        }
    }
    ((n_signs > 0).then_some(signs), (n_lines > 0).then_some(lines))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_full_picture_is_around_the_output() {
        assert_eq!(full_picture((1920, 800), [0, 140, 0, 140], (1920, 800)), (1920, 1080, 0, 140));
        assert_eq!(full_picture((1920, 800), [0, 140, 0, 140], (1280, 534)), (1280, 720, 0, 94));
        assert_eq!(full_picture((300, 180), [20, 0, 0, 0], (300, 180)), (320, 180, 20, 0));
        assert_eq!(full_picture((640, 360), [0; 4], (1280, 720)), (1280, 720, 0, 0));
        assert_eq!(full_dar(None, (1280, 534), (1280, 720)), None);
        assert_eq!(full_dar(Some((64, 27)), (720, 432), (720, 576)), Some((16, 9)));
    }

    #[test]
    fn boxes_are_moved_into_the_picture() {
        let text = "frame:0    pts:1       pts_time:1\nlavfi.bbox.x1=10\nlavfi.bbox.x2=25\nlavfi.bbox.y1=80\nlavfi.bbox.y2=89\nlavfi.bbox.w=16\nlavfi.bbox.h=10\nframe:1    pts:2       pts_time:2\n";
        assert_eq!(parse_boxes(text), [(1.0, Some([10, 80, 25, 89])), (2.0, None)]);
        assert_eq!((shift(0, 10, 100, 4), shift(-8, 2, 100, 4), shift(95, 105, 100, 4), shift(96, 101, 100, 4)), (0, 12, -10, -6));
        // too big for the margins: centred
        assert_eq!(shift(-10, 90, 90, 4), 4);
        let one = |t, b| vec![(t, Some(b)), (t + 1.0, None)];
        // a 320x240 drawing over a 320x180 picture that starts 30 rows down
        let below = moves(&vec![], &one(1.0, [10, 95, 25, 104]), 120, (0, -30), (320, 180)).unwrap();
        assert_eq!(below, [vec![], vec![], vec![(1.0, 0)], vec![(1.0, -20)]]);
        assert!(moves(&one(1.0, [10, 40, 25, 49]), &vec![], 120, (0, -30), (320, 180)).is_none());
        // both halves of one thing move alike; two things apart do not
        let joined = moves(&one(1.0, [10, 0, 25, 119]), &one(1.0, [10, 0, 25, 9]), 120, (0, -30), (320, 180)).unwrap();
        assert_eq!((&joined[1], &joined[3]), (&vec![(1.0, 34)], &vec![(1.0, 34)]));
        let apart = moves(&one(1.0, [10, 10, 25, 19]), &one(1.0, [10, 100, 25, 109]), 120, (0, -30), (320, 180)).unwrap();
        assert_eq!((&apart[1], &apart[3]), (&vec![(1.0, 24)], &vec![(1.0, -24)]));
    }

    #[test]
    fn shifts_are_one_expression_over_time() {
        assert_eq!(step(5, &[]), "5");
        assert_eq!(step(-30, &[(1.0, 0), (3.0, -20), (5.0, 4)]), "-30+(gte(t,2.999980)*-20+gte(t,4.999980)*24)");
        let many: Vec<(f64, i32)> = (0..3001).map(|i| (i as f64, i % 2 * 2)).collect();
        let e = step(0, &many);
        // no sum has more than 20 parts
        let (mut parts, mut most) = (vec![1], 0);
        for c in e.chars() {
            match c {
                '(' => parts.push(1),
                ')' => most = most.max(parts.pop().unwrap()),
                // the comma of gte(t,x) is not a plus
                '+' => *parts.last_mut().unwrap() += 1,
                _ => {}
            }
        }
        assert_eq!((e.matches("gte").count(), most), (3000, 20));
    }

    #[test]
    fn colours_are_made_for_hdr() {
        assert_eq!(hdr_rgb([255; 3], 16), [0x94; 3]);
        assert_eq!(hdr_rgb([255; 3], 18), [0xbf; 3]);
        let red = hdr_rgb([255, 0, 0], 16);
        assert!(red.iter().zip([0x88u8, 0x54, 0x38]).all(|(&a, b)| a.abs_diff(b) <= 1), "{red:?}");
        let text = "[Script Info]\nYCbCr Matrix: TV.601\n[V4+ Styles]\nFormat: Name, PrimaryColour, SecondaryColour, OutlineColour, BackColour, Bold\n\
                    Style: D,&H00FFFFFF,&HFFFFFF,-1,&H80000000,0\n[Events]\nDialogue: 0,a {\\c&HFFFFFF&\\t(\\3c&HFFFFFF&)\\clip(1,2,3,4)\\1c}\\c&HFFFFFF&\n";
        let want = "[Script Info]\nYCbCr Matrix: None\n[V4+ Styles]\nFormat: Name, PrimaryColour, SecondaryColour, OutlineColour, BackColour, Bold\n\
                    Style: Default,&H00949494,&H00949494,&H00000000,&H80000000,0\nStyle: D,&H00949494,&H00949494,&HFF949494,&H80000000,0\n[Events]\nDialogue: 0,a {\\c&H949494&\\t(\\3c&H949494&)\\clip(1,2,3,4)\\1c}\\c&HFFFFFF&\n";
        assert_eq!(ass_colours(text, 16), want);
        let own = "[V4+ Styles]\nFormat: Name, PrimaryColour\nStyle: Default,&H00FFFFFF\n";
        assert_eq!(ass_colours(own, 16).matches("Style:").count(), 1);
        let tags = r"Dialogue: 0,{\cFFFFFF&\2c&FFFFFF&\3cHFFFFFF&\4c(&HFFFFFF&)\clip(1,2,3,4)}";
        let want_tags = r"Dialogue: 0,{\c949494&\2c&949494&\3cH949494&\4c(&H949494&)\clip(1,2,3,4)}";
        assert_eq!(tag_colours(tags, 16), want_tags);
        assert_eq!(ass_colours("[Script Info]\n", 16), "[Script Info]\nYCbCr Matrix: None\n");
        let srt = "1\n00:00:01,000 --> 00:00:02,000\n<font color=\"#ffffff\">a</font>\n\nb\n\n2\n00:00:03,000 --> 00:00:04,000\n\n\n";
        let want = "\n1\n00:00:01,000 --> 00:00:02,000\n<font color=\"#949494\">a</font>\nb\n\n2\n00:00:03,000 --> 00:00:04,000\n";
        assert_eq!(srt_colours(srt, "", 16), (want.to_string(), 1));
        // one cue had coordinates, the other asks for the middle itself
        let ass = "Dialogue: 0,0:00:01.00,0:00:02.00,Default,,0,0,0,,{\\an5}{\\pos(80,39)}a\nDialogue: 0,0:00:03.00,0:00:04.00,Default,,0,0,0,,{\\an5}b\n";
        let srt = "1\n00:00:01,004 --> 00:00:02,000\n{\\an5}a\n\n2\n00:00:03,000 --> 00:00:04,000\n{\\an5}b\n";
        let want = "\n1\n00:00:01,004 --> 00:00:02,000\na\n\n2\n00:00:03,000 --> 00:00:04,000\n{\\an5}b\n";
        assert_eq!(srt_colours(srt, ass, 16), (want.to_string(), 2));
    }

    #[test]
    fn a_cropped_script_is_split() {
        let head = "[Script Info]\nPlayResX: 320\nPlayResY: 180\nLayoutResY: 180\n[Events]\nFormat: Layer, Start, End, Style, Name, MarginL, MarginR, MarginV, Effect, Text\n";
        let line = |t: &str| format!("Dialogue: 0,0:00:01.00,0:00:02.00,D,,0,0,0,,{t}\n");
        let signs = [r"{\pos(10,90)}sign", r"{\move(1,2,3,4)}m", r"{\p1}m 0 0{\p0}", r"{\pos(10,175)\clip(1,2,3,4)}c"];
        let text = String::from(head) + &signs.map(line).concat() + &line(r"plain, {\pbo1}text") + &line(r"{\pos(10,175)\b1}low") + &line(r"{\pos(10,5)}high");
        // 20 rows taken off above and below
        let (got_signs, got_lines) = split_ass(&text, (320, 180, 0, 20), (320, 140));
        let header = |x: &str| head.replace("PlayResY: 180\n", x);
        let want = header("PlayResY: 180\n") + &signs.map(line).concat();
        assert_eq!(got_signs.unwrap(), want);
        let want = header("PlayResY: 140\n").replace("LayoutResY: 180", "LayoutResY: 140") + &line(r"plain, {\pbo1}text") + &line(r"{\pos(10,135)\b1}low") + &line(r"{\pos(10,5)}high");
        assert_eq!(got_lines.unwrap(), want);
        // 40 columns and 20 rows taken off each side: inside the picture, but the text hangs into a bar
        let hang = [r"{\pos(100,155)\an7}a", r"{\pos(100,25)}b", r"{\an4\pos(100,25)}c", r"{\an8\pos(100,25)}d", r"{\pos(100,155)}e"];
        let (got_signs, got_lines) = split_ass(&(String::from(head) + &hang.map(line).concat()), (400, 180, 40, 20), (320, 140));
        assert!(got_signs.unwrap().ends_with(&hang[2..].iter().map(|t| line(t)).collect::<String>()));
        assert!(got_lines.unwrap().ends_with(&[r"{\pos(68,115)\an7}a", r"{\pos(68,25)}b"].map(line).concat()));
        // nothing is cut above or below: nothing moves
        let (got_signs, got_lines) = split_ass(&(String::from(head) + &hang.map(line).concat()), (400, 180, 40, 0), (320, 180));
        assert!(got_signs.is_some() && got_lines.is_none());
        let (got_signs, got_lines) = split_ass("[Script Info]\n[Events]\n", (384, 288, 0, 0), (384, 200));
        assert!(got_signs.is_none() && got_lines.is_none());
        let (_, got) = split_ass(&format!("[Script Info]\n[Events]\n{}", line("a")), (384, 288, 0, 0), (384, 200));
        assert!(got.unwrap().starts_with("[Script Info]\nPlayResX: 384\nPlayResY: 200\n"));
    }
}
