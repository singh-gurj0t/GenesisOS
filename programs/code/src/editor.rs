//! The editing view: lines with numbers, coloured by language, a cursor and
//! selection, and what the keys and the mouse do to them.

use alloc::string::String;
use alloc::vec::Vec;
use core::ops::Range;

use code::buffer::Buffer;
use code::syntax::{self, Family, Kind, Lang, Span, State};
use genesis::gui::{Color, Key, Window, fonts, keys};
use genesis::ui::Rect;

/// Columns a tab reaches to.
pub const TAB: usize = 4;

/// How the file indents: with tabs, or so many spaces.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Indent {
    pub tabs: bool,
    pub width: usize,
}

impl Indent {
    /// The indent most of `text`'s lines use.
    /// (The widest of 2, 4 and 8 spaces that nearly every indented line
    /// is a whole number of: comments' odd indents don't count for much.)
    pub fn detect(text: &str) -> Indent {
        let (mut tabs, mut spaces) = (0, 0);
        let mut fits = [0usize; 3];
        for line in text.lines().take(2000) {
            if line.starts_with('\t') {
                tabs += 1;
            } else if line.starts_with(' ') {
                let n = line.len() - line.trim_start_matches(' ').len();
                if line[n..].starts_with('*') || line[n..].is_empty() {
                    continue; // inside a /* comment */, or blank
                }
                spaces += 1;
                for (fit, width) in fits.iter_mut().zip([2, 4, 8]) {
                    if n % width == 0 {
                        *fit += 1;
                    }
                }
            }
        }
        if tabs > spaces {
            return Indent { tabs: true, width: TAB };
        }
        let best = fits[0].max(1);
        let width = [8, 4, 2].into_iter().zip(fits.iter().rev()).find(|&(_, &fit)| fit * 10 >= best * 9).map_or(4, |(w, _)| w);
        Indent { tabs: false, width: if spaces == 0 { 4 } else { width } }
    }

    pub fn text(&self) -> String {
        if self.tabs { String::from("\t") } else { " ".repeat(self.width) }
    }
}

/// The colours the editor draws with.
#[derive(Clone, Copy)]
pub struct Colors {
    pub background: Color,
    pub gutter: Color,
    pub number: Color,
    pub number_current: Color,
    pub current_line: Color,
    pub selection: Color,
    pub found: Color,
    pub caret: Color,
    pub bracket: Color,
    kinds: [Color; 12],
}

impl Colors {
    pub fn new(p: &genesis::ui::theme::Palette) -> Colors {
        let dark = p.text.0 > 128;
        let kinds = if dark {
            [
                p.text,               // Plain
                Color(198, 146, 240), // Keyword
                Color(102, 200, 214), // Type
                Color(120, 172, 255), // Function
                Color(160, 210, 128), // String
                Color(240, 176, 110), // Number
                Color(124, 132, 146), // Comment
                Color(222, 160, 110), // Macro
                Color(240, 176, 110), // Constant
                Color(240, 120, 120), // Tag
                Color(150, 190, 240), // Attribute
                Color(120, 172, 255), // Heading
            ]
        } else {
            [
                p.text,
                Color(150, 40, 170),
                Color(0, 118, 140),
                Color(30, 90, 200),
                Color(40, 128, 40),
                Color(176, 88, 20),
                Color(120, 124, 134),
                Color(160, 90, 20),
                Color(176, 88, 20),
                Color(180, 40, 40),
                Color(30, 90, 170),
                Color(30, 90, 200),
            ]
        };
        Colors {
            background: p.field,
            gutter: p.layer,
            number: p.text_tertiary,
            number_current: p.text_secondary,
            current_line: if dark { p.field.mix(Color(255, 255, 255), 10) } else { p.field.mix(Color(0, 0, 0), 8) },
            selection: p.selection,
            found: if dark { Color(120, 100, 30) } else { Color(255, 226, 140) },
            caret: p.accent,
            bracket: p.text_tertiary,
            kinds,
        }
    }

    fn of(&self, kind: Kind) -> Color {
        self.kinds[kind as usize]
    }
}

/// Clicks this close in time (ms) and place make a double or triple click.
const MULTI_CLICK_MS: u64 = 450;

pub struct Editor {
    pub buffer: Buffer,
    pub lang: &'static Lang,
    pub indent: Indent,
    /// The colouring state each line starts in, worked out so far.
    states: Vec<State>,
    spans: Vec<Span>,
    pub first_line: usize,
    pub left_column: usize,
    /// The column Up and Down aim for.
    goal: Option<usize>,
    /// Scroll to the cursor when next drawn.
    pub reveal: bool,
    /// Where the text was last drawn, and the gutter's width.
    pub area: Rect,
    gutter: i32,
    /// Mouse: a selection being dragged (by characters, words or lines,
    /// from the range first clicked), and the scrollbar being dragged.
    dragging: Option<(u8, Range<usize>)>,
    scrollbar_grab: Option<i32>,
    last_click: (u64, i32, i32, u8),
    /// Matches of the find bar's query, to show.
    pub found: Vec<Range<usize>>,
}

