//! The text console, where `print!` goes. At boot it keeps the log out of
//! sight, behind the boot animation (see `gui::splash`); once the desktop
//! starts, it draws into the terminal window's picture, and the desktop
//! copies that to the screen. If Genesis crashes, the end of the log and
//! what went wrong are drawn straight onto the screen.
//!
//! Besides drawing, the console remembers the last lines it printed, so the
//! terminal can scroll back and redraw itself at any size.
//!
//! While a Linux program has the terminal, the screen is a grid of rows
//! and columns that it can write anywhere in, with the codes terminals
//! understand (see `grid`); once the program is done, what it left on the
//! screen joins the history.

mod grid;

use alloc::collections::VecDeque;
use alloc::vec;
use alloc::vec::Vec;
use alloc::string::String;
use core::fmt::{self, Write};
use core::sync::atomic::{AtomicBool, Ordering::Relaxed};

use common::boot_info;
use common::layout::DIRECT_MAP;

use crate::gui::surface::{self, Color, Surface};
use crate::sync::Mutex;

// Warm graphite, like the desktop, with muted colours for status.
pub const BACKGROUND: Color = Color(24, 23, 21);
pub const TEXT: Color = Color(226, 222, 214);
pub const PROMPT: Color = Color(242, 113, 28);
pub const GREEN: Color = Color(140, 190, 120);
pub const YELLOW: Color = Color(230, 190, 90);
pub const RED: Color = Color(232, 108, 98);
pub const ACCENT: Color = Color(242, 113, 28);
const ACCENT_TEXT: Color = Color(70, 36, 12);

const FONT: surface::Font = surface::CONSOLE;
const CHAR_WIDTH: usize = FONT.char_width();
const LINE_HEIGHT: usize = FONT.height() + 4;
const SCREEN_MARGIN: usize = 24;
const WINDOW_MARGIN: usize = 10;
const HEADER_HEIGHT: usize = 64;
const MAX_HISTORY: usize = 1000;

/// A printed line: each character with its color.
type Line = Vec<(char, Color)>;

/// Where the screen's pixels are, for making surfaces that draw on it.
#[derive(Clone, Copy)]
struct Screen {
    base: u64,
    /// Its physical address.
    phys: u64,
    width: usize,
    height: usize,
    stride: usize,
}

static SCREEN: Mutex<Option<Screen>> = Mutex::new(None);

/// Moves the screen to a write-combining mapping, once memory management
/// works. Through the bootloader's mapping, real PCs treat the screen as
/// uncached: every pixel written is a separate trip to the graphics chip,
/// which makes drawing slow enough to flicker. Returns whether it moved.
pub fn use_write_combining() -> bool {
    crate::cpu::set_page_attributes();
    let mut screen = SCREEN.lock();
    let Some(current) = screen.as_mut() else { return false };
    let size = (current.stride * current.height * 4) as u64;
    let Some(base) = crate::memory::map_write_combining(common::layout::SCREEN_START, current.phys, size) else { return false };
    current.base = base;
    drop(screen);
    // Nothing of the screen may linger in the caches from the old mapping.
    crate::cpu::write_back_caches();
    with_console(|console| {
        if console.on_screen {
            console.surface = screen_surface();
        }
    });
    true
}

/// Where the screen is in memory (the firmware's framebuffer): its
/// physical address, width, height, and pixels a row.
pub fn screen_memory() -> Option<(u64, usize, usize, usize)> {
    SCREEN.lock().as_ref().map(|screen| (screen.phys, screen.width, screen.height, screen.stride))
}

/// A surface that draws on the screen itself.
pub fn screen_surface() -> Surface {
    let screen = SCREEN.lock().expect("the console isn't set up yet");
    unsafe { Surface::from_raw(screen.base as *mut u32, screen.width, screen.height, screen.stride) }
}

