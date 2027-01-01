// A text editor without any GUI: the text, the selection, the IME's marked range, undo and redo,
// and the keys' moves and deletes. One line for the text box (app/widgets/textbox.rs), many for the
// code box (app/widgets/codebox.rs).
//
// Derived from the text input of gpui's examples/input.rs.
// Copyright 2022 - 2025 Zed Industries, Inc. Licensed under the Apache License, Version 2.0
// (see LICENSE-APACHE next to Cargo.toml). Modified: the editor is split from its element,
// with undo and redo, words, a clean-up of the text after each edit and a single-line paste.
use std::ops::Range;
use std::path::PathBuf;

use unicode_segmentation::UnicodeSegmentation;

/// A pasted path loses its quotes (Explorer's "Copy as path"); anything else stays as typed.
pub fn clean_path(p: &str) -> &str {
    let t = p.trim();
    if t.chars().count() >= 2 && t.starts_with('"') && t.ends_with('"') {
        t[1..t.len() - 1].trim()
    } else {
        p
    }
}

/// The most undo steps kept.
const UNDO_LIMIT: usize = 100;
/// The most text kept in the undo steps of code, whatever their number.
const UNDO_BYTES: usize = 16 << 20;

#[derive(Clone, Debug, PartialEq)]
struct Snapshot {
    text: String,
    sel: Range<usize>,
    reversed: bool,
    origin: Option<PathBuf>,
}

/// What an edit is, for joining it to the one before: typing joins typing, a delete joins a delete.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Step {
    Type,
    Delete,
    Other,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Class {
    Space,
    Word,
    Punct,
}

fn class(g: &str) -> Class {
    match g.chars().next() {
        Some(c) if c.is_whitespace() => Class::Space,
        Some(c) if c.is_alphanumeric() || c == '_' => Class::Word,
        _ => Class::Punct,
    }
}

/// A paste or typed text on one line: the line breaks at its end go, the others become a space.
pub fn flatten(s: &str) -> String {
    s.trim_end_matches(['\r', '\n']).replace("\r\n", " ").replace(['\r', '\n'], " ")
}

/// The line breaks of code as "\n", without the BOM some editors write.
pub fn unix_lines(s: &str) -> String {
    s.strip_prefix('\u{feff}').unwrap_or(s).replace("\r\n", "\n").replace('\r', "\n")
}

fn as_is(s: &str) -> &str {
    s
}

pub struct Editor {
    text: String,
    sel: Range<usize>,
    reversed: bool,
    marked: Option<Range<usize>>,
    undo: Vec<Snapshot>,
    redo: Vec<Snapshot>,
    last: Option<Step>,
    compose: Option<Snapshot>, // the state before the IME composition in progress
    clean: fn(&str) -> &str,
    code: bool,            // many lines
    column: Option<usize>, // kept by the moves up and down
    pub origin: Option<PathBuf>, // code: the file the text is from, which undo brings back with it
}

impl Editor {
    /// `clean` is applied to the text after every edit (not while the IME has text marked).
    pub fn new(clean: fn(&str) -> &str) -> Editor {
        Editor {
            text: String::new(),
            sel: 0..0,
            reversed: false,
            marked: None,
            undo: vec![],
            redo: vec![],
            last: None,
            compose: None,
            clean,
            code: false,
            column: None,
            origin: None,
        }
    }

    /// An editor of many lines.
    pub fn code() -> Editor {
        Editor { code: true, ..Editor::new(as_is) }
    }

    /// What typed or pasted text becomes.
    fn fit(&self, s: &str) -> String {
        if self.code {
            unix_lines(s).replace('\t', "    ")
        } else {
            flatten(s)
        }
    }

    pub fn text(&self) -> &str {
        &self.text
    }

    pub fn selection(&self) -> Range<usize> {
        self.sel.clone()
    }

    pub fn reversed(&self) -> bool {
        self.reversed
    }

    pub fn marked(&self) -> Option<Range<usize>> {
        self.marked.clone()
    }

    /// The end of the selection that moves.
    pub fn cursor(&self) -> usize {
        if self.reversed {
            self.sel.start
        } else {
            self.sel.end
        }
    }

    pub fn selected_text(&self) -> &str {
        &self.text[self.sel.clone()]
    }

    /// The text set from outside: the cursor at the end, no history.
    pub fn set_text(&mut self, text: &str) {
        self.text = if self.code { unix_lines(text) } else { text.to_string() };
        self.sel = self.text.len()..self.text.len();
        self.column = None;
        self.reversed = false;
        self.marked = None;
        self.compose = None;
        self.undo.clear();
        self.redo.clear();
        self.last = None;
        self.origin = None;
    }

    fn snapshot(&self) -> Snapshot {
        Snapshot { text: self.text.clone(), sel: self.sel.clone(), reversed: self.reversed, origin: self.origin.clone() }
    }

    fn restore(&mut self, s: Snapshot) {
        self.text = s.text;
        self.sel = s.sel;
        self.reversed = s.reversed;
        self.origin = s.origin;
        self.marked = None;
        self.compose = None;
        self.column = None;
    }

    fn push_undo(&mut self, s: Snapshot) {
        self.undo.push(s);
        if self.code {
            let mut bytes: usize = self.undo.iter().map(|s| s.text.len()).sum();
            while bytes > UNDO_BYTES && self.undo.len() > 1 {
                bytes -= self.undo.remove(0).text.len();
            }
        } else if self.undo.len() > UNDO_LIMIT {
            self.undo.remove(0);
        }
        self.redo.clear();
    }

