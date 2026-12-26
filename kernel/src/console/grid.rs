//! The terminal's screen while a Linux program has the terminal: rows and
//! columns of characters, each with its colours, which programs change
//! with the codes terminals have understood since the VT100 (and xterm
//! added to): moving the cursor, clearing, colours, scrolling part of the
//! screen, a second screen for full-screen programs (vi, less, top). What
//! changes is drawn at once onto the console's picture.
//!
//! Rows that scroll off the top go to the console's history, so the
//! terminal can still scroll back through them.

use alloc::vec;
use alloc::vec::Vec;

use super::{BACKGROUND, CHAR_WIDTH, FONT, LINE_HEIGHT, TEXT};
use crate::gui::surface::{Color, Surface};

/// One character on the screen, with its colours.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Cell {
    pub c: char,
    pub fg: Color,
    pub bg: Color,
    pub underline: bool,
}

const BLANK: Cell = Cell { c: ' ', fg: TEXT, bg: BACKGROUND, underline: false };

/// A row of the screen, and whether its text goes on in the next row
/// (it was too long for one).
#[derive(Clone)]
pub struct Row {
    pub cells: Vec<Cell>,
    pub wrapped: bool,
}

impl Row {
    fn blank(columns: usize, bg: Color) -> Row {
        Row { cells: vec![Cell { bg, ..BLANK }; columns], wrapped: false }
    }

    /// Its characters, without the blanks at its end.
    pub fn text(&self) -> &[Cell] {
        let end = self.cells.iter().rposition(|cell| cell.c != ' ' || cell.bg != BACKGROUND).map_or(0, |i| i + 1);
        &self.cells[..end]
    }
}

/// Where the grid draws: the console's picture, the left edge of the text
/// and the top of its first row (or nowhere, while hidden).
pub struct Canvas<'a> {
    pub surface: &'a mut Surface,
    pub left: usize,
    pub top: usize,
    pub hidden: bool,
}

impl Canvas<'_> {
    fn y(&self, row: usize) -> usize {
        self.top + row * LINE_HEIGHT
    }
}

/// A colour a program asked for.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Ink {
    Default,
    /// One of the 256 numbered colours (0-15 the classic sixteen).
    Index(u8),
    Rgb(Color),
}

#[derive(Clone, Copy)]
struct Attributes {
    fg: Ink,
    bg: Ink,
    bold: bool,
    reverse: bool,
    underline: bool,
}

const PLAIN: Attributes = Attributes { fg: Ink::Default, bg: Ink::Default, bold: false, reverse: false, underline: false };

/// The classic sixteen colours, in the console's muted tones: black, red,
/// green, yellow, blue, magenta, cyan and white, then their bright kinds.
const PALETTE: [Color; 16] = [
    Color(46, 44, 41),
    Color(222, 98, 88),
    Color(140, 190, 120),
    Color(230, 190, 90),
    Color(110, 150, 220),
    Color(196, 128, 196),
    Color(100, 188, 196),
    Color(226, 222, 214),
    Color(112, 108, 102),
    Color(246, 136, 126),
    Color(172, 220, 152),
    Color(250, 214, 122),
    Color(142, 180, 248),
    Color(228, 160, 228),
    Color(140, 218, 228),
    Color(250, 248, 242),
];

fn color_of(index: u8) -> Color {
    match index {
        0..16 => PALETTE[index as usize],
        // A 6x6x6 cube of colours.
        16..232 => {
            let level = |n: u8| if n == 0 { 0 } else { 55 + n * 40 };
            let n = index - 16;
            Color(level(n / 36), level(n / 6 % 6), level(n % 6))
        }
        // Then 24 greys.
        _ => {
            let grey = 8 + (index - 232) * 10;
            Color(grey, grey, grey)
        }
    }
}

/// Where the parser is in what a program writes.
#[derive(Clone, Copy, PartialEq, Eq)]
enum State {
    Ground,
    /// After ESC.
    Escape,
    /// In a control sequence (ESC [): numbers, separated by semicolons.
    Csi,
    /// In an operating system command (ESC ]), such as a window title:
    /// skipped up to BEL or ESC \.
    Osc,
    OscEscape,
    /// After ESC ( and the like: one more byte (which character set), skipped.
    Charset,
}