pub struct Console {
    surface: Surface,
    on_screen: bool,
    margin: usize,
    /// Text goes between these rows.
    top: usize,
    bottom: usize,
    x: usize,
    y: usize,
    color: Color,
    /// The last lines printed, oldest first; the last one is being written.
    history: VecDeque<Line>,
    /// How many rows the view is scrolled back from the newest text.
    scrolled: usize,
    /// Whether to keep history. Off for crash reports, which mustn't
    /// allocate: the heap may be what crashed.
    record: bool,
    /// Writing without drawing: at boot, behind the boot animation.
    hidden: bool,
    /// The screen as a grid, while a Linux program has the terminal.
    grid: Option<grid::Grid>,
    /// The history's last line goes on in the next row the grid retires
    /// (it was too long for one row).
    open_line: bool,
}

impl Console {
    fn new(surface: Surface, on_screen: bool, margin: usize, top: usize, history: VecDeque<Line>) -> Console {
        let mut console = Console {
            surface,
            on_screen,
            margin,
            top,
            bottom: 0,
            x: margin,
            y: top,
            color: TEXT,
            history,
            scrolled: 0,
            record: true,
            hidden: false,
            grid: None,
            open_line: false,
        };
        console.fit();
        console
    }

    fn columns(&self) -> usize {
        ((self.surface.width - 2 * self.margin) / CHAR_WIDTH).max(1)
    }

    /// Runs `f` on the grid, with where it draws, then takes the rows that
    /// scrolled off it into the history. Nothing if there's no grid.
    fn on_grid<R>(&mut self, f: impl FnOnce(&mut grid::Grid, &mut grid::Canvas) -> R) -> Option<R> {
        let grid = self.grid.as_mut()?;
        let mut canvas = grid::Canvas { surface: &mut self.surface, left: self.margin, top: self.top, hidden: self.hidden };
        let result = f(grid, &mut canvas);
        let retired = core::mem::take(&mut grid.retired);
        self.retire(&retired);
        Some(result)
    }

    /// Adds rows that left the grid to the history, as lines.
    fn retire(&mut self, rows: &[grid::Row]) {
        for row in rows {
            let text = row.text().iter().map(|cell| (cell.c, cell.fg));
            match self.history.back_mut() {
                Some(line) if self.open_line => line.extend(text),
                _ => self.history.push_back(text.collect()),
            }
            self.open_line = row.wrapped;
            if self.history.len() > MAX_HISTORY {
                self.history.pop_front();
            }
        }
    }

    /// Turns the screen into a grid, as it is now: the last lines of the
    /// history move into it (one that began above the screen stays in the
    /// history, its rows on screen borrowed), the cursor after them.
    fn enter_grid(&mut self) {
        if self.grid.is_some() || !self.record {
            return;
        }
        let (columns, visible) = (self.columns(), self.visible_rows());
        let mut grid = grid::Grid::new(visible, columns);
        // The rows on screen, newest first, and how many lines they take.
        let mut rows: Vec<grid::Row> = Vec::new();
        let (mut lines, mut borrowed) = (0, 0);
        for line in self.history.iter().rev() {
            let pieces: Vec<&[(char, Color)]> = if line.is_empty() { vec![&line[..]] } else { line.chunks(columns).collect() };
            let room = visible - rows.len();
            let whole = pieces.len() <= room;
            let count = pieces.len().min(room);
            for (i, piece) in pieces.iter().enumerate().rev().take(count) {
                let mut row = grid::Row { cells: vec![grid::Cell { c: ' ', fg: TEXT, bg: BACKGROUND, underline: false }; columns], wrapped: i + 1 < pieces.len() };
                for (cell, &(c, fg)) in row.cells.iter_mut().zip(piece.iter()) {
                    cell.c = c;
                    cell.fg = fg;
                }
                rows.push(row);
            }
            if whole {
                lines += 1;
            } else {
                borrowed = count;
            }
            if rows.len() == visible {
                break;
            }
        }
        let last_len = self.history.back().map_or(0, |line| match line.len() % columns {
            0 if !line.is_empty() => columns,
            n => n,
        });
        for _ in 0..lines {
            self.history.pop_back();
        }
        rows.reverse();
        let cursor_row = rows.len().saturating_sub(1);
        for (slot, row) in grid.rows.iter_mut().zip(rows) {
            *slot = row;
        }
        grid.borrowed = borrowed;
        grid.place_cursor(cursor_row, last_len);
        self.open_line = false;
        self.grid = Some(grid);
        self.scrolled = 0;
        self.render();
    }