    /// Applies `clean` unless the IME has text marked; a changed text puts the cursor at its end.
    fn clean_up(&mut self) {
        if self.marked.is_some() {
            return;
        }
        let cleaned = (self.clean)(&self.text);
        if cleaned != self.text {
            self.text = cleaned.to_string();
            self.sel = self.text.len()..self.text.len();
            self.reversed = false;
        }
    }

    /// Replaces `range`, cleans the text up and records the step. Returns whether the text changed.
    fn edit(&mut self, range: Range<usize>, new: &str, step: Step) -> bool {
        let before = self.snapshot();
        let joins = self.last == Some(step) && (step == Step::Delete || (step == Step::Type && range.is_empty()));
        self.text.replace_range(range.clone(), new);
        let end = range.start + new.len();
        self.sel = end..end;
        self.reversed = false;
        self.marked = None;
        self.column = None;
        self.clean_up();
        if self.text == before.text {
            self.last = None;
            return false;
        }
        if !joins {
            self.push_undo(before);
        } else {
            self.redo.clear();
        }
        self.last = Some(step);
        true
    }

    // --- lines (split on "\n" only)

    pub fn line_start(&self, offset: usize) -> usize {
        self.text[..self.floor(offset)].rfind('\n').map_or(0, |i| i + 1)
    }

    pub fn line_end(&self, offset: usize) -> usize {
        let o = self.floor(offset);
        self.text[o..].find('\n').map_or(self.text.len(), |i| o + i)
    }

    /// Where graphemes and words are looked for: the line of `offset`, or all of a one-line text.
    fn span(&self, offset: usize) -> Range<usize> {
        if self.code {
            self.line_start(offset)..self.line_end(offset)
        } else {
            0..self.text.len()
        }
    }

    // --- graphemes and words

    fn prev_boundary(&self, offset: usize) -> usize {
        let s = self.span(offset);
        if offset == s.start {
            return offset.saturating_sub(1);
        }
        s.start + self.text[s.clone()].grapheme_indices(true).rev().find_map(|(i, _)| (s.start + i < offset).then_some(i)).unwrap_or(0)
    }

    fn next_boundary(&self, offset: usize) -> usize {
        let s = self.span(offset);
        if offset >= s.end {
            return (offset + 1).min(self.text.len());
        }
        self.text[s.clone()].grapheme_indices(true).find_map(|(i, _)| (s.start + i > offset).then_some(s.start + i)).unwrap_or(s.end)
    }

    /// The start of the word before `offset`: the spaces, then the run of one kind of characters.
    fn word_start(&self, offset: usize) -> usize {
        let line = self.span(offset).start;
        if offset == line {
            return offset.saturating_sub(1);
        }
        let gs: Vec<(usize, &str)> = self.text[line..offset].grapheme_indices(true).map(|(i, g)| (line + i, g)).collect();
        let mut at = gs.len();
        while at > 0 && class(gs[at - 1].1) == Class::Space {
            at -= 1;
        }
        if at > 0 {
            let k = class(gs[at - 1].1);
            while at > 0 && class(gs[at - 1].1) == k {
                at -= 1;
            }
        }
        gs.get(at).map_or(offset, |g| g.0)
    }

    /// The start of the next word after `offset`: the rest of the run, then the spaces.
    fn word_end(&self, offset: usize) -> usize {
        let end = self.span(offset).end;
        if offset >= end {
            return (offset + 1).min(self.text.len());
        }
        let gs: Vec<(usize, &str)> = self.text[offset..end].grapheme_indices(true).map(|(i, g)| (offset + i, g)).collect();
        let mut at = 0;
        if let Some(g) = gs.first() {
            let k = class(g.1);
            while at < gs.len() && class(gs[at].1) == k {
                at += 1;
            }
        }
        while at < gs.len() && class(gs[at].1) == Class::Space {
            at += 1;
        }
        gs.get(at).map_or(end, |g| g.0)
    }

    /// The word (or the run of spaces) around `offset`, for a double click.
    pub fn word_at(&self, offset: usize) -> Range<usize> {
        let line = self.span(offset);
        let gs: Vec<(usize, &str)> = self.text[line.clone()].grapheme_indices(true).map(|(i, g)| (line.start + i, g)).collect();
        if gs.is_empty() {
            return line.start..line.start;
        }
        let at = gs.iter().rposition(|(i, _)| *i <= offset).unwrap_or(0);
        let k = class(gs[at].1);
        let (mut a, mut b) = (at, at + 1);
        while a > 0 && class(gs[a - 1].1) == k {
            a -= 1;
        }
        while b < gs.len() && class(gs[b].1) == k {
            b += 1;
        }
        gs[a].0..gs.get(b).map_or(line.end, |g| g.0)
    }

    // --- moves (they end the typing step)

    /// `offset` inside the text and on a character boundary (rounded down).
    fn floor(&self, offset: usize) -> usize {
        let mut o = offset.min(self.text.len());
        while !self.text.is_char_boundary(o) {
            o -= 1;
        }
        o
    }

    pub fn move_to(&mut self, offset: usize) {
        let o = self.floor(offset);
        self.sel = o..o;
        self.reversed = false;
        self.column = None;
        self.last = None;
    }

    /// Moves the end of the selection that moves; the other end stays.
    pub fn select_to(&mut self, offset: usize) {
        let o = self.floor(offset);
        if self.reversed {
            self.sel.start = o;
        } else {
            self.sel.end = o;
        }
        if self.sel.end < self.sel.start {
            self.reversed = !self.reversed;
            self.sel = self.sel.end..self.sel.start;
        }
        self.column = None;
        self.last = None;
    }

    fn go(&mut self, offset: usize, select: bool) {
        if select {
            self.select_to(offset);
        } else {
            self.move_to(offset);
        }
    }