const MAX_PARAMS: usize = 16;

/// The main screen and its cursor, kept while the second screen shows.
struct Saved {
    rows: Vec<Row>,
    row: usize,
    col: usize,
    cursor: (usize, usize, Attributes),
}

pub struct Grid {
    pub rows: Vec<Row>,
    columns: usize,
    pub row: usize,
    pub col: usize,
    /// The cursor is past the last column: the next character goes on the
    /// next row (so a character in the last column doesn't scroll yet).
    pending_wrap: bool,
    /// Where ESC 7 saved the cursor.
    saved: (usize, usize, Attributes),
    /// The rows scrolling happens between (ESC [ r), both included.
    region: (usize, usize),
    attributes: Attributes,
    /// The main screen, while the second one shows.
    main: Option<Saved>,
    state: State,
    params: [u16; MAX_PARAMS],
    count: usize,
    private: u8,
    /// A character being put together from its UTF-8 bytes.
    utf8: [u8; 4],
    utf8_len: usize,
    utf8_want: usize,
    /// The arrow keys send ESC O A rather than ESC [ A (a program asks, by
    /// ESC [ ? 1 h).
    pub application_cursor: bool,
    pub cursor_visible: bool,
    autowrap: bool,
    /// How many rows at the top are the end of a line the history still
    /// has (it began above the screen): they aren't kept again when they
    /// scroll off.
    pub borrowed: usize,
    /// Rows that scrolled off the top of the main screen, for the history.
    pub retired: Vec<Row>,
    /// What the terminal answers (where the cursor is, what it is), to be
    /// read by the program as if typed.
    pub replies: Vec<u8>,
}

impl Grid {
    pub fn new(rows: usize, columns: usize) -> Grid {
        Grid {
            rows: vec![Row::blank(columns, BACKGROUND); rows.max(1)],
            columns,
            row: 0,
            col: 0,
            pending_wrap: false,
            saved: (0, 0, PLAIN),
            region: (0, rows.max(1) - 1),
            attributes: PLAIN,
            main: None,
            state: State::Ground,
            params: [0; MAX_PARAMS],
            count: 0,
            private: 0,
            utf8: [0; 4],
            utf8_len: 0,
            utf8_want: 0,
            application_cursor: false,
            cursor_visible: true,
            autowrap: true,
            borrowed: 0,
            retired: Vec::new(),
            replies: Vec::new(),
        }
    }

    /// Puts the cursor at `row`, `col` (as the console left it).
    pub fn place_cursor(&mut self, row: usize, col: usize) {
        self.row = row.min(self.rows.len() - 1);
        self.pending_wrap = col >= self.columns;
        self.col = col.min(self.columns - 1);
    }

    /// Whether the second screen (a full-screen program's) is showing.
    pub fn on_second_screen(&self) -> bool {
        self.main.is_some()
    }

    /// The main screen's rows and its cursor's row.
    pub fn main_screen(&self) -> (&[Row], usize) {
        match &self.main {
            Some(saved) => (&saved.rows, saved.row),
            None => (&self.rows, self.row),
        }
    }

    // Drawing.

    fn draw_cell(&self, canvas: &mut Canvas, row: usize, col: usize) {
        if canvas.hidden {
            return;
        }
        let cell = self.rows[row].cells[col];
        let (x, y) = (canvas.left + col * CHAR_WIDTH, canvas.y(row));
        canvas.surface.fill_rect(x as i32, y as i32, CHAR_WIDTH as i32, LINE_HEIGHT as i32, cell.bg);
        if cell.c != ' ' {
            let mut buffer = [0; 4];
            canvas.surface.draw_text(x as i32, y as i32, cell.c.encode_utf8(&mut buffer), FONT, cell.fg, Some(cell.bg));
        }
        if cell.underline {
            canvas.surface.fill_rect(x as i32, (y + FONT.height() + 1) as i32, CHAR_WIDTH as i32, 1, cell.fg);
        }
    }

    /// Draws row `row` from `col` on.
    fn draw_row_from(&self, canvas: &mut Canvas, row: usize, col: usize) {
        if canvas.hidden {
            return;
        }
        let (x, y) = (canvas.left + col * CHAR_WIDTH, canvas.y(row));
        let width = canvas.surface.width.saturating_sub(x) as i32;
        canvas.surface.fill_rect(x as i32, y as i32, width, LINE_HEIGHT as i32, BACKGROUND);
        for at in col..self.columns {
            let cell = self.rows[row].cells[at];
            if cell != BLANK {
                self.draw_cell(canvas, row, at);
            }
        }
    }