    /// Back from the grid to lines: what's on the main screen, down to the
    /// cursor (or the last row written), joins the history, the cursor's
    /// line last, which the next text goes on.
    fn leave_grid(&mut self) {
        let Some(mut grid) = self.grid.take() else { return };
        let mut canvas = grid::Canvas { surface: &mut self.surface, left: self.margin, top: self.top, hidden: true };
        grid.reset_modes(&mut canvas);
        let (rows, cursor) = grid.main_screen();
        let last = rows.iter().rposition(|row| !row.text().is_empty()).map_or(cursor, |written| written.max(cursor));
        let kept: Vec<grid::Row> = rows.iter().take(last + 1).skip(grid.borrowed).cloned().collect();
        let retired = core::mem::take(&mut grid.retired);
        self.retire(&retired);
        if kept.is_empty() {
            self.history.push_back(Vec::new());
        }
        self.open_line = false;
        self.retire(&kept);
        self.open_line = false;
        self.scrolled = 0;
        self.render();
    }

    /// Fits whole lines between `top` and the bottom margin.
    fn fit(&mut self) {
        let lines = (self.surface.height.saturating_sub(self.margin + self.top) / LINE_HEIGHT).max(1);
        self.bottom = self.top + lines * LINE_HEIGHT;
    }

    fn visible_rows(&self) -> usize {
        (self.bottom - self.top) / LINE_HEIGHT
    }

    /// A Linux program's text with no grid to go on: its codes left out,
    /// lines kept.
    fn write_plain(&mut self, bytes: &[u8]) {
        let text = alloc::string::String::from_utf8_lossy(bytes);
        let mut escape = 0u8;
        for c in text.chars() {
            match (escape, c) {
                (0, '\x1b') => escape = 1,
                (1, '[') => escape = 2,
                (1, ']') => escape = 3,
                (1, _) => escape = 0,
                (2, '\x40'..='\x7e') => escape = 0,
                (3, '\x07') => escape = 0,
                (2 | 3, _) => {}
                (_, '\r') => {}
                (_, '\x08') => self.backspace(),
                (_, c) if c == '\n' || c == '\t' || !c.is_control() => self.write_char(c),
                _ => {}
            }
        }
    }

    fn write_char(&mut self, c: char) {
        // New text brings the view back to the end.
        if self.scrolled > 0 {
            self.scrolled = 0;
            self.render();
        }
        if self.record && self.grid.is_some() {
            let color = self.color;
            self.on_grid(|grid, canvas| grid.put_text(c, color, canvas));
            return;
        }
        match c {
            '\n' => {
                if self.record {
                    self.history.push_back(Vec::new());
                    if self.history.len() > MAX_HISTORY {
                        self.history.pop_front();
                    }
                }
                self.next_row();
            }
            '\r' => self.x = self.margin,
            c => {
                if self.x + CHAR_WIDTH > self.surface.width - self.margin {
                    self.next_row();
                }
                if self.record
                    && let Some(line) = self.history.back_mut()
                {
                    line.push((c, self.color));
                }
                self.draw_char(c, self.color);
            }
        }
    }

    fn draw_char(&mut self, c: char, color: Color) {
        if self.hidden {
            self.x += CHAR_WIDTH;
            return;
        }
        let mut buffer = [0; 4];
        let text = c.encode_utf8(&mut buffer);
        self.x = self.surface.draw_text(self.x as i32, self.y as i32, text, FONT, color, Some(BACKGROUND)) as usize;
    }