pub fn cell() -> i32 {
    fonts::MONO.width(" ") as i32
}

pub fn line_height() -> i32 {
    fonts::MONO.line_height as i32 + 2
}

/// The column (tabs counted to their stops) byte `offset` of `line` is at.
pub fn column_of(line: &str, offset: usize) -> usize {
    let mut column = 0;
    for c in line[..offset.min(line.len())].chars() {
        column = if c == '\t' { (column / TAB + 1) * TAB } else { column + 1 };
    }
    column
}

/// The byte of `line` nearest `column`.
pub fn offset_at(line: &str, column: usize) -> usize {
    let mut at = 0;
    for (i, c) in line.char_indices() {
        let next = if c == '\t' { (at / TAB + 1) * TAB } else { at + 1 };
        if column < (at + next).div_ceil(2) || column <= at {
            return i;
        }
        at = next;
    }
    line.len()
}

fn closer(c: char) -> Option<char> {
    match c {
        '(' => Some(')'),
        '[' => Some(']'),
        '{' => Some('}'),
        _ => None,
    }
}

impl Editor {
    pub fn new(text: String, lang: &'static Lang) -> Editor {
        let indent = Indent::detect(&text);
        Editor {
            buffer: Buffer::new(text),
            lang,
            indent,
            states: alloc::vec![State::default()],
            spans: Vec::new(),
            first_line: 0,
            left_column: 0,
            goal: None,
            reveal: false,
            area: Rect::new(0, 0, 0, 0),
            gutter: 0,
            dragging: None,
            scrollbar_grab: None,
            last_click: (0, 0, 0, 0),
            found: Vec::new(),
        }
    }

    pub fn set_lang(&mut self, lang: &'static Lang) {
        if !core::ptr::eq(lang, self.lang) {
            self.lang = lang;
            self.states.truncate(1);
        }
    }

    fn visible_lines(&self) -> usize {
        (self.area.h / line_height()).max(1) as usize
    }

    fn visible_columns(&self) -> usize {
        ((self.area.w - self.gutter - 12) / cell()).max(1) as usize
    }

    /// The cursor's line and column, from 1.
    pub fn position(&self) -> (usize, usize) {
        let line = self.buffer.line_of(self.buffer.cursor);
        let start = self.buffer.line_range(line).start;
        (line + 1, self.buffer.text()[start..self.buffer.cursor].chars().count() + 1)
    }

    /// Puts the cursor at the start of line `line` (from 1), in the middle
    /// of the view.
    pub fn go_to_line(&mut self, line: usize) {
        let line = line.clamp(1, self.buffer.line_count()) - 1;
        let start = self.buffer.line_range(line).start;
        self.buffer.move_to(start, false);
        self.first_line = line.saturating_sub(self.visible_lines() / 2);
        self.goal = None;
        self.reveal = true;
    }

    pub fn select(&mut self, range: Range<usize>) {
        self.buffer.select(range);
        self.goal = None;
        self.reveal = true;
    }

    /// The colouring state line `line` starts in.
    fn state_at(&mut self, line: usize) -> State {
        if let Some(first) = self.buffer.take_changed() {
            self.states.truncate(first + 1);
        }
        while self.states.len() <= line {
            let previous = self.states.len() - 1;
            let state = syntax::line(self.lang, self.buffer.line_text(previous), self.states[previous], &mut self.spans);
            self.states.push(state);
        }
        self.states[line]
    }

    fn keep_cursor_visible(&mut self) {
        let line = self.buffer.line_of(self.buffer.cursor);
        let visible = self.visible_lines();
        if line < self.first_line {
            self.first_line = line;
        } else if line >= self.first_line + visible {
            self.first_line = line + 1 - visible;
        }
        let range = self.buffer.line_range(line);
        let column = column_of(&self.buffer.text()[range], self.buffer.cursor - self.buffer.line_range(line).start);
        let columns = self.visible_columns();
        if column < self.left_column {
            self.left_column = column.saturating_sub(4);
        } else if column + 1 >= self.left_column + columns {
            self.left_column = column + 5 - columns.min(column + 5);
        }
    }

