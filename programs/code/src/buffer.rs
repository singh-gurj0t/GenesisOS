//! The text being edited: the text itself, where each line starts, the
//! cursor and selection, and undo and redo as a list of edits (what was
//! taken out and put in where), so a big file isn't copied for every step.

use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;
use core::ops::Range;

/// The most bytes of undo history kept.
const UNDO_BYTES: usize = 32 << 20;
const UNDO_STEPS: usize = 2000;

/// One change: `removed` taken out at `at`, `inserted` put in its place,
/// and the selection (cursor, anchor) before and after.
#[derive(Clone)]
struct Edit {
    at: usize,
    removed: String,
    inserted: String,
    before: (usize, usize),
    after: (usize, usize),
}

impl Edit {
    fn size(&self) -> usize {
        self.removed.len() + self.inserted.len() + 64
    }
}

pub struct Buffer {
    text: String,
    /// Where each line starts (the first is 0).
    lines: Vec<usize>,
    pub cursor: usize,
    pub anchor: usize,
    /// Goes up with every change.
    version: u64,
    undo: Vec<Edit>,
    redo: Vec<Edit>,
    undo_bytes: usize,
    /// The last edit was typing, which more typing may join.
    typing: bool,
    /// The first line any change since the last call to `take_changed`
    /// touched (for the colouring to redo from there).
    changed_from: Option<usize>,
}

impl Buffer {
    pub fn new(text: String) -> Buffer {
        let mut buffer = Buffer { text, lines: vec![0], cursor: 0, anchor: 0, version: 0, undo: Vec::new(), redo: Vec::new(), undo_bytes: 0, typing: false, changed_from: Some(0) };
        buffer.lines = line_starts(&buffer.text);
        buffer
    }

    pub fn text(&self) -> &str {
        &self.text
    }

    pub fn version(&self) -> u64 {
        self.version
    }

    pub fn line_count(&self) -> usize {
        self.lines.len()
    }

    /// Where line `line` starts, and where it ends (before its line break).
    pub fn line_range(&self, line: usize) -> Range<usize> {
        let start = self.lines[line];
        let end = self.lines.get(line + 1).map_or(self.text.len(), |&next| next - 1);
        start..end
    }

    pub fn line_text(&self, line: usize) -> &str {
        &self.text[self.line_range(line)]
    }

    /// The line the byte at `position` is in.
    pub fn line_of(&self, position: usize) -> usize {
        self.lines.partition_point(|&start| start <= position).saturating_sub(1)
    }

    pub fn selection(&self) -> Range<usize> {
        self.cursor.min(self.anchor)..self.cursor.max(self.anchor)
    }

    pub fn selected(&self) -> &str {
        &self.text[self.selection()]
    }

    /// The first line changed since this was last asked.
    pub fn take_changed(&mut self) -> Option<usize> {
        self.changed_from.take()
    }

    /// The nearest character boundary at or before `position`.
    pub fn boundary(&self, mut position: usize) -> usize {
        position = position.min(self.text.len());
        while !self.text.is_char_boundary(position) {
            position -= 1;
        }
        position
    }

    pub fn previous(&self, position: usize) -> usize {
        self.text[..position].char_indices().next_back().map_or(0, |(i, _)| i)
    }

    pub fn next(&self, position: usize) -> usize {
        self.text[position..].chars().next().map_or(position, |c| position + c.len_utf8())
    }

    /// Moves the cursor; with `extend`, the selection follows it.
    pub fn move_to(&mut self, position: usize, extend: bool) {
        self.cursor = self.boundary(position);
        if !extend {
            self.anchor = self.cursor;
        }
        self.typing = false;
    }

    pub fn select(&mut self, range: Range<usize>) {
        self.anchor = self.boundary(range.start);
        self.cursor = self.boundary(range.end);
        self.typing = false;
    }