    /// Moves to the start of the next row on screen, scrolling if needed.
    fn next_row(&mut self) {
        self.x = self.margin;
        self.y += LINE_HEIGHT;
        if self.y + LINE_HEIGHT > self.bottom {
            if !self.hidden {
                self.surface.scroll_up(self.top, self.bottom, LINE_HEIGHT, BACKGROUND);
            }
            self.y -= LINE_HEIGHT;
        }
    }

    /// Redraws the text area from the history, `scrolled` rows back from
    /// the end, and puts the cursor after the newest text.
    fn render(&mut self) {
        if self.hidden {
            return;
        }
        if self.grid.is_some() && (self.scrolled == 0 || self.grid.as_ref().is_some_and(grid::Grid::on_second_screen)) {
            self.scrolled = 0;
            let (width, height) = (self.surface.width as i32, (self.surface.height - self.top) as i32);
            self.surface.fill_rect(0, self.top as i32, width, height, BACKGROUND);
            self.on_grid(|grid, canvas| grid.draw_all(canvas));
            return;
        }
        let columns = ((self.surface.width - 2 * self.margin) / CHAR_WIDTH).max(1);
        let visible = self.visible_rows();
        // Cut the newest lines into screen rows, newest row first, until
        // there are enough to fill the view at this scroll position.
        let wanted = visible + self.scrolled;
        let mut rows: Vec<&[(char, Color)]> = Vec::new();
        // Scrolled back from the grid: its rows are the newest (and those
        // it borrowed from the history's last line aren't shown twice).
        let grid_rows: Vec<Vec<(char, Color)>> = self.grid.as_ref().map_or(Vec::new(), |grid| {
            grid.rows.iter().map(|row| row.text().iter().map(|cell| (cell.c, cell.fg)).collect()).collect()
        });
        let mut skip_borrowed = self.grid.as_ref().map_or(0, |grid| grid.borrowed);
        for row in grid_rows.iter().rev() {
            rows.push(row);
        }
        'lines: for line in self.history.iter().rev() {
            let pieces: Vec<&[(char, Color)]> =
                if line.is_empty() { vec![&line[..]] } else { line.chunks(columns).collect() };
            for piece in pieces.into_iter().rev() {
                if skip_borrowed > 0 {
                    skip_borrowed -= 1;
                    continue;
                }
                rows.push(piece);
                if rows.len() >= wanted {
                    break 'lines;
                }
            }
        }
        self.scrolled = self.scrolled.min(rows.len().saturating_sub(visible));

        if self.on_screen {
            // Leave the title bar above the text alone.
            let (width, height) = (self.surface.width as i32, (self.surface.height - self.top) as i32);
            self.surface.fill_rect(0, self.top as i32, width, height, BACKGROUND);
        } else {
            self.surface.fill(BACKGROUND);
        }
        let shown: Vec<&[(char, Color)]> = rows.iter().skip(self.scrolled).take(visible).rev().copied().collect();
        for (i, row) in shown.iter().enumerate() {
            let mut x = self.margin as i32;
            let y = (self.top + i * LINE_HEIGHT) as i32;
            for &(c, color) in row.iter() {
                let mut buffer = [0; 4];
                x = self.surface.draw_text(x, y, c.encode_utf8(&mut buffer), FONT, color, Some(BACKGROUND));
            }
        }
        self.y = self.top + shown.len().saturating_sub(1) * LINE_HEIGHT;
        self.x = self.margin + shown.last().map_or(0, |row| row.len()) * CHAR_WIDTH;
    }

    /// Erases the character before the cursor, within the current line.
    fn backspace(&mut self) {
        if self.on_grid(|grid, canvas| grid.write(b"\x08 \x08", canvas)).is_some() {
            return;
        }
        if self.x >= self.margin + CHAR_WIDTH && !self.hidden {
            self.x -= CHAR_WIDTH;
            self.surface.fill_rect(self.x as i32, self.y as i32, CHAR_WIDTH as i32, LINE_HEIGHT as i32, BACKGROUND);
            if let Some(line) = self.history.back_mut() {
                line.pop();
            }
        }
    }

    /// Clears the text area and the history.
    fn clear(&mut self) {
        self.history.clear();
        self.history.push_back(Vec::new());
        self.scrolled = 0;
        self.open_line = false;
        if let Some(grid) = &mut self.grid {
            grid.borrowed = 0;
            self.on_grid(|grid, canvas| grid.write(b"\x1b[H\x1b[2J", canvas));
        }
        self.render();
    }

    fn draw_cursor(&mut self, visible: bool) {
        if self.hidden {
            return;
        }
        if self.scrolled == 0 && self.on_grid(|grid, canvas| grid.draw_cursor(canvas, visible)).is_some() {
            return;
        }
        let color = if visible { TEXT } else { BACKGROUND };
        self.surface.fill_rect(self.x as i32, (self.y + FONT.height()) as i32, CHAR_WIDTH as i32, 2, color);
    }
}