    /// The byte under a point in the window.
    fn position_at(&self, (x, y): (i32, i32)) -> usize {
        let line = (self.first_line as i64 + ((y - self.area.y) as i64).div_euclid(line_height() as i64)).clamp(0, self.buffer.line_count() as i64 - 1) as usize;
        let range = self.buffer.line_range(line);
        let x = x - (self.area.x + self.gutter + 6);
        let column = (self.left_column as i64 + ((x + cell() / 2) as i64).div_euclid(cell() as i64)).max(0) as usize;
        range.start + offset_at(&self.buffer.text()[range.clone()], column)
    }

    /// The lines the selection touches (a selection ending at a line's
    /// start leaves that line out).
    fn selected_lines(&self) -> Range<usize> {
        let selection = self.buffer.selection();
        let first = self.buffer.line_of(selection.start);
        let mut last = self.buffer.line_of(selection.end);
        if last > first && self.buffer.line_range(last).start == selection.end {
            last -= 1;
        }
        first..last + 1
    }

    // Editing.

    fn type_text(&mut self, text: &str) {
        // A closing bracket typed at the start of a line takes one indent
        // back.
        if matches!(text, "}" | "]" | ")") && self.buffer.selection().is_empty() {
            let line = self.buffer.line_of(self.buffer.cursor);
            let start = self.buffer.line_range(line).start;
            let before = &self.buffer.text()[start..self.buffer.cursor];
            if !before.is_empty() && before.chars().all(|c| c == ' ' || c == '\t') {
                let unit = self.indent.text();
                let trimmed = if before.ends_with(&unit) { &before[..before.len() - unit.len()] } else { before.trim_end_matches(' ') };
                let replacement = String::from(trimmed) + text;
                self.buffer.replace(start..self.buffer.cursor, &replacement, false);
                return;
            }
        }
        self.buffer.insert(text, true);
    }

    fn newline(&mut self) {
        let selection = self.buffer.selection();
        let line = self.buffer.line_of(selection.start);
        let range = self.buffer.line_range(line);
        let text = self.buffer.text();
        let before = &text[range.start..selection.start];
        let after = &text[selection.end.min(range.end)..range.end];
        let indent: String = before.chars().take_while(|&c| c == ' ' || c == '\t').collect();
        let last = before.trim_end().chars().next_back();
        let colon = matches!(self.lang.name, "Python" | "YAML") && last == Some(':');
        let opener = last.and_then(closer);
        let unit = self.indent.text();
        let mut insert = String::from("\n") + &indent;
        if let Some(close) = opener
            && after.trim_start().starts_with(close)
        {
            // Between brackets: the cursor on an indented line of its own,
            // the closing bracket on the next.
            insert.push_str(&unit);
            let cursor = selection.start + insert.len();
            insert.push('\n');
            insert.push_str(&indent);
            let skip = after.len() - after.trim_start().len();
            self.buffer.replace_many(&[(selection.start..selection.end + skip, insert)], (cursor, cursor));
            return;
        }
        if opener.is_some() || colon {
            insert.push_str(&unit);
        }
        // Spaces after the cursor don't start the new line.
        let skip = after.len() - after.trim_start_matches([' ', '\t']).len();
        let end = selection.end + if selection.end <= range.end { skip } else { 0 };
        let cursor = selection.start + insert.len();
        self.buffer.replace_many(&[(selection.start..end, insert)], (cursor, cursor));
    }

    /// Tab: indents the selected lines, or adds an indent at the cursor.
    fn tab(&mut self, outdent: bool) {
        let selection = self.buffer.selection();
        let lines = self.selected_lines();
        // A selection across a line break indents its lines (even ending at
        // the next line's start); within a line, Tab replaces it.
        let multiline = self.buffer.line_of(selection.start) != self.buffer.line_of(selection.end);
        if !outdent && !multiline {
            let text = if self.indent.tabs {
                String::from("\t")
            } else {
                let line = self.buffer.line_of(selection.start);
                let range = self.buffer.line_range(line);
                let column = column_of(&self.buffer.text()[range.clone()], selection.start - range.start);
                " ".repeat(self.indent.width - column % self.indent.width)
            };
            self.buffer.insert(&text, false);
            return;
        }
        let unit = self.indent.text();
        let mut edits: Vec<(Range<usize>, String)> = Vec::new();
        for line in lines {
            let range = self.buffer.line_range(line);
            let text = &self.buffer.text()[range.clone()];
            if outdent {
                let n = if text.starts_with('\t') { 1 } else { (text.len() - text.trim_start_matches(' ').len()).min(self.indent.width) };
                if n > 0 {
                    edits.push((range.start..range.start + n, String::new()));
                }
            } else if !text.trim().is_empty() {
                edits.push((range.start..range.start, unit.clone()));
            }
        }
        // The selection's ends move with the text before them; an end at a
        // line's very start stays there, unless it's the selection's end.
        let map = |p: usize, is_end: bool| -> usize {
            let mut delta = 0isize;
            for (r, t) in &edits {
                if r.is_empty() {
                    if p > r.start || (p == r.start && is_end) {
                        delta += t.len() as isize;
                    }
                } else if p >= r.end {
                    delta -= r.len() as isize;
                } else if p > r.start {
                    delta -= (p - r.start) as isize;
                }
            }
            (p as isize + delta).max(0) as usize
        };
        let (cursor, anchor) = (self.buffer.cursor, self.buffer.anchor);
        let select = (map(cursor, cursor >= anchor && cursor != selection.start), map(anchor, anchor > cursor));
        self.buffer.replace_many(&edits, select);
    }