    pub fn draw_all(&self, canvas: &mut Canvas) {
        for row in 0..self.rows.len() {
            self.draw_row_from(canvas, row, 0);
        }
    }

    /// Draws the cursor (or takes it away: draws its cell again).
    pub fn draw_cursor(&self, canvas: &mut Canvas, visible: bool) {
        if canvas.hidden {
            return;
        }
        if !visible || !self.cursor_visible {
            self.draw_cell(canvas, self.row, self.col);
            return;
        }
        let (x, y) = (canvas.left + self.col * CHAR_WIDTH, canvas.y(self.row));
        canvas.surface.fill_rect(x as i32, (y + FONT.height()) as i32, CHAR_WIDTH as i32, 2, TEXT);
    }

    // Writing.

    /// The colours characters are written in now.
    fn colors(&self) -> (Color, Color) {
        let a = self.attributes;
        let mut fg = match a.fg {
            Ink::Default if a.bold => PALETTE[15],
            Ink::Default => TEXT,
            Ink::Index(i) if a.bold && i < 8 => PALETTE[i as usize + 8],
            Ink::Index(i) => color_of(i),
            Ink::Rgb(color) => color,
        };
        let mut bg = match a.bg {
            Ink::Default => BACKGROUND,
            Ink::Index(i) => color_of(i),
            Ink::Rgb(color) => color,
        };
        if a.reverse {
            core::mem::swap(&mut fg, &mut bg);
        }
        (fg, bg)
    }

    /// A blank cell as erasing leaves it: in the background colour set now.
    fn blank(&self) -> Cell {
        let bg = match self.attributes.bg {
            Ink::Default => BACKGROUND,
            Ink::Index(i) => color_of(i),
            Ink::Rgb(color) => color,
        };
        Cell { bg, ..BLANK }
    }

    /// Takes what a program wrote: text and codes.
    pub fn write(&mut self, bytes: &[u8], canvas: &mut Canvas) {
        for &byte in bytes {
            self.take(byte, canvas);
        }
    }

    fn take(&mut self, byte: u8, canvas: &mut Canvas) {
        match self.state {
            State::Ground => self.ground(byte, canvas),
            State::Escape => {
                self.state = State::Ground;
                match byte {
                    b'[' => {
                        self.state = State::Csi;
                        self.params = [0; MAX_PARAMS];
                        self.count = 0;
                        self.private = 0;
                    }
                    b']' => self.state = State::Osc,
                    b'(' | b')' | b'*' | b'+' => self.state = State::Charset,
                    b'7' => self.saved = (self.row, self.col, self.attributes),
                    b'8' => self.restore_cursor(),
                    b'D' => self.line_feed(canvas),
                    b'E' => {
                        self.col = 0;
                        self.line_feed(canvas);
                    }
                    b'M' => self.reverse_index(canvas),
                    b'c' => self.reset(canvas),
                    0x1B => self.state = State::Escape,
                    _ => {}
                }
            }
            // (`count` is how many parameters have begun: digits go into
            // the last.)
            State::Csi => match byte {
                b'0'..=b'9' => {
                    self.count = self.count.max(1);
                    let at = self.count - 1;
                    self.params[at] = self.params[at].saturating_mul(10).saturating_add((byte - b'0') as u16);
                }
                b';' | b':' => self.count = (self.count.max(1) + 1).min(MAX_PARAMS),
                b'?' | b'>' | b'=' | b'<' => self.private = byte,
                // (Intermediate bytes: none of the sequences here use them.)
                0x20..=0x2F => {}
                0x40..=0x7E => {
                    self.state = State::Ground;
                    self.control(byte, canvas);
                }
                0x1B => self.state = State::Escape,
                0x18 | 0x1A => self.state = State::Ground,
                _ => {}
            },
            State::Osc => match byte {
                0x07 => self.state = State::Ground,
                0x1B => self.state = State::OscEscape,
                _ => {}
            },
            State::OscEscape => self.state = if byte == b'\\' { State::Ground } else { State::Osc },
            State::Charset => self.state = State::Ground,
        }
    }