impl Write for Console {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        for c in s.chars() {
            self.write_char(c);
        }
        Ok(())
    }
}

pub static CONSOLE: Mutex<Option<Console>> = Mutex::new(None);

/// The system's own messages since it started: the boot log, and notices
/// from drivers and the kernel (what `ok`, `warn` and `notice` print, not
/// what's typed or printed in the terminal). For the hardware report. A
/// fixed buffer, so it works before the heap does; it stops when full.
struct SystemLog {
    bytes: [u8; 64 * 1024],
    length: usize,
}

impl fmt::Write for SystemLog {
    fn write_str(&mut self, text: &str) -> fmt::Result {
        let take = text.len().min(self.bytes.len() - self.length);
        self.bytes[self.length..self.length + take].copy_from_slice(&text.as_bytes()[..take]);
        self.length += take;
        Ok(())
    }
}

static SYSTEM_LOG: Mutex<SystemLog> = Mutex::new(SystemLog { bytes: [0; 64 * 1024], length: 0 });

/// Everything the system has said since it started.
pub fn system_log() -> alloc::string::String {
    let log = SYSTEM_LOG.lock();
    alloc::string::String::from_utf8_lossy(&log.bytes[..log.length]).into_owned()
}

/// Set whenever the console's picture changes, so the desktop knows to
/// copy it to the screen.
static CHANGED: AtomicBool = AtomicBool::new(false);

/// Blacks out the screen for the boot animation and sets up the console
/// behind it. (`title` and `version` head the screen if Genesis crashes.)
pub fn init(screen: &boot_info::Framebuffer, title: &'static str, version: &'static str) {
    surface::set_pixel_order(screen.pixel_order);
    // The bootloader maps the screen into the direct map.
    *SCREEN.lock() = Some(Screen {
        base: DIRECT_MAP + screen.phys_base,
        phys: screen.phys_base,
        width: screen.width,
        height: screen.height,
        stride: screen.stride,
    });
    STARTED.store(crate::cpu::cycles(), Relaxed);
    *NAME.lock() = (title, version);
    let mut surface = screen_surface();
    surface.fill(crate::gui::splash::BACKGROUND);
    let mut console = Console::new(surface, true, SCREEN_MARGIN, HEADER_HEIGHT + SCREEN_MARGIN, VecDeque::new());
    // History needs the heap, which doesn't exist yet.
    console.record = false;
    console.hidden = true;
    *CONSOLE.lock() = Some(console);
}

/// The system's name and version, for the top of a crash screen.
static NAME: Mutex<(&str, &str)> = Mutex::new(("", ""));