    fn backspace(&mut self, word: bool) {
        let selection = self.buffer.selection();
        if !selection.is_empty() {
            self.buffer.replace(selection, "", false);
            return;
        }
        let cursor = self.buffer.cursor;
        if cursor == 0 {
            return;
        }
        let start = if word {
            self.buffer.word_left(cursor)
        } else {
            // In spaces at the start of a line, back to the last indent stop.
            let line = self.buffer.line_of(cursor);
            let line_start = self.buffer.line_range(line).start;
            let before = &self.buffer.text()[line_start..cursor];
            if !self.indent.tabs && !before.is_empty() && before.bytes().all(|b| b == b' ') {
                let remove = match before.len() % self.indent.width {
                    0 => self.indent.width,
                    n => n,
                };
                cursor - remove.min(before.len())
            } else {
                self.buffer.previous(cursor)
            }
        };
        self.buffer.replace(start..cursor, "", false);
    }

    fn delete(&mut self, word: bool) {
        let selection = self.buffer.selection();
        if !selection.is_empty() {
            self.buffer.replace(selection, "", false);
            return;
        }
        let cursor = self.buffer.cursor;
        let end = if word { self.buffer.word_right(cursor) } else { self.buffer.next(cursor) };
        self.buffer.replace(cursor..end, "", false);
    }

    /// The whole lines `lines`, with the line break after them (or before,
    /// for the last line).
    fn lines_range(&self, lines: &Range<usize>) -> Range<usize> {
        let start = self.buffer.line_range(lines.start).start;
        let end = self.buffer.line_range(lines.end - 1).end;
        if end < self.buffer.text().len() {
            start..end + 1
        } else {
            start.saturating_sub(if start > 0 { 1 } else { 0 })..end
        }
    }

    fn copy(&mut self, cut: bool) {
        let selection = self.buffer.selection();
        if selection.is_empty() {
            // The whole line.
            let line = self.buffer.line_of(self.buffer.cursor);
            let range = self.buffer.line_range(line);
            let mut text = String::from(&self.buffer.text()[range.clone()]);
            text.push('\n');
            genesis::set_clipboard(&text);
            if cut {
                let lines = self.lines_range(&(line..line + 1));
                self.buffer.replace(lines, "", false);
            }
        } else {
            genesis::set_clipboard(self.buffer.selected());
            if cut {
                self.buffer.replace(selection, "", false);
            }
        }
    }

    fn duplicate(&mut self) {
        let selection = self.buffer.selection();
        if selection.is_empty() {
            let line = self.buffer.line_of(self.buffer.cursor);
            let range = self.buffer.line_range(line);
            let column = self.buffer.cursor - range.start;
            let copy = String::from("\n") + &self.buffer.text()[range.clone()];
            let cursor = range.end + 1 + column;
            self.buffer.replace_many(&[(range.end..range.end, copy)], (cursor, cursor));
        } else {
            let copy = String::from(self.buffer.selected());
            let (start, end) = (selection.end, selection.end + copy.len());
            self.buffer.replace_many(&[(selection.end..selection.end, copy)], (end, start));
        }
    }

    fn delete_lines(&mut self) {
        let lines = self.selected_lines();
        let range = self.lines_range(&lines);
        self.buffer.replace(range, "", false);
    }

    /// Moves the selected lines up or down past their neighbour.
    fn move_lines(&mut self, down: bool) {
        let lines = self.selected_lines();
        let count = self.buffer.line_count();
        if (down && lines.end >= count) || (!down && lines.start == 0) {
            return;
        }
        let other = if down { lines.end } else { lines.start - 1 };
        let block = self.buffer.line_range(lines.start).start..self.buffer.line_range(lines.end - 1).end;
        let neighbour = self.buffer.line_range(other);
        let text = self.buffer.text();
        let (block_text, neighbour_text) = (String::from(&text[block.clone()]), String::from(&text[neighbour.clone()]));
        let whole = if down { block.start..neighbour.end } else { neighbour.start..block.end };
        let joined = if down { neighbour_text.clone() + "\n" + &block_text } else { block_text.clone() + "\n" + &neighbour_text };
        let shift = neighbour_text.len() as isize + 1;
        let shift = if down { shift } else { -shift };
        let moved = |p: usize| (p as isize + shift) as usize;
        let (cursor, anchor) = (moved(self.buffer.cursor), moved(self.buffer.anchor));
        self.buffer.replace_many(&[(whole, joined)], (cursor, anchor));
    }