    fn ground(&mut self, byte: u8, canvas: &mut Canvas) {
        match byte {
            0x1B => {
                self.utf8_want = 0;
                self.state = State::Escape;
            }
            b'\r' => {
                self.col = 0;
                self.pending_wrap = false;
            }
            b'\n' | 0x0B | 0x0C => self.line_feed(canvas),
            0x08 => {
                self.col = self.col.saturating_sub(1);
                self.pending_wrap = false;
            }
            b'\t' => {
                self.col = ((self.col / 8 + 1) * 8).min(self.columns - 1);
                self.pending_wrap = false;
            }
            0x00..=0x1F | 0x7F => {}
            0x80..=0xFF => {
                // UTF-8: a lead byte says how many follow.
                if byte & 0xC0 == 0x80 && self.utf8_want > 0 {
                    self.utf8[self.utf8_len] = byte;
                    self.utf8_len += 1;
                    if self.utf8_len == self.utf8_want {
                        self.utf8_want = 0;
                        let c = core::str::from_utf8(&self.utf8[..self.utf8_len]).ok().and_then(|s| s.chars().next()).unwrap_or('\u{FFFD}');
                        self.put(c, canvas);
                    }
                    return;
                }
                self.utf8_want = match byte {
                    0xC2..=0xDF => 2,
                    0xE0..=0xEF => 3,
                    0xF0..=0xF4 => 4,
                    _ => {
                        self.put('\u{FFFD}', canvas);
                        0
                    }
                };
                self.utf8[0] = byte;
                self.utf8_len = 1;
            }
            _ => self.put(byte as char, canvas),
        }
    }

    /// Genesis's own text (a notice, say) while a program has the terminal:
    /// in its colour, a new line starting at the left.
    pub fn put_text(&mut self, c: char, color: Color, canvas: &mut Canvas) {
        match c {
            '\n' => {
                self.col = 0;
                self.line_feed(canvas);
            }
            '\r' => {
                self.col = 0;
                self.pending_wrap = false;
            }
            c if c.is_control() => {}
            c => {
                let saved = self.attributes;
                if color != TEXT {
                    self.attributes = Attributes { fg: Ink::Rgb(color), ..PLAIN };
                }
                self.put(c, canvas);
                self.attributes = saved;
            }
        }
    }

    /// Writes one character where the cursor is, and moves it on.
    pub fn put(&mut self, c: char, canvas: &mut Canvas) {
        if self.pending_wrap {
            self.pending_wrap = false;
            if self.autowrap {
                self.rows[self.row].wrapped = true;
                self.col = 0;
                self.line_feed(canvas);
            }
        }
        let (fg, bg) = self.colors();
        self.rows[self.row].cells[self.col] = Cell { c, fg, bg, underline: self.attributes.underline };
        self.draw_cell(canvas, self.row, self.col);
        if self.col + 1 >= self.columns {
            self.pending_wrap = true;
        } else {
            self.col += 1;
        }
    }

    /// Down a row, scrolling the region up at its bottom.
    fn line_feed(&mut self, canvas: &mut Canvas) {
        self.pending_wrap = false;
        if self.row == self.region.1 {
            self.scroll_up(self.region.0, self.region.1, 1, canvas);
        } else if self.row + 1 < self.rows.len() {
            self.row += 1;
        }
    }

    /// Up a row, scrolling the region down at its top.
    fn reverse_index(&mut self, canvas: &mut Canvas) {
        self.pending_wrap = false;
        if self.row == self.region.0 {
            self.scroll_down(self.region.0, self.region.1, 1, canvas);
        } else {
            self.row = self.row.saturating_sub(1);
        }
    }