/// Draws the heading of a crash screen, an accent band with the system's
/// name, on `surface`.
fn draw_heading(surface: &mut Surface) {
    let (title, version) = match NAME.try_lock() {
        Some(name) => *name,
        None => ("", ""),
    };
    surface.fill_rect(0, 0, surface.width as i32, HEADER_HEIGHT as i32, ACCENT);
    let title_y = ((HEADER_HEIGHT - surface::CONSOLE_HEADING.height()) / 2) as i32;
    let title_end = surface.draw_text(SCREEN_MARGIN as i32, title_y, title, surface::CONSOLE_HEADING, Color(26, 25, 23), Some(ACCENT));
    let version_y = ((HEADER_HEIGHT - FONT.height()) / 2 + 2) as i32;
    surface.draw_text(title_end + 16, version_y, version, FONT, ACCENT_TEXT, Some(ACCENT));
}

/// Writes the last `lines` lines of the system log on `console`, which
/// mustn't record them (this is for crashes: it doesn't allocate).
fn write_log_tail(console: &mut Console, lines: usize) {
    if SYSTEM_LOG.is_locked() {
        // Whoever held it will never run again.
        unsafe { SYSTEM_LOG.force_unlock() };
    }
    let log = SYSTEM_LOG.lock();
    let bytes = &log.bytes[..log.length];
    let (mut start, mut seen) = (bytes.len(), 0);
    while start > 0 {
        if bytes[start - 1] == b'\n' {
            seen += 1;
            if seen > lines {
                break;
            }
        }
        start -= 1;
    }
    let text = match core::str::from_utf8(&bytes[start..]) {
        Ok(text) => text,
        Err(error) => core::str::from_utf8(&bytes[start..start + error.valid_up_to()]).unwrap_or(""),
    };
    let _ = console.write_str(text);
}

/// Starts keeping history. Call once the heap works.
pub fn start_history() {
    with_console(|console| {
        console.history.push_back(Vec::new());
        console.record = true;
    });
}

/// Moves the console off the screen into a picture `width` by `height`
/// pixels, for the terminal window, keeping what was printed so far.
pub fn move_to_window(width: usize, height: usize) {
    let mut console = CONSOLE.lock();
    let history = console.as_mut().map(|c| core::mem::take(&mut c.history)).unwrap_or_default();
    let mut moved = Console::new(Surface::new(width, height), false, WINDOW_MARGIN, WINDOW_MARGIN, history);
    if let Some(old) = console.as_mut() {
        moved.grid = old.grid.take();
        moved.open_line = old.open_line;
        let (rows, columns) = (moved.visible_rows(), moved.columns());
        moved.on_grid(|grid, canvas| grid.resize(rows, columns, canvas));
    }
    moved.render();
    *console = Some(moved);
    drop(console);
    changed();
}

/// Gives the console a new picture size, and redraws it there.
pub fn resize(width: usize, height: usize) {
    let mut grid = false;
    with_console(|console| {
        console.surface = Surface::new(width, height);
        console.fit();
        let (rows, columns) = (console.visible_rows(), console.columns());
        grid = console.on_grid(|grid, canvas| grid.resize(rows, columns, canvas)).is_some();
        console.render();
    });
    // A Linux program with the terminal hears its size changed.
    if grid {
        crate::linux::terminal_resized();
    }
}

/// What a Linux program writes to the terminal: text, and the codes that
/// move the cursor, clear, colour and so on (see `grid`). Returns what the
/// terminal answers, for the program to read as if typed.
pub fn write_terminal(bytes: &[u8]) -> Vec<u8> {
    let mut replies = Vec::new();
    with_console(|console| {
        if console.scrolled > 0 {
            console.scrolled = 0;
            console.render();
        }
        let written = console.on_grid(|grid, canvas| {
            grid.write(bytes, canvas);
            core::mem::take(&mut grid.replies)
        });
        match written {
            Some(answer) => replies = answer,
            // No grid (a program in the background, once the terminal is
            // the shell's again): the text, without the codes.
            None => console.write_plain(bytes),
        }
        // (The serial port makes its own line ends.)
        let text = alloc::string::String::from_utf8_lossy(bytes).replace("\r\n", "\n");
        crate::serial::write_fmt(format_args!("{text}"));
    });
    replies
}

