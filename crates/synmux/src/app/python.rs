// Python colouring for the code box: a line at a time, with the string a line starts inside. Not a parser:
// what it does not know is plain text.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Plain,
    Comment,
    String,
    Number,
    Keyword,
    Call, // a name before "("
}

/// What a line starts in.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum State {
    #[default]
    Code,
    /// A string of this quote left open: triple, or ended by a "\".
    Str { quote: char, triple: bool },
}

const KEYWORDS: [&str; 35] = [
    "False", "None", "True", "and", "as", "assert", "async", "await", "break", "class", "continue", "def", "del", "elif", "else",
    "except", "finally", "for", "from", "global", "if", "import", "in", "is", "lambda", "nonlocal", "not", "or", "pass", "raise",
    "return", "try", "while", "with", "yield",
];

const PREFIXES: [&str; 8] = ["r", "u", "f", "b", "br", "rb", "fr", "rf"];

fn word(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

/// The length of the rest of a string's body with its closing quotes, and what comes after the line.
fn body(s: &str, quote: char, triple: bool) -> (usize, State) {
    let close = [quote as u8; 3];
    let close = &close[..if triple { 3 } else { 1 }];
    let mut chars = s.char_indices();
    while let Some((i, c)) = chars.next() {
        // raw strings too: a "\" keeps the quote after it from closing
        if c == '\\' {
            if chars.next().is_none() {
                return (s.len(), State::Str { quote, triple });
            }
        } else if s.as_bytes()[i..].starts_with(close) {
            return (i + close.len(), State::Code);
        }
    }
    (s.len(), if triple { State::Str { quote, triple } } else { State::Code })
}

/// A string from its opening quote.
fn string(s: &str) -> (usize, State) {
    let quote = if s.starts_with('"') { '"' } else { '\'' };
    let triple = s.as_bytes().starts_with(&[quote as u8; 3]);
    let open = if triple { 3 } else { 1 };
    let (len, state) = body(&s[open..], quote, triple);
    (open + len, state)
}

fn number(s: &str) -> usize {
    let hex = s.starts_with("0x") || s.starts_with("0X");
    let mut last = ' ';
    s.find(|c: char| {
        let more = word(c) || c == '.' || (!hex && matches!(c, '+' | '-') && matches!(last, 'e' | 'E'));
        last = c;
        !more
    })
    .unwrap_or(s.len())
}

/// The runs of one line (bytes and kind, adding up to its length) and what the next line starts in.
pub fn line(text: &str, mut state: State) -> (Vec<(usize, Kind)>, State) {
    let mut runs: Vec<(usize, Kind)> = vec![];
    let mut at = 0;
    while at < text.len() {
        let rest = &text[at..];
        let c = rest.chars().next().unwrap_or_default();
        let (len, kind) = if let State::Str { quote, triple } = state {
            let (len, next) = body(rest, quote, triple);
            state = next;
            (len, Kind::String)
        } else if c == '#' {
            (rest.len(), Kind::Comment)
        } else if c == '"' || c == '\'' {
            let (len, next) = string(rest);
            state = next;
            (len, Kind::String)
        } else if c.is_ascii_digit() || (c == '.' && rest[1..].starts_with(|d: char| d.is_ascii_digit())) {
            (number(rest), Kind::Number)
        } else if word(c) {
            let len = rest.find(|c| !word(c)).unwrap_or(rest.len());
            let (name, after) = rest.split_at(len);
            if after.starts_with(['"', '\'']) && PREFIXES.iter().any(|p| name.eq_ignore_ascii_case(p)) {
                let (quoted, next) = string(after);
                state = next;
                (len + quoted, Kind::String)
            } else if KEYWORDS.contains(&name) {
                (len, Kind::Keyword)
            } else if after.trim_start().starts_with('(') {
                (len, Kind::Call)
            } else {
                (len, Kind::Plain)
            }
        } else {
            (c.len_utf8(), Kind::Plain)
        };
        match runs.last_mut() {
            Some(run) if run.1 == kind => run.0 += len,
            _ => runs.push((len, kind)),
        }
        at += len;
    }
    // an empty line inside a string: a one-quote string ends with its line
    if text.is_empty() && matches!(state, State::Str { triple: false, .. }) {
        state = State::Code;
    }
    (runs, state)
}

#[cfg(test)]
mod tests {
    use super::*;
    use Kind::*;

    /// The pieces that are not plain; checks that the runs add up.
    fn marked(text: &str, state: State) -> (Vec<(&str, Kind)>, State) {
        let (runs, next) = line(text, state);
        assert_eq!(runs.iter().map(|r| r.0).sum::<usize>(), text.len(), "{text}");
        let mut at = 0;
        let mut out = vec![];
        for (len, kind) in runs {
            if kind != Plain {
                out.push((&text[at..at + len], kind));
            }
            at += len;
        }
        (out, next)
    }

    fn of(text: &str) -> Vec<(&str, Kind)> {
        marked(text, State::Code).0
    }

    #[test]
    fn words_numbers_calls_and_comments() {
        assert_eq!(of("def f(x): return x  # done \"q\""), [("def", Keyword), ("f", Call), ("return", Keyword), ("# done \"q\"", Comment)]);
        assert_eq!(of("clip = core.std.Crop (clip, 2, .5, 1e-3, 0x1F)-1"), [
            ("Crop", Call), ("2", Number), (".5", Number), ("1e-3", Number), ("0x1F", Number), ("1", Number),
        ]);
        assert_eq!(of("x1 = 0xe-1"), [("0xe", Number), ("1", Number)]);
        assert_eq!(of("iffy.in_ = None"), [("None", Keyword)]);
    }

    #[test]
    fn strings_with_prefixes_and_escapes() {
        assert_eq!(of(r#"a = f"x {y}" + rb'\'#' + R"c:\\" + "é日 #""#), [
            (r#"f"x {y}""#, String), (r#"rb'\'#'"#, String), (r#"R"c:\\""#, String), (r#""é日 #""#, String),
        ]);
        assert_eq!(of("ação(é) 日 = ''"), [("ação", Call), ("''", String)]);
        assert_eq!(of("fx'a'"), [("'a'", String)]);
    }

    #[test]
    fn triple_strings_go_over_lines() {
        let open = State::Str { quote: '"', triple: true };
        let (got, state) = marked("x = \"\"\"one", State::Code);
        assert_eq!((got, state), (vec![("\"\"\"one", String)], open));
        assert_eq!(marked("", open), (vec![], open));
        assert_eq!(marked("two ' \" # \\\"\"\"", open), (vec![("two ' \" # \\\"\"\"", String)], open));
        assert_eq!(marked("end\"\"\" if 1", open), (vec![("end\"\"\"", String), ("if", Keyword), ("1", Number)], State::Code));
    }

    #[test]
    fn an_unfinished_string_ends_with_its_line() {
        assert_eq!(marked("a = 'no end # x", State::Code), (vec![("'no end # x", String)], State::Code));
        let goes_on = State::Str { quote: '\'', triple: false };
        assert_eq!(marked("'more \\", State::Code), (vec![("'more \\", String)], goes_on));
        assert_eq!(marked("done' or", goes_on), (vec![("done'", String), ("or", Keyword)], State::Code));
        assert_eq!(marked("", goes_on), (vec![], State::Code));
        for odd in ["\"", "'''", "\\", "f'", "1.", "é\"日", "((", "\t#"] {
            marked(odd, State::Code);
        }
    }
}