    /// Moves rows `top` to `bottom` (included) up by `n`, blank rows coming
    /// in at the bottom. Rows leaving the top of the main screen go to the
    /// history.
    fn scroll_up(&mut self, top: usize, bottom: usize, n: usize, canvas: &mut Canvas) {
        let n = n.min(bottom + 1 - top);
        let bg = self.blank().bg;
        for _ in 0..n {
            let gone = self.rows.remove(top);
            self.rows.insert(bottom, Row::blank(self.columns, bg));
            if top == 0 && self.main.is_none() {
                if self.borrowed > 0 {
                    self.borrowed -= 1;
                } else {
                    self.retired.push(gone);
                }
            }
        }
        if !canvas.hidden {
            canvas.surface.scroll_up(canvas.y(top), canvas.y(bottom + 1), n * LINE_HEIGHT, BACKGROUND);
            if bg != BACKGROUND {
                for row in bottom + 1 - n..=bottom {
                    self.draw_row_from(canvas, row, 0);
                }
            }
        }
    }

    /// Moves rows `top` to `bottom` (included) down by `n`, blank rows
    /// coming in at the top.
    fn scroll_down(&mut self, top: usize, bottom: usize, n: usize, canvas: &mut Canvas) {
        let n = n.min(bottom + 1 - top);
        let bg = self.blank().bg;
        for _ in 0..n {
            self.rows.remove(bottom);
            self.rows.insert(top, Row::blank(self.columns, bg));
        }
        if !canvas.hidden {
            canvas.surface.scroll_down(canvas.y(top), canvas.y(bottom + 1), n * LINE_HEIGHT, BACKGROUND);
            if bg != BACKGROUND {
                for row in top..top + n {
                    self.draw_row_from(canvas, row, 0);
                }
            }
        }
    }

    /// Blanks columns `from` to `to` (not included) of row `row`.
    fn erase(&mut self, row: usize, from: usize, to: usize, canvas: &mut Canvas) {
        let blank = self.blank();
        let to = to.min(self.columns);
        for cell in &mut self.rows[row].cells[from.min(to)..to] {
            *cell = blank;
        }
        if from == 0 && to == self.columns {
            self.rows[row].wrapped = false;
        }
        if !canvas.hidden && from < to {
            let x = canvas.left + from * CHAR_WIDTH;
            let width = if to == self.columns { canvas.surface.width.saturating_sub(x) } else { (to - from) * CHAR_WIDTH };
            canvas.surface.fill_rect(x as i32, canvas.y(row) as i32, width as i32, LINE_HEIGHT as i32, blank.bg);
        }
    }

    fn restore_cursor(&mut self) {
        let (row, col, attributes) = self.saved;
        self.row = row.min(self.rows.len() - 1);
        self.col = col.min(self.columns - 1);
        self.attributes = attributes;
        self.pending_wrap = false;
    }

    fn reset(&mut self, canvas: &mut Canvas) {
        self.leave_second_screen(canvas);
        self.attributes = PLAIN;
        self.region = (0, self.rows.len() - 1);
        self.application_cursor = false;
        self.cursor_visible = true;
        self.autowrap = true;
        for row in 0..self.rows.len() {
            self.erase(row, 0, self.columns, canvas);
        }
        self.row = 0;
        self.col = 0;
        self.pending_wrap = false;
    }

    /// The program's settings put back as a new program finds them (when
    /// the terminal goes back to Genesis's shell).
    pub fn reset_modes(&mut self, canvas: &mut Canvas) {
        self.leave_second_screen(canvas);
        self.attributes = PLAIN;
        self.region = (0, self.rows.len() - 1);
        self.application_cursor = false;
        self.cursor_visible = true;
        self.autowrap = true;
        self.state = State::Ground;
    }

    fn enter_second_screen(&mut self, canvas: &mut Canvas) {
        if self.main.is_some() {
            return;
        }
        let blank = vec![Row::blank(self.columns, BACKGROUND); self.rows.len()];
        let rows = core::mem::replace(&mut self.rows, blank);
        self.main = Some(Saved { rows, row: self.row, col: self.col, cursor: self.saved });
        self.region = (0, self.rows.len() - 1);
        self.draw_all(canvas);
    }

    fn leave_second_screen(&mut self, canvas: &mut Canvas) {
        let Some(saved) = self.main.take() else { return };
        self.rows = saved.rows;
        self.saved = saved.cursor;
        self.region = (0, self.rows.len() - 1);
        self.place_cursor(saved.row, saved.col);
        self.draw_all(canvas);
    }

    /// A parameter, or `default` if it wasn't given (or was 0).
    fn param(&self, i: usize, default: u16) -> usize {
        match self.params[i] {
            0 => default as usize,
            n => n as usize,
        }
    }