    /// Ctrl+/: comments the selected lines out, or back in.
    fn toggle_comment(&mut self) {
        let lines = self.selected_lines();
        if let Some(prefix) = self.lang.line_comment.first() {
            let texts: Vec<(usize, String)> = lines.clone().map(|l| (self.buffer.line_range(l).start, String::from(self.buffer.line_text(l)))).collect();
            let filled: Vec<&(usize, String)> = texts.iter().filter(|(_, t)| !t.trim().is_empty()).collect();
            if filled.is_empty() {
                return;
            }
            let commented = filled.iter().all(|(_, t)| t.trim_start().starts_with(prefix));
            let indent = filled.iter().map(|(_, t)| t.len() - t.trim_start().len()).min().unwrap_or(0);
            let mut edits = Vec::new();
            for (start, text) in &filled {
                if commented {
                    let at = text.len() - text.trim_start().len();
                    let mut end = at + prefix.len();
                    if text[end..].starts_with(' ') {
                        end += 1;
                    }
                    edits.push((start + at..start + end, String::new()));
                } else {
                    edits.push((start + indent..start + indent, String::from(*prefix) + " "));
                }
            }
            let (selection_start, selection_end) = (self.buffer.line_range(lines.start).start, self.buffer.line_range(lines.end - 1).end);
            let change: isize = edits.iter().map(|(r, t)| t.len() as isize - r.len() as isize).sum();
            self.buffer.replace_many(&edits, ((selection_end as isize + change) as usize, selection_start));
        } else if let Some((open, close)) = self.lang.block_comment {
            let range = self.buffer.line_range(lines.start).start..self.buffer.line_range(lines.end - 1).end;
            let text = String::from(&self.buffer.text()[range.clone()]);
            let inner = text.trim();
            let lead = text.len() - text.trim_start().len();
            let replacement = if inner.starts_with(open) && inner.ends_with(close) && inner.len() >= open.len() + close.len() {
                String::from(&text[..lead]) + inner[open.len()..inner.len() - close.len()].trim()
            } else {
                String::from(&text[..lead]) + open + " " + inner + " " + close
            };
            let end = range.start + replacement.len();
            self.buffer.replace_many(&[(range.clone(), replacement)], (end, range.start));
        }
    }

