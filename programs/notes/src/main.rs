//! Notes: a text editor, built with Genesis's app toolkit.
//!
//! Type, select with the mouse or with Shift and the arrow keys, copy and
//! paste, undo with Ctrl+Z, find (Ctrl+F) and replace (Ctrl+H), and save to
//! the data disk. Closing with unsaved changes asks first.
//!
//!   notes            a new, empty note
//!   notes todo.txt   opens todo.txt, in the current folder

#![no_std]
#![no_main]

extern crate alloc;

use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec;
use alloc::vec::Vec;
use core::ops::Range;

use genesis::gui::fonts;
use genesis::ui::{ListState, Rect, Style, TextArea, TextField, Ui};
use genesis::{Event, File, Window};

genesis::entry!(main);

const WIDTH: usize = 960;
const HEIGHT: usize = 640;
const TOOLBAR: i32 = 56;
const STATUS_BAR: i32 = 30;

// Control ids: each control needs its own.
const EDITOR: u32 = 1;
const NAME: u32 = 2;
const NEW: u32 = 3;
const OPEN: u32 = 4;
const SAVE: u32 = 5;
const FILES: u32 = 6;
const OPEN_CHOSEN: u32 = 7;
const CANCEL: u32 = 8;
const FIND: u32 = 9;
const FIND_PREVIOUS: u32 = 10;
const FIND_NEXT: u32 = 11;
const FIND_DONE: u32 = 12;
const REPLACE: u32 = 13;
const REPLACE_ONE: u32 = 14;
const REPLACE_ALL: u32 = 15;
/// The find bar's height (a row; two with replacing).
const FIND_ROW: i32 = 48;

/// Finding in the note, and replacing.
struct Find {
    query: TextField,
    replacement: TextField,
    replacing: bool,
}

/// Where `query` is in `text`, in order (letters in either case: ASCII's
/// lowercase keeps every byte where it was).
fn matches(text: &str, query: &str) -> Vec<Range<usize>> {
    if query.is_empty() {
        return Vec::new();
    }
    let (haystack, needle) = (text.to_ascii_lowercase(), query.to_ascii_lowercase());
    let mut found = Vec::new();
    let mut from = 0;
    while let Some(at) = haystack[from..].find(&needle) {
        let start = from + at;
        found.push(start..start + needle.len());
        from = start + needle.len();
    }
    found
}

/// What to do once any unsaved changes are dealt with.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Then {
    New,
    Open,
    /// Open the file dropped on the window (`Notes::dropped`).
    OpenDropped,
    Quit,
}

/// What the user is being asked, if anything.
enum Asking {
    Nothing,
    /// Which file to open: each file's name and size.
    Open { files: Vec<(String, String)>, list: ListState },
    /// Whether to save the changes before doing `then`.
    SaveFirst { then: Then },
}

struct Notes {
    ui: Ui,
    editor: TextArea,
    name: TextField,
    /// The file the note was last opened from or saved to.
    file: Option<String>,
    /// The text's version when last opened or saved; any other means there
    /// are unsaved changes.
    saved_version: u64,
    /// What just happened, for the status bar.
    status: String,
    asking: Asking,
    /// The find bar, while it's open.
    find: Option<Find>,
    title: String,
    quit: bool,
    /// A file dropped on the window, to open once any changes are saved.
    dropped: Option<String>,
}

fn main() {
    let window = match Window::new("Notes", WIDTH, HEIGHT) {
        Ok(window) => window,
        Err(problem) => {
            genesis::println!("notes: couldn't open a window: {problem}");
            genesis::exit(1);
        }
    };
    // Closing asks about unsaved changes first.
    window.guard_close(true);
    window.set_resizable(600, 360);
    window.take_files();
    let mut notes = Notes {
        ui: Ui::new(window),
        editor: TextArea::new("Start typing…"),
        name: TextField::new("Name, such as ideas.txt"),
        file: None,
        saved_version: 0,
        status: String::new(),
        asking: Asking::Nothing,
        find: None,
        title: String::new(),
        quit: false,
        dropped: None,
    };
    notes.saved_version = notes.editor.buffer.version();
    let path = genesis::args().trim();
    if !path.is_empty() {
        notes.open(path);
    }
    notes.ui.focus(EDITOR);
    notes.draw();
    while !notes.quit {
        match notes.ui.next_event() {
            Event::Close => notes.request(Then::Quit),
            Event::Drop { .. } => {
                if let Some(path) = notes.ui.window().dropped() {
                    notes.dropped = Some(path);
                    notes.request(Then::OpenDropped);
                }
            }
            _ => {}
        }
        if !notes.quit {
            notes.draw();
        }
    }
}