    pub fn left(&mut self, select: bool) {
        if !select && !self.sel.is_empty() {
            self.move_to(self.sel.start);
        } else {
            self.go(self.prev_boundary(self.cursor()), select);
        }
    }

    pub fn right(&mut self, select: bool) {
        if !select && !self.sel.is_empty() {
            self.move_to(self.sel.end);
        } else {
            self.go(self.next_boundary(self.cursor()), select);
        }
    }

    pub fn word_left(&mut self, select: bool) {
        self.go(self.word_start(self.cursor()), select);
    }

    pub fn word_right(&mut self, select: bool) {
        self.go(self.word_end(self.cursor()), select);
    }

    pub fn home(&mut self, select: bool) {
        self.go(self.span(self.cursor()).start, select);
    }

    pub fn end(&mut self, select: bool) {
        self.go(self.span(self.cursor()).end, select);
    }

    /// Up (negative) or down by `lines`, keeping the column; past the first or last line, to its end.
    pub fn vertical(&mut self, lines: isize, select: bool) {
        let cursor = self.cursor();
        let mut start = self.line_start(cursor);
        let column = self.column.unwrap_or_else(|| self.text[start..cursor].graphemes(true).count());
        let mut moved = false;
        for _ in 0..lines.unsigned_abs() {
            if lines < 0 {
                if start == 0 {
                    break;
                }
                start = self.line_start(start - 1);
            } else {
                let end = self.line_end(start);
                if end == self.text.len() {
                    break;
                }
                start = end + 1;
            }
            moved = true;
        }
        let to = if moved {
            let line = &self.text[start..self.line_end(start)];
            start + line.grapheme_indices(true).nth(column).map_or(line.len(), |g| g.0)
        } else if lines < 0 {
            0
        } else {
            self.text.len()
        };
        self.go(to, select);
        self.column = Some(column);
    }

    /// The line around `offset` with its break, for a triple click.
    pub fn select_line(&mut self, offset: usize) {
        self.select_range(self.line_start(offset)..(self.line_end(offset) + 1).min(self.text.len()));
    }

    /// Selects the next (or previous) match of `query`, ignoring case and going around the end.
    pub fn find(&mut self, query: &str, forward: bool) -> bool {
        let query: Vec<char> = query.chars().collect();
        if query.is_empty() {
            return false;
        }
        let at = |start: usize| {
            let mut chars = self.text[start..].char_indices();
            let mut end = start;
            for q in &query {
                let (i, c) = chars.next()?;
                if !c.to_lowercase().eq(q.to_lowercase()) {
                    return None;
                }
                end = start + i + c.len_utf8();
            }
            Some(start..end)
        };
        let starts = || self.text.char_indices().map(|c| c.0);
        let found = if forward {
            starts().filter(|&i| i >= self.sel.end).find_map(at).or_else(|| starts().find_map(at))
        } else {
            starts().rev().filter(|&i| i < self.sel.start).find_map(at).or_else(|| starts().rev().find_map(at))
        };
        let Some(found) = found else { return false };
        self.select_range(found);
        true
    }

    pub fn select_all(&mut self) {
        self.sel = 0..self.text.len();
        self.reversed = false;
        self.column = None;
        self.last = None;
    }

    pub fn select_range(&mut self, r: Range<usize>) {
        let (a, b) = (self.floor(r.start), self.floor(r.end));
        self.sel = a.min(b)..a.max(b);
        self.reversed = false;
        self.column = None;
        self.last = None;
    }

    // --- edits; each returns whether the text changed

    /// Typed text replaces the selection (the text box takes typing through `replace`; tests use this).
    #[cfg(test)]
    pub fn insert(&mut self, s: &str) -> bool {
        self.replace(None, s)
    }

    /// A paste is one step of its own.
    pub fn paste(&mut self, s: &str) -> bool {
        if self.marked.is_some() {
            return false;
        }
        let new = self.fit(s);
        self.edit(self.sel.clone(), &new, Step::Other)
    }

    /// All the text replaced in one undo step, the cursor at the start.
    pub fn replace_all(&mut self, text: &str) -> bool {
        if self.marked.is_some() {
            return false;
        }
        let new = if self.code { unix_lines(text) } else { flatten(text) };
        let changed = self.edit(0..self.text.len(), &new, Step::Other);
        if changed {
            self.move_to(0);
        }
        changed
    }

    /// Enter in code: the line's indent again, and 4 more after a ":".
    pub fn newline(&mut self) -> bool {
        if !self.code || self.marked.is_some() {
            return false;
        }
        let head = &self.text[self.line_start(self.sel.start)..self.sel.start];
        let mut new = String::from("\n");
        new.extend(head.chars().take_while(|c| matches!(c, ' ' | '\t')));
        if head.trim_end().ends_with(':') {
            new.push_str("    ");
        }
        self.edit(self.sel.clone(), &new, Step::Other)
    }

    /// Tab in code: 4 spaces, or the selected lines indented.
    pub fn tab(&mut self) -> bool {
        if !self.code || self.marked.is_some() {
            return false;
        }
        if self.sel.is_empty() {
            return self.edit(self.sel.clone(), "    ", Step::Other);
        }
        self.shift_lines(false)
    }

    /// Shift+Tab in code: the lines of the cursor or the selection, one step back.
    pub fn outdent(&mut self) -> bool {
        self.code && self.marked.is_none() && self.shift_lines(true)
    }