    /// A key, while the editor has the keyboard. Returns whether it was
    /// the editor's.
    pub fn key(&mut self, key: Key) -> bool {
        let shift = key.shift;
        if let Some(letter) = key.ctrl_letter() {
            match letter {
                b'a' => self.buffer.select(0..self.buffer.text().len()),
                b'c' => self.copy(false),
                b'x' => self.copy(true),
                b'v' => {
                    let pasted = genesis::clipboard().replace("\r\n", "\n").replace('\r', "\n");
                    if !pasted.is_empty() {
                        self.buffer.insert(&pasted, false);
                    }
                }
                b'z' if shift => {
                    self.buffer.redo();
                }
                b'z' => {
                    self.buffer.undo();
                }
                b'y' => {
                    self.buffer.redo();
                }
                b'd' => self.duplicate(),
                b'k' if shift => self.delete_lines(),
                b'l' => {
                    let lines = self.selected_lines();
                    let range = self.lines_range(&lines);
                    let start = self.buffer.line_range(lines.start).start;
                    self.buffer.select(start..range.end.max(start));
                }
                _ => return false,
            }
            self.goal = None;
            self.reveal = true;
            return true;
        }
        if key.ctrl && key.code == b'/' {
            self.toggle_comment();
            self.reveal = true;
            return true;
        }
        let cursor = self.buffer.cursor;
        let line = self.buffer.line_of(cursor);
        let range = self.buffer.line_range(line);
        let vertical = matches!(key.code, keys::UP | keys::DOWN | keys::PAGE_UP | keys::PAGE_DOWN) && !key.alt;
        match key.code {
            keys::UP | keys::DOWN if key.alt => {
                self.move_lines(key.code == keys::DOWN);
            }
            keys::UP | keys::DOWN | keys::PAGE_UP | keys::PAGE_DOWN => {
                let page = self.visible_lines().saturating_sub(1).max(1) as isize;
                let rows = match key.code {
                    keys::UP => -1,
                    keys::DOWN => 1,
                    keys::PAGE_UP => -page,
                    _ => page,
                };
                if key.ctrl && matches!(key.code, keys::UP | keys::DOWN) {
                    // Scrolls without moving the cursor.
                    self.first_line = self.first_line.saturating_add_signed(rows).min(self.buffer.line_count().saturating_sub(1));
                    return true;
                }
                let goal = self.goal.unwrap_or_else(|| column_of(&self.buffer.text()[range.clone()], cursor - range.start));
                let target = line as isize + rows;
                let position = if target < 0 {
                    0
                } else if target as usize >= self.buffer.line_count() {
                    self.buffer.text().len()
                } else {
                    let r = self.buffer.line_range(target as usize);
                    r.start + offset_at(&self.buffer.text()[r.clone()], goal)
                };
                if matches!(key.code, keys::PAGE_UP | keys::PAGE_DOWN) {
                    self.first_line = self.first_line.saturating_add_signed(rows).min(self.buffer.line_count().saturating_sub(1));
                }
                self.buffer.move_to(position, shift);
                self.goal = Some(goal);
            }
            keys::LEFT | keys::RIGHT => {
                let selection = self.buffer.selection();
                let left = key.code == keys::LEFT;
                let target = match () {
                    _ if !selection.is_empty() && !shift => {
                        if left {
                            selection.start
                        } else {
                            selection.end
                        }
                    }
                    _ if key.ctrl && left => self.buffer.word_left(cursor),
                    _ if key.ctrl => self.buffer.word_right(cursor),
                    _ if left => self.buffer.previous(cursor),
                    _ => self.buffer.next(cursor),
                };
                self.buffer.move_to(target, shift);
            }
            keys::HOME => {
                let target = if key.ctrl {
                    0
                } else {
                    // The line's first character, or its very start.
                    let text = &self.buffer.text()[range.clone()];
                    let first = range.start + (text.len() - text.trim_start().len());
                    if cursor == first { range.start } else { first }
                };
                self.buffer.move_to(target, shift);
            }
            keys::END => {
                let target = if key.ctrl { self.buffer.text().len() } else { range.end };
                self.buffer.move_to(target, shift);
            }
            keys::BACKSPACE => self.backspace(key.ctrl),
            keys::DELETE => self.delete(key.ctrl),
            keys::ENTER => self.newline(),
            keys::TAB => self.tab(shift),
            keys::ESCAPE => {
                if self.buffer.selection().is_empty() {
                    return false;
                }
                self.buffer.move_to(cursor, false);
            }
            _ => match key.character() {
                Some(c) => {
                    let mut bytes = [0; 4];
                    self.type_text(c.encode_utf8(&mut bytes));
                }
                None => return false,
            },
        }
        if !vertical {
            self.goal = None;
        }
        self.reveal = true;
        true
    }

    /// A character typed in another layout (Hindi, say).
    pub fn typed(&mut self, c: char) {
        let mut bytes = [0; 4];
        self.type_text(c.encode_utf8(&mut bytes));
        self.goal = None;
        self.reveal = true;
    }

    // The mouse.

    /// The scrollbar's thumb: top, height, and the track's top and height.
    fn thumb(&self) -> Option<(i32, i32, i32, i32)> {
        let total = self.buffer.line_count() + self.visible_lines() - 1;
        let visible = self.visible_lines();
        if self.buffer.line_count() <= visible {
            return None;
        }
        let track = (self.area.y + 4, self.area.h - 8);
        let height = (track.1 as i64 * visible as i64 / total as i64).max(24) as i32;
        let top = track.0 + ((track.1 - height) as i64 * self.first_line as i64 / (total - visible).max(1) as i64) as i32;
        Some((top, height, track.0, track.1))
    }

    pub fn mouse_down(&mut self, x: i32, y: i32, shift: bool, now: u64) {
        if x >= self.area.right() - 14
            && let Some((top, height, _, _)) = self.thumb()
        {
            self.scrollbar_grab = Some(if (top..top + height).contains(&y) { y - top } else { height / 2 });
            self.mouse_move(x, y);
            return;
        }
        let (at, last_x, last_y, count) = self.last_click;
        let count = if now - at < MULTI_CLICK_MS && (x - last_x).abs() < 5 && (y - last_y).abs() < 5 { count % 3 + 1 } else { 1 };
        self.last_click = (now, x, y, count);
        let position = self.position_at((x, y));
        let origin = match count {
            2 => self.buffer.word_at(position),
            3 => {
                let line = self.buffer.line_of(position);
                let start = self.buffer.line_range(line).start;
                start..self.lines_range(&(line..line + 1)).end.max(start)
            }
            _ => position..position,
        };
        if count == 1 && shift {
            self.buffer.move_to(position, true);
            let anchor = self.buffer.anchor;
            self.dragging = Some((1, anchor..anchor));
        } else {
            self.buffer.select(origin.clone());
            self.dragging = Some((count, origin));
        }
        self.goal = None;
    }