/// The screen becomes a grid a Linux program can write anywhere in (it has
/// the terminal now).
pub fn enter_terminal() {
    with_console(Console::enter_grid);
}

/// The screen is lines again, the grid's text added to them (the terminal
/// is the shell's again).
pub fn leave_terminal() {
    with_console(Console::leave_grid);
}

/// Whether the arrow keys should send what an "application" asked for
/// (ESC O A rather than ESC [ A).
pub fn application_cursor() -> bool {
    CONSOLE.lock().as_ref().and_then(|console| console.grid.as_ref()).is_some_and(|grid| grid.application_cursor)
}

/// Scrolls the view by `rows`: negative goes back through the history,
/// positive towards the newest text.
pub fn scroll(rows: isize) {
    with_console(|console| {
        console.scrolled = console.scrolled.saturating_add_signed(-rows);
        console.render();
    });
}

/// How many rows the view shows, for scrolling a page at a time.
pub fn visible_rows() -> usize {
    CONSOLE.lock().as_ref().map_or(1, Console::visible_rows)
}

/// How many characters fit across a row.
pub fn columns() -> usize {
    CONSOLE.lock().as_ref().map_or(80, |console| ((console.surface.width - 2 * console.margin) / CHAR_WIDTH).max(1))
}

/// Copies the console's picture onto `target`.
pub fn copy_into(target: &mut Surface) {
    if let Some(console) = CONSOLE.lock().as_ref() {
        target.blit(&console.surface, 0, 0);
    }
}

/// Whether the picture changed since the last call.
pub fn take_changed() -> bool {
    CHANGED.swap(false, Relaxed)
}

/// The picture changed: the desktop shows it in the terminal's window.
/// (Not with the console locked: this wakes the desktop.)
fn changed() {
    CHANGED.store(true, Relaxed);
    crate::gui::desktop::look();
}

fn with_console(f: impl FnOnce(&mut Console)) {
    let there = CONSOLE.lock().as_mut().map(f).is_some();
    if there {
        changed();
    }
}

pub fn clear() {
    with_console(Console::clear);
}

pub fn backspace() {
    with_console(Console::backspace);
}

pub fn show_cursor(visible: bool) {
    with_console(|console| console.draw_cursor(visible));
}

/// Prints a boot-log line with a green `[ OK ]` tag.
pub fn ok(message: fmt::Arguments) {
    tagged_line(GREEN, "[  OK  ] ", message);
}

/// Prints a boot-log line with a yellow `[ WARN ]` tag.
pub fn warn(message: fmt::Arguments) {
    tagged_line(YELLOW, "[ WARN ] ", message);
}

fn tagged_line(color: Color, tag: &str, message: fmt::Arguments) {
    // One lock for the whole line, so lines from different cores don't mix.
    with_console(|console| {
        console.color = color;
        let _ = console.write_str(tag);
        console.color = TEXT;
        let _ = writeln!(console, "{message}");
        // The serial port and the hardware report also say when, to show
        // which parts of starting up take their time.
        let ms = since_start_ms();
        let (seconds, thousandths) = (ms / 1000, ms % 1000);
        crate::serial::write_fmt(format_args!("{tag}{seconds:>3}.{thousandths:03} {message}\n"));
        let _ = writeln!(SYSTEM_LOG.lock(), "{tag}{seconds:>3}.{thousandths:03} {message}");
        crate::gui::splash::step(message);
    });
}

/// When the kernel started, by the processor's cycle counter.
static STARTED: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);

/// Milliseconds since the kernel started: by the cycle counter, once it's
/// known how fast that counts (see `time`) or where the processor says about
/// how fast (Intel's from 2015 on), else by the timer once it's running (0
/// before).
fn since_start_ms() -> u64 {
    let says = || {
        let base_mhz = if crate::cpu::cpuid(0).0 >= 0x16 { crate::cpu::cpuid(0x16).0 & 0xFFFF } else { 0 };
        (base_mhz > 0).then_some(base_mhz as u64 * 1_000_000)
    };
    match crate::time::rate().or_else(says) {
        Some(rate) => crate::cpu::cycles().saturating_sub(STARTED.load(Relaxed)) / (rate / 1000),
        None => crate::interrupts::ticks() * 1000 / crate::interrupts::TIMER_HZ,
    }
}