    fn shift_lines(&mut self, out: bool) -> bool {
        let (sel, reversed) = (self.sel.clone(), self.reversed);
        let first = self.line_start(sel.start);
        // a selection that ends at a line's start does not take that line
        let ends_before = !sel.is_empty() && self.line_start(sel.end) == sel.end;
        let end = self.line_end(if ends_before { sel.end - 1 } else { sel.end });
        let mut new = String::new();
        let mut to = [sel.start, sel.end];
        let mut at = first;
        for (i, line) in self.text[first..end].split('\n').enumerate() {
            let cut = match out {
                false => 0,
                true if line.starts_with('\t') => 1,
                true => (line.len() - line.trim_start_matches(' ').len()).min(4),
            };
            let add = if out || line.is_empty() { 0 } else { 4 };
            if i > 0 {
                new.push('\n');
            }
            new.push_str(&"    "[..add]);
            new.push_str(&line[cut..]);
            for (to, old) in to.iter_mut().zip([sel.start, sel.end]) {
                if old > at + line.len() {
                    *to = *to + add - cut;
                } else if old >= at {
                    // a selection from the line's start keeps the new indent inside it
                    let column = old - at;
                    *to = *to + if column > 0 { add } else { 0 } - cut.min(column);
                }
            }
            at += line.len() + 1;
        }
        if new == self.text[first..end] {
            return false;
        }
        self.edit(first..end, &new, Step::Other);
        self.sel = to[0]..to[1];
        self.reversed = reversed;
        true
    }

    /// Removes the selection (a cut).
    pub fn delete_selection(&mut self) -> bool {
        if self.sel.is_empty() || self.marked.is_some() {
            return false;
        }
        self.edit(self.sel.clone(), "", Step::Other)
    }

    fn delete_to(&mut self, other: usize) -> bool {
        if self.marked.is_some() {
            return false;
        }
        if !self.sel.is_empty() {
            return self.edit(self.sel.clone(), "", Step::Delete);
        }
        let c = self.cursor();
        let r = other.min(c)..other.max(c);
        !r.is_empty() && self.edit(r, "", Step::Delete)
    }

    pub fn backspace(&mut self) -> bool {
        self.delete_to(self.prev_boundary(self.cursor()))
    }

    pub fn delete(&mut self) -> bool {
        self.delete_to(self.next_boundary(self.cursor()))
    }

    pub fn delete_word_back(&mut self) -> bool {
        self.delete_to(self.word_start(self.cursor()))
    }

    pub fn delete_word_forward(&mut self) -> bool {
        self.delete_to(self.word_end(self.cursor()))
    }

    pub fn undo(&mut self) -> bool {
        if self.marked.is_some() {
            return false;
        }
        let Some(prev) = self.undo.pop() else { return false };
        let now = self.snapshot();
        self.redo.push(now);
        self.restore(prev);
        self.last = None;
        true
    }

    pub fn redo(&mut self) -> bool {
        if self.marked.is_some() {
            return false;
        }
        let Some(next) = self.redo.pop() else { return false };
        let now = self.snapshot();
        self.undo.push(now);
        self.restore(next);
        self.last = None;
        true
    }

    // --- the IME's view (UTF-16 offsets)

    pub fn offset_to_utf16(&self, offset: usize) -> usize {
        self.text[..offset.min(self.text.len())].encode_utf16().count()
    }

    pub fn offset_from_utf16(&self, offset: usize) -> usize {
        let (mut utf8, mut utf16) = (0, 0);
        for ch in self.text.chars() {
            if utf16 >= offset {
                break;
            }
            utf16 += ch.len_utf16();
            utf8 += ch.len_utf8();
        }
        utf8
    }

    pub fn range_to_utf16(&self, r: &Range<usize>) -> Range<usize> {
        self.offset_to_utf16(r.start)..self.offset_to_utf16(r.end)
    }

    pub fn range_from_utf16(&self, r: &Range<usize>) -> Range<usize> {
        let (a, b) = (self.offset_from_utf16(r.start), self.offset_from_utf16(r.end));
        a.min(b)..a.max(b)
    }

    pub fn len_utf16(&self) -> usize {
        self.text.encode_utf16().count()
    }

    pub fn set_selection_utf16(&mut self, r: Range<usize>) {
        self.sel = self.range_from_utf16(&r);
        self.reversed = false;
        self.column = None;
        self.last = None;
    }

    /// The composition ended: all of it is one undo step.
    fn finish_compose(&mut self) {
        if let Some(base) = self.compose.take() {
            if base.text != self.text {
                self.push_undo(base);
            }
        }
        self.last = None;
    }

    /// The IME replaces `range` (UTF-16; default the marked text, else the selection) and, when
    /// text was marked, commits it.
    pub fn replace(&mut self, range: Option<Range<usize>>, s: &str) -> bool {
        let range = range.map(|r| self.range_from_utf16(&r)).or(self.marked.clone()).unwrap_or(self.sel.clone());
        let flat = self.fit(s);
        if self.marked.is_none() {
            return self.edit(range, &flat, Step::Type);
        }
        let before = self.compose.as_ref().map_or_else(|| self.text.clone(), |b| b.text.clone());
        self.text.replace_range(range.clone(), &flat);
        let end = range.start + flat.len();
        self.sel = end..end;
        self.reversed = false;
        self.marked = None;
        self.clean_up();
        self.finish_compose();
        self.text != before
    }