    /// A control sequence, ending with `last`.
    fn control(&mut self, last: u8, canvas: &mut Canvas) {
        let (rows, columns) = (self.rows.len(), self.columns);
        let n = self.param(0, 1);
        if self.private == b'?' {
            if matches!(last, b'h' | b'l') {
                let on = last == b'h';
                for i in 0..self.count.max(1) {
                    match self.params[i] {
                        1 => self.application_cursor = on,
                        7 => self.autowrap = on,
                        25 => self.cursor_visible = on,
                        47 | 1047 | 1049 => {
                            if on {
                                if self.params[i] == 1049 {
                                    self.saved = (self.row, self.col, self.attributes);
                                }
                                self.enter_second_screen(canvas);
                            } else {
                                self.leave_second_screen(canvas);
                            }
                        }
                        _ => {}
                    }
                }
            }
            return;
        }
        if self.private != 0 {
            return;
        }
        self.pending_wrap &= matches!(last, b'm' | b'n' | b'c');
        match last {
            b'A' => self.row = self.row.saturating_sub(n).max(if self.row >= self.region.0 { self.region.0 } else { 0 }),
            b'B' | b'e' => self.row = (self.row + n).min(if self.row <= self.region.1 { self.region.1 } else { rows - 1 }),
            b'C' | b'a' => self.col = (self.col + n).min(columns - 1),
            b'D' => self.col = self.col.saturating_sub(n),
            b'E' => {
                self.row = (self.row + n).min(rows - 1);
                self.col = 0;
            }
            b'F' => {
                self.row = self.row.saturating_sub(n);
                self.col = 0;
            }
            b'G' | b'`' => self.col = (n - 1).min(columns - 1),
            b'd' => self.row = (n - 1).min(rows - 1),
            b'H' | b'f' => {
                self.row = (self.param(0, 1) - 1).min(rows - 1);
                self.col = (self.param(1, 1) - 1).min(columns - 1);
            }
            b'J' => match self.params[0] {
                0 => {
                    self.erase(self.row, self.col, columns, canvas);
                    for row in self.row + 1..rows {
                        self.erase(row, 0, columns, canvas);
                    }
                }
                1 => {
                    for row in 0..self.row {
                        self.erase(row, 0, columns, canvas);
                    }
                    self.erase(self.row, 0, self.col + 1, canvas);
                }
                _ => {
                    for row in 0..rows {
                        self.erase(row, 0, columns, canvas);
                    }
                }
            },
            b'K' => match self.params[0] {
                0 => self.erase(self.row, self.col, columns, canvas),
                1 => self.erase(self.row, 0, self.col + 1, canvas),
                _ => self.erase(self.row, 0, columns, canvas),
            },
            b'L' if (self.region.0..=self.region.1).contains(&self.row) => self.scroll_down(self.row, self.region.1, n, canvas),
            b'M' if (self.region.0..=self.region.1).contains(&self.row) => self.scroll_up_inside(self.row, self.region.1, n, canvas),
            b'S' => self.scroll_up_inside(self.region.0, self.region.1, n, canvas),
            b'T' => self.scroll_down(self.region.0, self.region.1, n, canvas),
            b'@' => {
                let (row, col, blank) = (self.row, self.col, self.blank());
                let cells = &mut self.rows[row].cells;
                for _ in 0..n.min(columns - col) {
                    cells.pop();
                    cells.insert(col, blank);
                }
                self.draw_row_from(canvas, row, col);
            }
            b'P' => {
                let (row, col, blank) = (self.row, self.col, self.blank());
                let cells = &mut self.rows[row].cells;
                for _ in 0..n.min(columns - col) {
                    cells.remove(col);
                    cells.push(blank);
                }
                self.draw_row_from(canvas, row, col);
            }
            b'X' => self.erase(self.row, self.col, self.col + n, canvas),
            b'm' => self.select_graphics(),
            b'r' => {
                let top = self.param(0, 1) - 1;
                let bottom = (self.param(1, rows as u16) - 1).min(rows - 1);
                if top < bottom {
                    self.region = (top, bottom);
                    self.row = 0;
                    self.col = 0;
                }
            }
            b's' => self.saved = (self.row, self.col, self.attributes),
            b'u' => self.restore_cursor(),
            // Where the cursor is, and whether all is well.
            b'n' if self.params[0] == 6 => {
                let reply = alloc::format!("\x1b[{};{}R", self.row + 1, self.col + 1);
                self.replies.extend_from_slice(reply.as_bytes());
            }
            b'n' if self.params[0] == 5 => self.replies.extend_from_slice(b"\x1b[0n"),
            // What kind of terminal it is: a VT100 that knows more.
            b'c' if self.params[0] == 0 => self.replies.extend_from_slice(b"\x1b[?1;2c"),
            _ => {}
        }
    }