    /// Replaces `range` with `text`, leaving the cursor after it. `typing`
    /// edits next to each other become one undo step.
    pub fn replace(&mut self, range: Range<usize>, text: &str, typing: bool) {
        let range = self.boundary(range.start)..self.boundary(range.end);
        let before = (self.cursor, self.anchor);
        let after = range.start + text.len();
        let joins = typing
            && self.typing
            && self.redo.is_empty()
            && self.undo.last().is_some_and(|last| last.removed.is_empty() && range.is_empty() && last.at + last.inserted.len() == range.start && !text.contains('\n'));
        if joins {
            let last = self.undo.last_mut().unwrap_or_else(|| unreachable!());
            last.inserted.push_str(text);
            last.after = (after, after);
            self.undo_bytes += text.len();
        } else {
            self.push_undo(Edit { at: range.start, removed: String::from(&self.text[range.clone()]), inserted: String::from(text), before, after: (after, after) });
        }
        self.redo.clear();
        self.apply(range, text);
        (self.cursor, self.anchor) = (after, after);
        self.typing = typing;
    }

    /// Replaces the selection with `text`.
    pub fn insert(&mut self, text: &str, typing: bool) {
        let selection = self.selection();
        self.replace(selection, text, typing);
    }

    /// Several replacements (ranges in order, not overlapping) as one undo
    /// step, then the selection given (in the new text).
    pub fn replace_many(&mut self, edits: &[(Range<usize>, String)], select: (usize, usize)) {
        if edits.is_empty() {
            return;
        }
        // One edit covering them all: from the first change to the last.
        let start = edits[0].0.start;
        let end = edits[edits.len() - 1].0.end;
        let mut inserted = String::new();
        let mut last = start;
        for (range, text) in edits {
            inserted.push_str(&self.text[last..range.start]);
            inserted.push_str(text);
            last = range.end;
        }
        let before = (self.cursor, self.anchor);
        self.push_undo(Edit { at: start, removed: String::from(&self.text[start..end]), inserted: inserted.clone(), before, after: select });
        self.redo.clear();
        self.apply(start..end, &inserted);
        (self.cursor, self.anchor) = (self.boundary(select.0), self.boundary(select.1));
        self.typing = false;
    }

    fn push_undo(&mut self, edit: Edit) {
        self.undo_bytes += edit.size();
        self.undo.push(edit);
        while self.undo.len() > 1 && (self.undo.len() > UNDO_STEPS || self.undo_bytes > UNDO_BYTES) {
            let old = self.undo.remove(0);
            self.undo_bytes -= old.size();
        }
    }

    /// Changes the text and the line starts.
    fn apply(&mut self, range: Range<usize>, text: &str) {
        let first = self.line_of(range.start);
        // Line starts inside the removed part go; the inserted text's are
        // added; the rest move.
        let gone_from = first + 1;
        let gone_to = self.lines.partition_point(|&s| s <= range.end);
        let added: Vec<usize> = text.match_indices('\n').map(|(i, _)| range.start + i + 1).collect();
        let shift = text.len() as isize - range.len() as isize;
        self.lines.splice(gone_from..gone_to.max(gone_from), added);
        let moved_from = gone_from + text.matches('\n').count();
        for start in &mut self.lines[moved_from..] {
            *start = start.wrapping_add_signed(shift);
        }
        self.text.replace_range(range, text);
        self.version += 1;
        self.changed_from = Some(self.changed_from.map_or(first, |f| f.min(first)));
    }

    pub fn undo(&mut self) -> bool {
        let Some(edit) = self.undo.pop() else { return false };
        self.undo_bytes -= edit.size();
        self.apply(edit.at..edit.at + edit.inserted.len(), &edit.removed);
        (self.cursor, self.anchor) = edit.before;
        self.typing = false;
        self.redo.push(edit);
        true
    }

    pub fn redo(&mut self) -> bool {
        let Some(edit) = self.redo.pop() else { return false };
        self.apply(edit.at..edit.at + edit.removed.len(), &edit.inserted);
        (self.cursor, self.anchor) = edit.after;
        self.typing = false;
        self.undo_bytes += edit.size();
        self.undo.push(edit);
        true
    }

    /// The word (letters, digits, underscores) around `position`.
    pub fn word_at(&self, position: usize) -> Range<usize> {
        let is_word = |c: char| c.is_alphanumeric() || c == '_';
        let start = self.text[..position].rfind(|c: char| !is_word(c)).map_or(0, |i| i + 1);
        let end = self.text[position..].find(|c: char| !is_word(c)).map_or(self.text.len(), |i| position + i);
        start..end
    }