    pub fn mouse_move(&mut self, x: i32, y: i32) {
        if let Some(grab) = self.scrollbar_grab {
            if let Some((_, height, track_top, track_height)) = self.thumb() {
                let total = self.buffer.line_count() + self.visible_lines() - 1;
                let room = (track_height - height).max(1) as i64;
                let offset = (y - grab - track_top).clamp(0, room as i32) as i64;
                self.first_line = (offset * (total - self.visible_lines()) as i64 / room) as usize;
            }
            return;
        }
        let Some((unit, origin)) = self.dragging.clone() else { return };
        // Dragging past the top or bottom scrolls.
        if y < self.area.y {
            self.first_line = self.first_line.saturating_sub(1);
        } else if y >= self.area.bottom() {
            self.first_line = (self.first_line + 1).min(self.buffer.line_count().saturating_sub(1));
        }
        let position = self.position_at((x, y.clamp(self.area.y, self.area.bottom() - 1)));
        let target = match unit {
            2 => self.buffer.word_at(position),
            3 => {
                let line = self.buffer.line_of(position);
                let start = self.buffer.line_range(line).start;
                start..self.lines_range(&(line..line + 1)).end.max(start)
            }
            _ => position..position,
        };
        if target.start < origin.start {
            self.buffer.select(origin.end..target.start);
        } else {
            self.buffer.select(origin.start..target.end.max(origin.end));
        }
        self.reveal = true;
    }

    pub fn mouse_up(&mut self) {
        self.dragging = None;
        self.scrollbar_grab = None;
    }

    pub fn scroll(&mut self, rows: i32) {
        self.first_line = self.first_line.saturating_add_signed(rows as isize * 3).min(self.buffer.line_count().saturating_sub(1));
    }

    // Drawing.

    /// The bracket next to the cursor and its partner, if both are there.
    fn brackets(&self) -> Option<(usize, usize)> {
        let text = self.buffer.text();
        let cursor = self.buffer.cursor;
        let candidates = [cursor, self.buffer.previous(cursor)];
        for at in candidates {
            let Some(c) = text[at..].chars().next() else { continue };
            let (open, close, forward) = match c {
                '(' | '[' | '{' => (c, closer(c).unwrap_or(c), true),
                ')' => ('(', ')', false),
                ']' => ('[', ']', false),
                '}' => ('{', '}', false),
                _ => continue,
            };
            let mut depth = 0;
            if forward {
                for (i, d) in text[at..].char_indices().take(200_000) {
                    if d == open {
                        depth += 1;
                    } else if d == close {
                        depth -= 1;
                        if depth == 0 {
                            return Some((at, at + i));
                        }
                    }
                }
            } else {
                for (i, d) in text[..=at].char_indices().rev().take(200_000) {
                    if d == close {
                        depth += 1;
                    } else if d == open {
                        depth -= 1;
                        if depth == 0 {
                            return Some((i, at));
                        }
                    }
                }
            }
        }
        None
    }