/// Prints a notice from the system in `color`, keeping it for the hardware
/// report too.
pub fn notice(color: Color, args: fmt::Arguments) {
    print_in(color, args);
    let _ = SYSTEM_LOG.lock().write_fmt(args);
}

/// Prints in `color`, then goes back to the normal text color.
pub fn print_in(color: Color, args: fmt::Arguments) {
    with_console(|console| {
        console.color = color;
        let _ = console.write_fmt(args);
        console.color = TEXT;
        crate::serial::write_fmt(args);
    });
}

/// Prints a fatal error in red, straight onto the screen, even if the
/// error struck while the console was locked or the desktop was running.
/// Only for use right before the kernel halts.
pub fn emergency(args: fmt::Arguments) {
    crate::serial::write_fmt(args);
    // The display shows this screen, if the GPU had it show another.
    crate::gpu::give_screen_back();
    if CONSOLE.is_locked() {
        // Whoever held the lock will never run again.
        unsafe { CONSOLE.force_unlock() };
    }
    let mut console = CONSOLE.lock();
    if console.as_ref().is_some_and(|c| !c.on_screen || c.hidden) && SCREEN.lock().is_some() {
        // The boot animation or the desktop gives way to the log: its end,
        // for what led up to this, then the error.
        crate::gui::splash::stop();
        let mut surface = screen_surface();
        surface.fill(BACKGROUND);
        draw_heading(&mut surface);
        let mut on_screen = Console::new(surface, true, SCREEN_MARGIN, HEADER_HEIGHT + SCREEN_MARGIN, VecDeque::new());
        on_screen.record = false;
        write_log_tail(&mut on_screen, 24);
        // Freeing the old console would need the heap, which may be broken.
        core::mem::forget(console.replace(on_screen));
    }
    if let Some(console) = console.as_mut() {
        console.record = false;
        console.color = RED;
        let _ = console.write_fmt(args);
    }
}

#[doc(hidden)]
/// While the terminal runs a stage of a pipe: what its thread prints,
/// caught instead of shown (anyone else's printing, and errors in red,
/// still show).
static CAUGHT: crate::sync::Mutex<Option<(usize, String)>> = crate::sync::Mutex::new(None);

/// Starts catching what this thread prints.
pub fn catch_start() {
    *CAUGHT.lock() = Some((crate::scheduler::current(), String::new()));
}

/// Stops catching; returns what was caught.
pub fn catch_end() -> String {
    CAUGHT.lock().take().map(|(_, text)| text).unwrap_or_default()
}

pub fn _print(args: fmt::Arguments) {
    // (try_lock: an interrupt printing while this core holds it mustn't
    // wait for itself.)
    if let Some(mut caught) = CAUGHT.try_lock()
        && let Some((thread, text)) = caught.as_mut()
        && *thread == crate::scheduler::current()
    {
        if text.len() < 16 << 20 {
            let _ = text.write_fmt(args);
        }
        return;
    }
    // The serial port is written under the console lock too, so text from
    // different cores comes out whole on both.
    with_console(|console| {
        let _ = console.write_fmt(args);
        crate::serial::write_fmt(args);
    });
}

/// Prints to the screen and the serial port.
#[macro_export]
macro_rules! print {
    ($($arg:tt)*) => ($crate::console::_print(format_args!($($arg)*)));
}

/// Prints a line to the screen and the serial port.
#[macro_export]
macro_rules! println {
    () => ($crate::print!("\n"));
    ($($arg:tt)*) => ($crate::print!("{}\n", format_args!($($arg)*)));
}