    /// The IME's composition: `s` replaces `range` and stays marked; `select` (UTF-16, inside `s`)
    /// is the selection in it. The text is left alone by the clean-up until it is committed.
    pub fn replace_and_mark(&mut self, range: Option<Range<usize>>, s: &str, select: Option<Range<usize>>) {
        let range = range.map(|r| self.range_from_utf16(&r)).or(self.marked.clone()).unwrap_or(self.sel.clone());
        if self.compose.is_none() {
            self.compose = Some(self.snapshot());
        }
        self.column = None;
        let flat = self.fit(s);
        self.text.replace_range(range.clone(), &flat);
        self.marked = (!flat.is_empty()).then(|| range.start..range.start + flat.len());
        let start16 = self.offset_to_utf16(range.start);
        let len16 = flat.encode_utf16().count();
        self.sel = select
            .map(|r| self.range_from_utf16(&(start16 + r.start.min(len16)..start16 + r.end.min(len16))))
            .unwrap_or(range.start + flat.len()..range.start + flat.len());
        self.reversed = false;
        if self.marked.is_none() {
            self.clean_up();
            self.finish_compose();
        }
    }

    /// The IME keeps its marked text as it is.
    pub fn unmark(&mut self) {
        if self.marked.take().is_some() {
            self.clean_up();
            self.finish_compose();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn same(s: &str) -> &str {
        s
    }

    fn unquote(s: &str) -> &str {
        clean_path(s)
    }

    fn typed(e: &mut Editor, s: &str) {
        for ch in s.chars() {
            e.insert(&ch.to_string());
        }
    }

    #[test]
    fn typing_is_one_undo_step() {
        let mut e = Editor::new(same);
        typed(&mut e, "hello");
        assert_eq!(e.text(), "hello");
        assert!(e.undo());
        assert_eq!((e.text(), e.cursor()), ("", 0));
        assert!(!e.undo());
        assert!(e.redo());
        assert_eq!((e.text(), e.cursor()), ("hello", 5));
        assert!(!e.redo());
    }

    #[test]
    fn a_move_ends_the_step() {
        let mut e = Editor::new(same);
        typed(&mut e, "ab");
        e.left(false);
        typed(&mut e, "X");
        assert_eq!(e.text(), "aXb");
        e.undo();
        assert_eq!(e.text(), "ab");
        e.undo();
        assert_eq!(e.text(), "");
    }

    #[test]
    fn consecutive_deletes_are_one_step() {
        let mut e = Editor::new(same);
        e.set_text("abcdef");
        e.backspace();
        e.backspace();
        e.backspace();
        assert_eq!(e.text(), "abc");
        e.undo();
        assert_eq!(e.text(), "abcdef");
        // Delete keys join each other too, but not a typing in between
        e.move_to(0);
        e.delete();
        e.delete();
        typed(&mut e, "Z");
        e.delete();
        assert_eq!(e.text(), "Zdef");
        e.undo();
        assert_eq!(e.text(), "Zcdef");
        e.undo();
        assert_eq!(e.text(), "cdef");
        e.undo();
        assert_eq!(e.text(), "abcdef");
    }

    #[test]
    fn a_paste_is_a_step_of_its_own() {
        let mut e = Editor::new(same);
        typed(&mut e, "ab");
        e.paste("XY");
        typed(&mut e, "cd");
        assert_eq!(e.text(), "abXYcd");
        e.undo();
        assert_eq!(e.text(), "abXY");
        e.undo();
        assert_eq!(e.text(), "ab");
        e.redo();
        e.redo();
        assert_eq!(e.text(), "abXYcd");
        // two pastes are two steps
        e.paste("1");
        e.paste("2");
        e.undo();
        assert_eq!(e.text(), "abXYcd1");
    }

    #[test]
    fn a_new_edit_drops_the_redo_steps() {
        let mut e = Editor::new(same);
        typed(&mut e, "abc");
        e.undo();
        typed(&mut e, "z");
        assert!(!e.redo());
        assert_eq!(e.text(), "z");
    }

    #[test]
    fn the_history_is_limited() {
        let mut e = Editor::new(same);
        for i in 0..150 {
            e.paste(&i.to_string());
        }
        let mut n = 0;
        while e.undo() {
            n += 1;
        }
        assert_eq!(n, 100);
    }

    #[test]
    fn set_text_clears_the_history() {
        let mut e = Editor::new(same);
        typed(&mut e, "abc");
        e.set_text("xyz");
        assert_eq!((e.text(), e.cursor(), e.selection()), ("xyz", 3, 3..3));
        assert!(!e.undo() && !e.redo());
        typed(&mut e, "!");
        e.undo();
        assert_eq!(e.text(), "xyz");
    }

    #[test]
    fn paste_flattens_the_lines() {
        assert_eq!(flatten("a\r\nb\nc\rd\r\n\r\n"), "a b c d");
        assert_eq!(flatten("\n\n"), "");
        assert_eq!(flatten("x"), "x");
        let mut e = Editor::new(same);
        e.paste("C:\\a\r\nb.mkv\r\n");
        assert_eq!(e.text(), "C:\\a b.mkv");
        // a line break typed (Enter) adds nothing
        assert!(!e.insert("\r"));
    }

    #[test]
    fn the_clean_up_is_part_of_the_step() {
        let mut e = Editor::new(unquote);
        e.paste("\"C:\\a b\\x.mkv\"");
        assert_eq!(e.text(), "C:\\a b\\x.mkv");
        assert_eq!(e.cursor(), e.text().len());
        assert!(e.undo());
        assert_eq!(e.text(), "");
        assert!(e.redo());
        assert_eq!(e.text(), "C:\\a b\\x.mkv");
        // typed quotes: the closing one makes the clean-up fire
        let mut e = Editor::new(unquote);
        typed(&mut e, "\"ab\"");
        assert_eq!(e.text(), "ab");
        e.undo();
        assert_eq!(e.text(), "");
    }

    #[test]
    fn the_clean_up_leaves_an_unchanged_cursor() {
        let mut e = Editor::new(unquote);
        e.set_text("abcd");
        e.move_to(1);
        e.insert("X");
        assert_eq!((e.text(), e.cursor()), ("aXbcd", 2));
    }

    #[test]
    fn graphemes_move_whole() {
        let mut e = Editor::new(same);
        // ç as c + combining cedilla, a ZWJ family, a flag, Japanese
        e.set_text("c\u{327}a👨‍👩‍👧🇵🇹日本");
        let steps = [0, 3, 4, 4 + "👨‍👩‍👧".len(), 4 + "👨‍👩‍👧".len() + "🇵🇹".len(), 0, 0];
        e.home(false);
        assert_eq!(e.cursor(), steps[0]);
        for want in &steps[1..5] {
            e.right(false);
            assert_eq!(e.cursor(), *want);
        }
        e.right(false);
        e.right(false);
        assert_eq!(e.cursor(), e.text().len());
        e.left(false);
        e.left(false);
        assert_eq!(e.cursor(), steps[4]);
        // one backspace takes the whole family
        e.move_to(steps[3]);
        e.backspace();
        assert_eq!(e.text(), "c\u{327}a🇵🇹日本");
        e.move_to(1);
        e.move_to(3);
        e.backspace();
        assert_eq!(e.text(), "a🇵🇹日本");
        e.move_to(0);
        e.delete();
        assert_eq!(e.text(), "🇵🇹日本");
    }

    #[test]
    fn selection_extends_and_flips() {
        let mut e = Editor::new(same);
        e.set_text("abcdef");
        e.move_to(3);
        e.left(true);
        e.left(true);
        assert_eq!((e.selection(), e.reversed(), e.cursor()), (1..3, true, 1));
        e.right(true);
        e.right(true);
        e.right(true);
        assert_eq!((e.selection(), e.reversed(), e.cursor()), (3..4, false, 4));
        // without shift an arrow collapses to that side
        e.left(false);
        assert_eq!(e.selection(), 3..3);
        e.select_all();
        e.right(false);
        assert_eq!(e.selection(), 6..6);
        e.select_all();
        e.left(false);
        assert_eq!(e.selection(), 0..0);
        e.end(true);
        assert_eq!(e.selection(), 0..6);
        e.home(true);
        assert_eq!(e.selection(), 0..0);
    }

    #[test]
    fn backspace_and_delete_with_a_selection() {
        let mut e = Editor::new(same);
        e.set_text("abcdef");
        e.select_range(1..4);
        assert!(e.backspace());
        assert_eq!((e.text(), e.cursor()), ("aef", 1));
        e.select_range(0..1);
        assert!(e.delete());
        assert_eq!(e.text(), "ef");
        e.home(false);
        assert!(!e.backspace(), "nothing before the start");
        e.end(false);
        assert!(!e.delete(), "nothing after the end");
        e.select_range(0..1);
        assert_eq!(e.selected_text(), "e");
        assert!(e.delete_selection());
        assert!(!e.delete_selection());
        assert_eq!(e.text(), "f");
    }

    #[test]
    fn typing_over_a_selection_replaces_it() {
        let mut e = Editor::new(same);
        typed(&mut e, "abc");
        e.select_all();
        typed(&mut e, "xy");
        assert_eq!(e.text(), "xy");
        e.undo();
        assert_eq!(e.text(), "abc");
    }

    #[test]
    fn word_moves_land_on_word_starts() {
        let mut e = Editor::new(same);
        e.set_text("ab cd  ef");
        e.home(false);
        e.word_right(false);
        assert_eq!(e.cursor(), 3);
        e.word_right(false);
        assert_eq!(e.cursor(), 7);
        e.word_right(false);
        assert_eq!(e.cursor(), 9);
        e.word_left(false);
        assert_eq!(e.cursor(), 7);
        e.word_left(false);
        assert_eq!(e.cursor(), 3);
        e.word_left(false);
        assert_eq!(e.cursor(), 0);
        // punctuation is a run of its own
        e.set_text("a\\\\b.mkv");
        e.home(false);
        e.word_right(false);
        assert_eq!(e.cursor(), 1);
        e.word_right(false);
        assert_eq!(e.cursor(), 3);
        // with shift it selects, and Japanese counts as word characters
        e.set_text("日本語 テキスト");
        e.home(false);
        e.word_right(true);
        assert_eq!(e.selected_text(), "日本語 ");
    }

    #[test]
    fn word_deletes() {
        let mut e = Editor::new(same);
        e.set_text("ab cd ef");
        assert!(e.delete_word_back());
        assert_eq!(e.text(), "ab cd ");
        assert!(e.delete_word_back());
        assert_eq!(e.text(), "ab ");
        e.home(false);
        assert!(e.delete_word_forward());
        assert_eq!(e.text(), "");
        assert!(!e.delete_word_forward());
        assert!(!e.delete_word_back());
        // the two deletes backwards joined into one undo step; the one after the move is its own
        e.undo();
        assert_eq!(e.text(), "ab ");
        e.undo();
        assert_eq!(e.text(), "ab cd ef");
    }

    #[test]
    fn the_word_under_a_click() {
        let mut e = Editor::new(same);
        e.set_text("ab  cd.mkv");
        assert_eq!(e.word_at(0), 0..2);
        assert_eq!(e.word_at(2), 2..4, "a run of spaces");
        assert_eq!(e.word_at(5), 4..6);
        assert_eq!(e.word_at(6), 6..7, "the dot");
        assert_eq!(e.word_at(10), 7..10, "the end of the text");
        e.set_text("");
        assert_eq!(e.word_at(0), 0..0);
        e.set_text("日本 語");
        assert_eq!(e.word_at(1), 0..6);
    }

    #[test]
    fn utf16_offsets_count_pairs() {
        let mut e = Editor::new(same);
        e.set_text("aç😀日");
        // bytes: a 0, ç 1..3, 😀 3..7, 日 7..10; UTF-16: a 0, ç 1, 😀 2..4, 日 4
        assert_eq!(e.len_utf16(), 5);
        assert_eq!([0, 1, 3, 7, 10].map(|b| e.offset_to_utf16(b)), [0, 1, 2, 4, 5]);
        assert_eq!([0, 1, 2, 4, 5].map(|u| e.offset_from_utf16(u)), [0, 1, 3, 7, 10]);
        assert_eq!(e.range_to_utf16(&(1..7)), 1..4);
        assert_eq!(e.range_from_utf16(&(1..4)), 1..7);
        // inside a pair: rounds up to the next character
        assert_eq!(e.offset_from_utf16(3), 7);
        e.set_selection_utf16(2..4);
        assert_eq!(e.selected_text(), "😀");
    }

    #[test]
    fn a_composition_is_one_step_added_when_it_ends() {
        let mut e = Editor::new(same);
        typed(&mut e, "ab");
        e.replace_and_mark(None, "に", None);
        assert_eq!((e.text(), e.marked()), ("abに", Some(2..5)));
        e.replace_and_mark(None, "にほ", Some(1..2));
        assert_eq!(e.marked(), Some(2..8));
        assert_eq!(e.selection(), 5..8);
        e.replace_and_mark(None, "日本", Some(2..2));
        assert_eq!(e.selection(), 8..8);
        // the history is not touched while composing
        assert_eq!(e.undo.len(), 1);
        assert!(!e.undo(), "no undo while text is marked");
        e.replace(None, "日本");
        assert_eq!((e.text(), e.marked(), e.cursor()), ("ab日本", None, 8));
        assert_eq!(e.undo.len(), 2);
        e.undo();
        assert_eq!(e.text(), "ab");
        e.redo();
        assert_eq!(e.text(), "ab日本");
    }

    #[test]
    fn a_composition_can_be_kept_or_cancelled() {
        let mut e = Editor::new(same);
        e.replace_and_mark(None, "é", None);
        e.unmark();
        assert_eq!((e.text(), e.marked()), ("é", None));
        e.undo();
        assert_eq!(e.text(), "");
        // cancelled: the text goes and nothing is left to undo
        e.replace_and_mark(None, "x", None);
        e.replace_and_mark(None, "", None);
        assert_eq!((e.text(), e.marked()), ("", None));
        assert!(!e.undo());
    }

    #[test]
    fn the_clean_up_waits_for_the_composition() {
        let mut e = Editor::new(unquote);
        e.replace_and_mark(None, "\"ab\"", None);
        assert_eq!(e.text(), "\"ab\"");
        e.replace(None, "\"ab\"");
        assert_eq!(e.text(), "ab");
        e.undo();
        assert_eq!(e.text(), "");
    }

    #[test]
    fn utf16_replacement_ranges() {
        let mut e = Editor::new(same);
        e.set_text("a😀b");
        assert!(e.replace(Some(1..3), "x"));
        assert_eq!(e.text(), "axb");
        e.replace_and_mark(Some(0..1), "AA", None);
        assert_eq!(e.text(), "AAxb");
        e.unmark();
        assert_eq!(e.text(), "AAxb");
    }

    #[test]
    fn a_kept_composition_stays_when_typing_goes_on_elsewhere() {
        let mut e = Editor::new(same);
        typed(&mut e, "ab");
        e.replace_and_mark(None, "に", None);
        e.unmark();
        e.move_to(0);
        typed(&mut e, "X");
        assert_eq!(e.text(), "Xabに");
        assert_eq!(e.marked(), None);
    }

    #[test]
    fn utf16_ranges_come_out_ordered() {
        let mut e = Editor::new(same);
        e.set_text("aç😀日");
        assert_eq!(e.range_from_utf16(&(4..1)), 1..7);
        e.set_selection_utf16(4..2);
        assert_eq!(e.selected_text(), "😀");
        assert_eq!(e.range_from_utf16(&(40..90)), 10..10);
    }

    #[test]
    fn offsets_are_clamped_to_characters_and_length() {
        let mut e = Editor::new(same);
        e.set_text("aç😀日");
        // inside ç (1..3), inside 😀 (3..7), past the end
        e.move_to(2);
        assert_eq!(e.selection(), 1..1);
        e.move_to(5);
        assert_eq!(e.selection(), 3..3);
        e.move_to(99);
        assert_eq!(e.selection(), 10..10);
        e.move_to(0);
        e.select_to(4);
        assert_eq!(e.selection(), 0..3);
        e.select_range(6..2);
        assert_eq!(e.selection(), 1..3);
        e.select_range(8..99);
        assert_eq!(e.selection(), 7..10);
        e.insert("z");
        assert_eq!(e.text(), "aç😀z");
    }

    fn code(text: &str) -> Editor {
        let mut e = Editor::code();
        e.set_text(text);
        e.move_to(0);
        e
    }

    #[test]
    fn undo_brings_back_the_file_the_text_was_from() {
        let mut e = Editor::code();
        e.set_text("rows");
        assert!(e.replace_all("a file"));
        e.origin = Some("a.vpy".into());
        typed(&mut e, " edited");
        e.undo();
        assert_eq!(e.origin, Some("a.vpy".into()));
        e.undo();
        assert_eq!((e.text(), e.origin.as_deref()), ("rows", None));
        e.redo();
        assert_eq!((e.text(), e.origin.clone()), ("a file", Some("a.vpy".into())));
    }

    #[test]
    fn code_keeps_its_lines() {
        let mut e = Editor::code();
        e.paste("a\r\nb\rc\n\td\n");
        assert_eq!(e.text(), "a\nb\nc\n    d\n");
        typed(&mut e, "x\ty");
        assert_eq!(e.text(), "a\nb\nc\n    d\nx    y");
        // a text set from outside keeps its tabs
        e.set_text("\u{feff}a\r\n\tb");
        assert_eq!(e.text(), "a\n\tb");
        e.replace_and_mark(None, "\nに", None);
        e.replace(None, "\n日");
        assert_eq!(e.text(), "a\n\tb\n日");
    }

    #[test]
    fn home_end_and_the_boundaries_stay_on_the_line() {
        let mut e = code("ab cd\n\n  ef");
        e.move_to(3);
        e.end(false);
        assert_eq!(e.cursor(), 5);
        e.home(false);
        assert_eq!(e.cursor(), 0);
        e.move_to(8);
        e.home(true);
        assert_eq!(e.selection(), 7..8);
        // words and graphemes cross a line break as one step
        e.move_to(5);
        e.word_right(false);
        assert_eq!(e.cursor(), 6);
        e.word_right(false);
        assert_eq!(e.cursor(), 7);
        e.word_right(false);
        assert_eq!(e.cursor(), 9);
        e.move_to(7);
        e.word_left(false);
        assert_eq!(e.cursor(), 6);
        e.left(false);
        assert_eq!(e.cursor(), 5);
        e.right(false);
        e.right(false);
        assert_eq!(e.cursor(), 7);
        assert_eq!(e.word_at(1), 0..2);
        assert_eq!(e.word_at(6), 6..6, "an empty line");
        e.select_line(1);
        assert_eq!(e.selected_text(), "ab cd\n");
        e.select_line(9);
        assert_eq!(e.selected_text(), "  ef");
    }

    #[test]
    fn up_and_down_keep_the_column() {
        let mut e = code("abcdef\nab\n日本語テキスト");
        e.move_to(4);
        e.vertical(1, false);
        assert_eq!(e.cursor(), 9, "the end of a shorter line");
        e.vertical(1, false);
        assert_eq!(e.cursor(), 10 + 4 * 3);
        e.vertical(1, false);
        assert_eq!(e.cursor(), e.text().len());
        e.vertical(-2, false);
        assert_eq!(e.cursor(), 4);
        e.vertical(-1, false);
        assert_eq!(e.cursor(), 0);
        e.vertical(9, true);
        assert_eq!(e.selection(), 0..10 + 4 * 3, "the column is still the one from before");
        // a move to the side forgets the column
        e.move_to(9);
        e.vertical(-1, false);
        assert_eq!(e.cursor(), 2);
    }

    #[test]
    fn enter_copies_the_indent() {
        let mut e = code("    if x:");
        e.end(false);
        assert!(e.newline());
        assert_eq!(e.text(), "    if x:\n        ");
        typed(&mut e, "y");
        e.newline();
        assert_eq!(e.text(), "    if x:\n        y\n        ");
        e.move_to(2);
        e.newline();
        assert!(e.text().starts_with("  \n    if x:"), "only the indent before the cursor");
        assert!(!Editor::new(same).newline());
    }

    #[test]
    fn tab_indents_the_selected_lines() {
        let mut e = code("a\n\nbb\ncc");
        e.tab();
        assert_eq!((e.text(), e.cursor()), ("    a\n\nbb\ncc", 4));
        e.undo();
        // up to the start of the last line, which stays; the empty one too
        e.select_range(0..6);
        assert!(e.tab());
        assert_eq!(e.text(), "    a\n\n    bb\ncc");
        assert_eq!(e.selected_text(), "    a\n\n    bb\n");
        assert!(e.outdent());
        assert_eq!((e.text(), e.selection()), ("a\n\nbb\ncc", 0..6));
        assert!(!e.outdent());
        e.undo();
        assert_eq!(e.text(), "    a\n\n    bb\ncc");
        let mut e = code("\ta\n  b");
        e.move_to(2);
        e.select_to(5);
        e.outdent();
        assert_eq!((e.text(), e.selection()), ("a\nb", 1..2));
    }

    #[test]
    fn find_ignores_case_and_goes_around() {
        let mut e = code("Clip = clip\nCLIP ção");
        for want in [0..4, 7..11, 12..16, 0..4] {
            assert!(e.find("clip", true));
            assert_eq!(e.selection(), want);
        }
        assert!(e.find("clip", false));
        assert_eq!(e.selection(), 12..16);
        assert!(e.find("ÇÃ", true));
        assert_eq!(e.selected_text(), "çã");
        assert!(!e.find("nothing", true) && !e.find("", true));
    }

    #[test]
    fn replace_all_is_one_step() {
        let mut e = code("old");
        assert!(e.replace_all("new\r\n\ttext"));
        assert_eq!((e.text(), e.cursor()), ("new\n\ttext", 0));
        assert!(!e.replace_all("new\n\ttext"));
        e.undo();
        assert_eq!(e.text(), "old");
    }

    #[test]
    fn the_history_of_code_is_limited_by_bytes() {
        let mut e = code("");
        for _ in 0..150 {
            e.paste("x");
        }
        assert_eq!(e.undo.len(), 150);
        e.set_text(&"a".repeat(5 << 20));
        for _ in 0..6 {
            e.paste("x");
        }
        assert_eq!(e.undo.len(), 3);
    }
}
