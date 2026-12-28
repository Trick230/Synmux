// A single-line text editor without any GUI: the text, the selection, the IME's marked range,
// undo and redo, and the keys' moves and deletes. The text box (app/widgets/textbox.rs) draws it.
//
// Derived from the text input of gpui's examples/input.rs.
// Copyright 2022 - 2025 Zed Industries, Inc. Licensed under the Apache License, Version 2.0
// (see LICENSE-APACHE next to Cargo.toml). Modified: the editor is split from its element,
// with undo and redo, words, a clean-up of the text after each edit and a single-line paste.
use std::ops::Range;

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

#[derive(Clone, Debug, PartialEq)]
struct Snapshot {
    text: String,
    sel: Range<usize>,
    reversed: bool,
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
        self.text = text.to_string();
        self.sel = text.len()..text.len();
        self.reversed = false;
        self.marked = None;
        self.compose = None;
        self.undo.clear();
        self.redo.clear();
        self.last = None;
    }

    fn snapshot(&self) -> Snapshot {
        Snapshot { text: self.text.clone(), sel: self.sel.clone(), reversed: self.reversed }
    }

    fn restore(&mut self, s: Snapshot) {
        self.text = s.text;
        self.sel = s.sel;
        self.reversed = s.reversed;
        self.marked = None;
        self.compose = None;
    }

    fn push_undo(&mut self, s: Snapshot) {
        self.undo.push(s);
        if self.undo.len() > UNDO_LIMIT {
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

    // --- graphemes and words

    fn prev_boundary(&self, offset: usize) -> usize {
        self.text.grapheme_indices(true).rev().find_map(|(i, _)| (i < offset).then_some(i)).unwrap_or(0)
    }

    fn next_boundary(&self, offset: usize) -> usize {
        self.text.grapheme_indices(true).find_map(|(i, _)| (i > offset).then_some(i)).unwrap_or(self.text.len())
    }

    /// The start of the word before `offset`: the spaces, then the run of one kind of characters.
    fn word_start(&self, offset: usize) -> usize {
        let gs: Vec<(usize, &str)> = self.text.grapheme_indices(true).filter(|(i, _)| *i < offset).collect();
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
        let gs: Vec<(usize, &str)> = self.text.grapheme_indices(true).filter(|(i, _)| *i >= offset).collect();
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
        gs.get(at).map_or(self.text.len(), |g| g.0)
    }

    /// The word (or the run of spaces) around `offset`, for a double click.
    pub fn word_at(&self, offset: usize) -> Range<usize> {
        let gs: Vec<(usize, &str)> = self.text.grapheme_indices(true).collect();
        if gs.is_empty() {
            return 0..0;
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
        gs[a].0..gs.get(b).map_or(self.text.len(), |g| g.0)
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
        self.go(0, select);
    }

    pub fn end(&mut self, select: bool) {
        self.go(self.text.len(), select);
    }

    pub fn select_all(&mut self) {
        self.sel = 0..self.text.len();
        self.reversed = false;
        self.last = None;
    }

    pub fn select_range(&mut self, r: Range<usize>) {
        let (a, b) = (self.floor(r.start), self.floor(r.end));
        self.sel = a.min(b)..a.max(b);
        self.reversed = false;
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
        self.edit(self.sel.clone(), &flatten(s), Step::Other)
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
        let flat = flatten(s);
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
        let flat = flatten(s);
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
}