    /// The start of the word before `position` (or of the run of other
    /// characters there), as Ctrl+Left goes; a line break is a stop.
    pub fn word_left(&self, position: usize) -> usize {
        let mut chars = self.text[..position].char_indices().rev().peekable();
        if chars.peek().is_some_and(|&(_, c)| c == '\n') {
            return position - 1;
        }
        while chars.peek().is_some_and(|&(_, c)| c == ' ' || c == '\t') {
            chars.next();
        }
        let Some(&(i, first)) = chars.peek() else { return 0 };
        if first == '\n' {
            return i + 1;
        }
        let kind = class(first);
        let mut start = i;
        for (i, c) in chars {
            if class(c) != kind || c == '\n' {
                break;
            }
            start = i;
        }
        start
    }

    /// The end of the word after `position`, as Ctrl+Right goes.
    pub fn word_right(&self, position: usize) -> usize {
        let rest = &self.text[position..];
        if rest.starts_with('\n') {
            return position + 1;
        }
        let mut chars = rest.char_indices().peekable();
        while chars.peek().is_some_and(|&(_, c)| c == ' ' || c == '\t') {
            chars.next();
        }
        let Some(&(_, first)) = chars.peek() else { return self.text.len() };
        if first == '\n' {
            return position + chars.peek().map_or(0, |&(i, _)| i);
        }
        let kind = class(first);
        for (i, c) in chars {
            if class(c) != kind || c == '\n' {
                return position + i;
            }
        }
        self.text.len()
    }
}

/// Words, spaces and the rest, for moving by words.
fn class(c: char) -> u8 {
    if c.is_alphanumeric() || c == '_' {
        1
    } else if c.is_whitespace() {
        0
    } else {
        2
    }
}

fn line_starts(text: &str) -> Vec<usize> {
    let mut lines = vec![0];
    lines.extend(text.match_indices('\n').map(|(i, _)| i + 1));
    lines
}

#[cfg(test)]
mod tests {
    use super::*;

    fn check(b: &Buffer) {
        assert_eq!(b.lines, line_starts(&b.text), "line starts for {:?}", b.text);
    }

    #[test]
    fn edits_keep_line_starts() {
        let mut b = Buffer::new(String::from("one\ntwo\nthree"));
        b.replace(4..7, "2\n2b", false);
        check(&b);
        assert_eq!(b.text(), "one\n2\n2b\nthree");
        b.replace(0..9, "", false);
        check(&b);
        b.replace(5..5, "\n\nend\n", false);
        check(&b);
        b.undo();
        b.undo();
        b.undo();
        assert_eq!(b.text(), "one\ntwo\nthree");
        check(&b);
        b.redo();
        assert_eq!(b.text(), "one\n2\n2b\nthree");
        check(&b);
    }

    #[test]
    fn typing_joins_one_undo_step() {
        let mut b = Buffer::new(String::new());
        for c in ["a", "b", "c"] {
            b.insert(c, true);
        }
        b.insert("\n", false);
        b.insert("d", true);
        assert_eq!(b.text(), "abc\nd");
        b.undo();
        assert_eq!(b.text(), "abc\n");
        b.undo();
        b.undo();
        assert_eq!(b.text(), "");
        assert_eq!(b.line_count(), 1);
    }

    #[test]
    fn many_at_once() {
        let mut b = Buffer::new(String::from("a\nb\nc"));
        b.replace_many(&[(0..0, String::from("// ")), (2..2, String::from("// ")), (4..4, String::from("// "))], (0, 0));
        assert_eq!(b.text(), "// a\n// b\n// c");
        check(&b);
        b.undo();
        assert_eq!(b.text(), "a\nb\nc");
    }

    #[test]
    fn words() {
        let b = Buffer::new(String::from("let x = foo_bar(1);"));
        assert_eq!(b.word_right(0), 3);
        assert_eq!(b.word_right(3), 5);
        assert_eq!(b.word_left(15), 8);
        assert_eq!(b.word_at(10), 8..15);
    }
}