    pub fn draw(&mut self, window: &mut Window, area: Rect, colors: &Colors, focused: bool) {
        self.area = area;
        let digits = number_text(self.buffer.line_count()).len().max(3);
        self.gutter = (digits as i32 + 2) * cell();
        let visible = self.visible_lines();
        self.first_line = self.first_line.min(self.buffer.line_count().saturating_sub(1));
        if self.reveal {
            self.reveal = false;
            self.keep_cursor_visible();
        }
        let (lh, cw) = (line_height(), cell());
        let text_x = area.x + self.gutter + 6;
        window.fill_rect(area.x, area.y, self.gutter, area.h, colors.gutter);
        window.fill_rect(area.x + self.gutter, area.y, area.w - self.gutter, area.h, colors.background);
        let cursor_line = self.buffer.line_of(self.buffer.cursor);
        let selection = self.buffer.selection();
        let brackets = if focused { self.brackets() } else { None };
        let last_line = (self.first_line + visible + 1).min(self.buffer.line_count());
        let columns = self.visible_columns() + 2;
        let mut state = self.state_at(self.first_line);
        let mut run = String::new();
        for line in self.first_line..last_line {
            let y = area.y + (line - self.first_line) as i32 * lh;
            let range = self.buffer.line_range(line);
            // Lines are coloured in order, from the state before.
            let text = &self.buffer.text()[range.clone()];
            let next = syntax::line(self.lang, text, state, &mut self.spans);
            if self.states.len() == line + 1 {
                self.states.push(next);
            }
            state = next;

            // The line's number.
            let number = line + 1;
            let label = number_text(number);
            let color = if line == cursor_line { colors.number_current } else { colors.number };
            let label_x = area.x + self.gutter - cw - label.len() as i32 * cw;
            window.draw_text_in(label_x, y + 1, &label, &fonts::MONO, color);

            window.set_clip(area.x + self.gutter, area.y, area.w - self.gutter - 10, area.h);
            if line == cursor_line && selection.is_empty() && focused {
                window.fill_rect(area.x + self.gutter, y, area.w - self.gutter, lh, colors.current_line);
            }
            let x_of = |column: usize| text_x + (column as i32 - self.left_column as i32) * cw;
            // Matches of the find bar's query, then the selection.
            for found in self.found.iter().filter(|f| f.end >= range.start && f.start <= range.end) {
                let (a, b) = (found.start.max(range.start) - range.start, found.end.min(range.end) - range.start);
                let (left, right) = (x_of(column_of(text, a)), x_of(column_of(text, b)));
                window.fill_rect(left, y, (right - left).max(2), lh, colors.found);
            }
            if !selection.is_empty() && selection.start <= range.end && selection.end >= range.start {
                let (a, b) = (selection.start.max(range.start) - range.start, selection.end.min(range.end) - range.start);
                let (left, mut right) = (x_of(column_of(text, a)), x_of(column_of(text, b)));
                if selection.end > range.end {
                    right += cw / 2; // the line break
                }
                window.fill_rect(left, y, right - left, lh, colors.selection);
            }
            if let Some((a, b)) = brackets {
                for at in [a, b] {
                    if (range.start..range.end).contains(&at) {
                        let x = x_of(column_of(text, at - range.start));
                        window.outline(x, y + 1, cw, lh - 2, colors.bracket);
                    }
                }
            }
            // The text, in runs of one colour, only the columns in view.
            let mut column = 0;
            let mut span = 0;
            let mut run_kind = Kind::Plain;
            let mut run_column = 0;
            for (i, c) in text.char_indices() {
                if column >= self.left_column + columns {
                    break;
                }
                while span < self.spans.len() && self.spans[span].1 <= i {
                    span += 1;
                }
                let kind = match self.spans.get(span) {
                    Some(&(a, _, k)) if a <= i => k,
                    _ => Kind::Plain,
                };
                let next_column = if c == '\t' { (column / TAB + 1) * TAB } else { column + 1 };
                if next_column <= self.left_column {
                    column = next_column;
                    continue;
                }
                if kind != run_kind || run.is_empty() {
                    if !run.is_empty() {
                        window.draw_text_in(x_of(run_column), y + 1, &run, &fonts::MONO, colors.of(run_kind));
                        run.clear();
                    }
                    run_kind = kind;
                    run_column = column.max(self.left_column);
                }
                if c == '\t' {
                    for _ in column.max(self.left_column)..next_column {
                        run.push(' ');
                    }
                } else if !fonts::MONO.has(c) {
                    // Characters the face lacks get their own run, so the
                    // columns after them stay put.
                    window.draw_text_in(x_of(run_column), y + 1, &run, &fonts::MONO, colors.of(run_kind));
                    run.clear();
                    window.draw_text_in(x_of(column), y + 1, "?", &fonts::MONO, colors.number);
                    run_column = next_column;
                } else {
                    run.push(c);
                }
                column = next_column;
            }
            if !run.is_empty() {
                window.draw_text_in(x_of(run_column), y + 1, &run, &fonts::MONO, colors.of(run_kind));
                run.clear();
            }
            if focused && line == cursor_line {
                let x = x_of(column_of(text, self.buffer.cursor - range.start));
                window.fill_rect(x - 1, y + 2, 2, lh - 4, colors.caret);
            }
            window.reset_clip();
        }
        // The scrollbar.
        if let Some((top, height, _, _)) = self.thumb() {
            let color = if self.scrollbar_grab.is_some() { colors.number_current } else { colors.number };
            window.fill_round_rect(area.right() - 8, top, 4, height, 2, color);
        }
    }
}

fn number_text(n: usize) -> String {
    let mut digits = [0u8; 20];
    let mut i = digits.len();
    let mut n = n;
    loop {
        i -= 1;
        digits[i] = b'0' + (n % 10) as u8;
        n /= 10;
        if n == 0 {
            break;
        }
    }
    String::from(core::str::from_utf8(&digits[i..]).unwrap_or("?"))
}

/// The language's name, for the status bar.
pub fn family_name(lang: &Lang) -> &'static str {
    match lang.family {
        Family::Plain => "Plain text",
        _ => lang.name,
    }
}