/// The last part of a path: "/data/ideas.txt" is "ideas.txt".
fn file_name(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

fn read_text(path: &str) -> genesis::Result<String> {
    let mut file = File::open(path)?;
    let mut bytes = Vec::new();
    let mut chunk = [0u8; 4096];
    loop {
        let count = file.read(&mut chunk)?;
        if count == 0 {
            break;
        }
        bytes.extend_from_slice(&chunk[..count]);
    }
    // Text from elsewhere may end its lines with "\r\n".
    Ok(String::from_utf8_lossy(&bytes).replace('\r', ""))
}

fn write_text(path: &str, text: &str) -> genesis::Result<()> {
    let mut file = File::create(path)?;
    file.write_bytes(text.as_bytes())?;
    file.close()
}

/// The files in the current folder, by name, with their sizes.
fn list_files() -> Vec<(String, String)> {
    let mut buffer = vec![0u8; 16 * 1024];
    let Ok(entries) = genesis::list(".", &mut buffer) else { return Vec::new() };
    let mut files: Vec<(String, String)> = entries
        .filter(|entry| !entry.is_dir)
        .map(|entry| {
            let size = match entry.size {
                0..1024 => format!("{} bytes", entry.size),
                size => format!("{} KB", size.div_ceil(1024)),
            };
            (entry.name.to_string(), size)
        })
        .collect();
    files.sort_by_key(|(name, _)| name.to_ascii_lowercase());
    files
}

impl Notes {
    fn edited(&self) -> bool {
        self.editor.buffer.version() != self.saved_version
    }

    fn display_name(&self) -> &str {
        self.file.as_deref().map_or("Untitled", file_name)
    }

    /// Shows the note's name in the title bar, with a dot while there are
    /// unsaved changes.
    fn update_title(&mut self) {
        let title = format!("{}{} – Notes", if self.edited() { "• " } else { "" }, self.display_name());
        if title != self.title {
            self.ui.window().set_title(&title);
            self.title = title;
        }
    }

    fn open(&mut self, path: &str) {
        match read_text(path) {
            Ok(text) => {
                self.editor.set_text(text);
                self.saved_version = self.editor.buffer.version();
                self.file = Some(path.to_string());
                self.name.set_text(path);
                self.status = format!("Opened {}.", file_name(path));
            }
            Err(problem) => self.status = format!("Couldn't open {path}: {problem}."),
        }
    }

    /// Saves under the name in the name field. Returns whether it worked.
    fn save(&mut self) -> bool {
        let mut name = self.name.text().trim().to_string();
        if name.is_empty() {
            self.status = String::from("Type a name for the note first, then save.");
            self.ui.focus(NAME);
            return false;
        }
        // A name with no extension becomes a text file.
        if !file_name(&name).contains('.') {
            name.push_str(".txt");
            self.name.set_text(&name);
        }
        match write_text(&name, self.editor.text()) {
            Ok(()) => {
                self.saved_version = self.editor.buffer.version();
                self.status = format!("Saved {}.", file_name(&name));
                self.file = Some(name);
                true
            }
            Err(problem) => {
                self.status = format!("Couldn't save {name}: {problem}.");
                false
            }
        }
    }

    /// Opens the find bar (with replacing, for Ctrl+H), searching for the
    /// selection if it's a bit of one line.
    fn open_find(&mut self, replacing: bool) {
        let selected = self.editor.buffer.selected().to_string();
        let find = self.find.get_or_insert_with(|| Find { query: TextField::new("Find"), replacement: TextField::new("Replace with"), replacing });
        find.replacing = replacing;
        if !selected.is_empty() && !selected.contains('\n') {
            find.query.set_text(&selected);
        }
        self.ui.focus(FIND);
    }

    /// Selects the next match after the selection (or the one before it),
    /// going round from the end to the start. `from_start`: the match at
    /// the selection itself counts (the query was just typed).
    fn find_next(&mut self, forward: bool, from_start: bool) {
        let Some(find) = &self.find else { return };
        let found = matches(self.editor.text(), find.query.text());
        if found.is_empty() {
            return;
        }
        let selection = self.editor.buffer.selection();
        let next = if !forward {
            found.iter().rev().find(|m| m.start < selection.start).or(found.last())
        } else if from_start {
            found.iter().find(|m| m.start >= selection.start).or(found.first())
        } else {
            found.iter().find(|m| m.start >= selection.end && **m != selection).or(found.first())
        };
        if let Some(range) = next.cloned() {
            self.editor.select(range);
        }
    }

    /// Replaces the match that's selected (if it is one), then finds the next.
    fn replace_one(&mut self) {
        let Some(find) = &self.find else { return };
        let selection = self.editor.buffer.selection();
        if matches(self.editor.text(), find.query.text()).contains(&selection) {
            let replacement = find.replacement.text().to_string();
            self.editor.buffer.insert(&replacement);
        }
        self.find_next(true, false);
    }

    /// Replaces every match (one undo takes it all back).
    fn replace_all(&mut self) {
        let Some(find) = &self.find else { return };
        let text = self.editor.text();
        let found = matches(text, find.query.text());
        if found.is_empty() {
            self.status = String::from("Nothing to replace.");
            return;
        }
        let mut replaced = String::with_capacity(text.len());
        let mut last = 0;
        for range in &found {
            replaced.push_str(&text[last..range.start]);
            replaced.push_str(find.replacement.text());
            last = range.end;
        }
        replaced.push_str(&text[last..]);
        self.editor.buffer.select_all();
        self.editor.buffer.insert(&replaced);
        self.status = format!("Replaced {} match{}.", found.len(), if found.len() == 1 { "" } else { "es" });
    }

    /// The find bar, under the toolbar. Returns where the page starts.
    fn draw_find(&mut self) -> i32 {
        let p = self.ui.palette();
        let width = self.ui.width();
        let Some(find) = &mut self.find else { return TOOLBAR };
        let height = if find.replacing { 2 * FIND_ROW - 4 } else { FIND_ROW };
        self.ui.window().fill_rect(0, TOOLBAR, width, height, p.chrome);
        self.ui.window().fill_rect(0, TOOLBAR + height - 1, width, 1, p.stroke);
        let y = TOOLBAR + 6;
        let query = self.ui.text_field(FIND, Rect::new(12, y, 320, 36), &mut find.query);
        let previous = self.ui.button(FIND_PREVIOUS, Rect::new(460, y, 44, 36), "↑", Style::Normal);
        let next = self.ui.button(FIND_NEXT, Rect::new(510, y, 44, 36), "↓", Style::Normal);
        let done = self.ui.button(FIND_DONE, Rect::new(width - 12 - 80, y, 80, 36), "Done", Style::Quiet);
        let (mut replace_one, mut replace_all) = (false, false);
        if find.replacing {
            let y = y + FIND_ROW - 4;
            let replacement = self.ui.text_field(REPLACE, Rect::new(12, y, 320, 36), &mut find.replacement);
            replace_one = self.ui.button(REPLACE_ONE, Rect::new(344, y, 96, 36), "Replace", Style::Normal) || replacement.submitted;
            replace_all = self.ui.button(REPLACE_ALL, Rect::new(448, y, 106, 36), "Replace all", Style::Normal);
        }
        let in_bar = matches!(self.ui.focused(), Some(FIND | REPLACE));
        let closed = done || (in_bar && self.ui.take_key(genesis::gui::keys::ESCAPE));
        if query.changed {
            self.find_next(true, true);
        } else if query.submitted || next {
            self.find_next(true, false);
        } else if previous {
            self.find_next(false, false);
        }
        if replace_one {
            self.replace_one();
        }
        if replace_all {
            self.replace_all();
        }
        if closed {
            self.find = None;
            self.ui.focus(EDITOR);
            return TOOLBAR;
        }
        TOOLBAR + height
    }

    /// Which match is selected, of how many: drawn last, once the page has
    /// had the keys too (an undo there changes the matches).
    fn draw_find_count(&mut self) {
        let Some(find) = &self.find else { return };
        let p = self.ui.palette();
        let query = find.query.text();
        let found = matches(self.editor.text(), query);
        let selection = self.editor.buffer.selection();
        let count = match found.iter().position(|m| *m == selection) {
            _ if query.is_empty() => String::new(),
            _ if found.is_empty() => String::from("No matches"),
            Some(i) => format!("{} of {}", i + 1, found.len()),
            None => format!("{} match{}", found.len(), if found.len() == 1 { "" } else { "es" }),
        };
        self.ui.label(344, fonts::UI.centered_top(TOOLBAR + 6, 36), &count, p.text_secondary);
    }

    /// Does `then`, asking first about unsaved changes.
    fn request(&mut self, then: Then) {
        if self.edited() {
            self.asking = Asking::SaveFirst { then };
        } else {
            self.carry_out(then);
        }
    }

    fn carry_out(&mut self, then: Then) {
        self.asking = Asking::Nothing;
        match then {
            Then::New => {
                self.editor.set_text(String::new());
                self.saved_version = self.editor.buffer.version();
                self.name.set_text("");
                self.file = None;
                self.status = String::from("New note.");
                self.ui.focus(EDITOR);
            }
            Then::Open => {
                let list = ListState::new(Some(0));
                self.asking = Asking::Open { files: list_files(), list };
                self.ui.focus(FILES);
            }
            Then::OpenDropped => {
                if let Some(path) = self.dropped.take() {
                    self.open(&path);
                }
                self.ui.focus(EDITOR);
            }
            Then::Quit => self.quit = true,
        }
    }

    /// Draws the whole window, acting on whatever the user did.
    fn draw(&mut self) {
        let p = self.ui.palette();
        let asking = !matches!(self.asking, Asking::Nothing);
        if !asking {
            if self.ui.shortcut(b's') {
                self.save();
            }
            if self.ui.shortcut(b'o') {
                self.request(Then::Open);
            }
            if self.ui.shortcut(b'n') {
                self.request(Then::New);
            }
            if self.ui.shortcut(b'f') {
                self.open_find(false);
            }
            if self.ui.shortcut(b'h') {
                self.open_find(true);
            }
        }
        let asking = !matches!(self.asking, Asking::Nothing);
        self.ui.set_enabled(!asking);

        let (width, height) = (self.ui.width(), self.ui.height());
        self.ui.clear(p.layer);

        // The toolbar.
        self.ui.window().fill_rect(0, 0, width, TOOLBAR, p.chrome);
        self.ui.window().fill_rect(0, TOOLBAR - 1, width, 1, p.stroke);
        if self.ui.button(NEW, Rect::new(12, 10, 72, 36), "New", Style::Normal) {
            self.request(Then::New);
        }
        if self.ui.button(OPEN, Rect::new(92, 10, 76, 36), "Open", Style::Normal) {
            self.request(Then::Open);
        }
        let name = self.ui.text_field(NAME, Rect::new(180, 10, 380, 36), &mut self.name);
        let save_clicked = self.ui.button(SAVE, Rect::new(568, 10, 84, 36), "Save", Style::Primary);
        if name.submitted || save_clicked {
            self.save();
        }
        if self.edited() {
            let label = "Unsaved changes";
            let x = width - 20 - fonts::UI.width(label) as i32;
            self.ui.window().fill_circle(x - 12, TOOLBAR / 2, 4, p.accent);
            self.ui.label(x, fonts::UI.centered_top(0, TOOLBAR), label, p.text_secondary);
        }

        // The find bar, then the page.
        let top = self.draw_find();
        let page = Rect::new(0, top, width, height - top - STATUS_BAR);
        self.ui.text_area(EDITOR, page, &mut self.editor);
        self.draw_find_count();

        // The status bar.
        let top = height - STATUS_BAR;
        self.ui.window().fill_rect(0, top, width, STATUS_BAR, p.chrome);
        self.ui.window().fill_rect(0, top, width, 1, p.stroke);
        let (line, column) = self.editor.cursor_position();
        let words = self.editor.text().split_whitespace().count();
        let position = format!("Line {line}, column {column}   ·   {words} word{}", if words == 1 { "" } else { "s" });
        let text_y = fonts::CAPTION.centered_top(top, STATUS_BAR);
        self.ui.text(14, text_y, &position, &fonts::CAPTION, p.text_secondary);
        let note = if self.status.is_empty() { "Ctrl+S saves   ·   Ctrl+O opens   ·   Ctrl+F finds   ·   Ctrl+N starts a new note" } else { &self.status };
        let note_x = width - 14 - fonts::CAPTION.width(note) as i32;
        self.ui.text(note_x, text_y, note, &fonts::CAPTION, p.text_secondary);

        self.draw_question();
        self.update_title();
        self.ui.present();
    }

    /// Whatever the user is being asked, over the rest.
    fn draw_question(&mut self) {
        let p = self.ui.palette();
        match &mut self.asking {
            Asking::Nothing => {}
            Asking::SaveFirst { then } => {
                let then = *then;
                let message = format!("{} has changes that haven't been saved.", self.display_name());
                match self.ui.dialog("Save your changes?", &message, &["Save", "Don't save", "Cancel"]) {
                    Some(0) => {
                        if self.save() {
                            self.carry_out(then);
                        } else {
                            self.asking = Asking::Nothing;
                        }
                    }
                    Some(1) => self.carry_out(then),
                    Some(_) => {
                        self.asking = Asking::Nothing;
                        self.ui.focus(EDITOR);
                    }
                    None => {}
                }
            }
            Asking::Open { files, list } => {
                self.ui.dim();
                self.ui.set_enabled(true);
                let panel_height = 440.min(self.ui.height() - 40);
                let panel = Rect::new((self.ui.width() - 500) / 2, (self.ui.height() - panel_height) / 2, 500, panel_height);
                self.ui.card(panel);
                self.ui.text(panel.x + 24, panel.y + 20, "Open a note", &fonts::SUBTITLE, p.text);
                self.ui.label(panel.x + 24, panel.y + 52, "Files in this folder", p.text_secondary);
                let items: Vec<(&str, &str)> = files.iter().map(|(name, size)| (name.as_str(), size.as_str())).collect();
                let area = Rect::new(panel.x + 24, panel.y + 80, panel.w - 48, panel.h - 156);
                let mut chosen = self.ui.list(FILES, area, &items, list).map(|i| files[i].0.clone());
                let buttons_y = panel.bottom() - 56;
                if self.ui.button(OPEN_CHOSEN, Rect::new(panel.right() - 24 - 96, buttons_y, 96, 36), "Open", Style::Primary) {
                    chosen = list.selected.and_then(|i| files.get(i)).map(|(name, _)| name.clone());
                }
                let cancelled = self.ui.button(CANCEL, Rect::new(panel.right() - 24 - 96 - 8 - 96, buttons_y, 96, 36), "Cancel", Style::Normal)
                    || self.ui.take_key(genesis::gui::keys::ESCAPE);
                if let Some(name) = chosen {
                    self.asking = Asking::Nothing;
                    self.open(&name);
                    self.ui.focus(EDITOR);
                } else if cancelled {
                    self.asking = Asking::Nothing;
                    self.ui.focus(EDITOR);
                }
            }
        }
    }
}