    /// Scrolling up within the screen (deleting rows): what leaves the top
    /// isn't kept.
    fn scroll_up_inside(&mut self, top: usize, bottom: usize, n: usize, canvas: &mut Canvas) {
        if top == 0 {
            // (Not history: the program is changing its screen.)
            let saved = core::mem::replace(&mut self.borrowed, usize::MAX);
            let retired = self.retired.len();
            self.scroll_up(top, bottom, n, canvas);
            self.retired.truncate(retired);
            self.borrowed = saved.saturating_sub(n);
        } else {
            self.scroll_up(top, bottom, n, canvas);
        }
    }

    /// SGR: colours and how characters look.
    fn select_graphics(&mut self) {
        let count = self.count.max(1);
        let mut i = 0;
        while i < count {
            let p = self.params[i];
            let a = &mut self.attributes;
            match p {
                0 => *a = PLAIN,
                1 => a.bold = true,
                4 => a.underline = true,
                7 => a.reverse = true,
                22 => a.bold = false,
                24 => a.underline = false,
                27 => a.reverse = false,
                30..=37 => a.fg = Ink::Index((p - 30) as u8),
                39 => a.fg = Ink::Default,
                40..=47 => a.bg = Ink::Index((p - 40) as u8),
                49 => a.bg = Ink::Default,
                90..=97 => a.fg = Ink::Index((p - 90 + 8) as u8),
                100..=107 => a.bg = Ink::Index((p - 100 + 8) as u8),
                38 | 48 => {
                    // 38;5;n or 38;2;r;g;b (48 the same, for the background).
                    let ink = match self.params.get(i + 1) {
                        Some(5) => {
                            i += 2;
                            Ink::Index(self.params.get(i).copied().unwrap_or(0) as u8)
                        }
                        Some(2) => {
                            let at = |k: usize| self.params.get(i + k).copied().unwrap_or(0).min(255) as u8;
                            let color = Color(at(2), at(3), at(4));
                            i += 4;
                            Ink::Rgb(color)
                        }
                        _ => Ink::Default,
                    };
                    let a = &mut self.attributes;
                    if p == 38 {
                        a.fg = ink;
                    } else {
                        a.bg = ink;
                    }
                }
                _ => {}
            }
            i += 1;
        }
    }

    /// Fits the grid to a new size: rows go off the top (to the history)
    /// or come in at the bottom, keeping the cursor on the screen; columns
    /// are cut or added on the right.
    pub fn resize(&mut self, rows: usize, columns: usize, canvas: &mut Canvas) {
        let (rows, columns) = (rows.max(1), columns.max(1));
        let fit = |grid_rows: &mut Vec<Row>| {
            for row in grid_rows.iter_mut() {
                row.cells.resize(columns, BLANK);
            }
        };
        fit(&mut self.rows);
        if let Some(saved) = &mut self.main {
            fit(&mut saved.rows);
            saved.rows.resize(rows, Row::blank(columns, BACKGROUND));
            saved.row = saved.row.min(rows - 1);
        }
        self.columns = columns;
        while self.rows.len() > rows {
            if self.row > 0 && self.main.is_none() {
                let gone = self.rows.remove(0);
                if self.borrowed > 0 {
                    self.borrowed -= 1;
                } else {
                    self.retired.push(gone);
                }
                self.row -= 1;
            } else {
                self.rows.pop();
            }
        }
        while self.rows.len() < rows {
            self.rows.push(Row::blank(columns, BACKGROUND));
        }
        self.region = (0, rows - 1);
        self.row = self.row.min(rows - 1);
        self.col = self.col.min(columns - 1);
        self.pending_wrap = false;
        self.draw_all(canvas);
    }
}
