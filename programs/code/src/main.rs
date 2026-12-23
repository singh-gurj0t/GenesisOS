//! Code: an editor for programs and other source files.
//!
//! Lines are numbered and coloured by language (Rust, C and C++, Python,
//! JavaScript and TypeScript, Go, Java, C#, shell scripts, PowerShell,
//! HTML and XML, CSS, JSON, TOML, INI, YAML and Markdown). Enter keeps the
//! indent (and adds one after an opening bracket), Tab and Shift+Tab indent
//! the selected lines, Ctrl+/ comments them out, Alt+Up and Down move them,
//! Ctrl+D duplicates, Ctrl+Z and Ctrl+Y undo and redo, Ctrl+F finds,
//! Ctrl+H replaces and Ctrl+G goes to a line. The file keeps its line
//! endings and indentation.
//!
//!   code              a new, empty file
//!   code main.rs      opens main.rs, in the current folder

#![no_std]
#![no_main]

extern crate alloc;

mod editor;

use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec;
use alloc::vec::Vec;
use core::ops::Range;

use code::syntax;
use editor::{Colors, Editor};
use genesis::gui::{fonts, keys};
use genesis::ui::{ListState, Rect, Style, TextField, Ui};
use genesis::{Event, File, Window};

genesis::entry!(main);

const WIDTH: usize = 1000;
const HEIGHT: usize = 680;
const TOOLBAR: i32 = 56;
const STATUS_BAR: i32 = 30;
/// The find bar's height (a row; two with replacing).
const BAR_ROW: i32 = 48;
/// Files bigger than this aren't opened.
const MAX_FILE: usize = 32 << 20;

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
const BAR_DONE: u32 = 12;
const REPLACE: u32 = 13;
const REPLACE_ONE: u32 = 14;
const REPLACE_ALL: u32 = 15;
const LINE: u32 = 16;
const GO: u32 = 17;

/// The bar under the toolbar, if one is open.
enum Bar {
    None,
    Find { query: TextField, replacement: TextField, replacing: bool },
    GoTo { line: TextField },
}

/// What to do once any unsaved changes are dealt with.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Then {
    New,
    Open,
    OpenDropped,
    Quit,
}

enum Asking {
    Nothing,
    /// Which file to open: each file's name and size.
    Open { files: Vec<(String, String)>, list: ListState },
    SaveFirst { then: Then },
}

/// How the file was stored, to save it the same way.
#[derive(Clone, Copy, Default)]
struct Format {
    crlf: bool,
    bom: bool,
}

struct App {
    ui: Ui,
    editor: Editor,
    name: TextField,
    file: Option<String>,
    format: Format,
    saved_version: u64,
    status: String,
    asking: Asking,
    bar: Bar,
    title: String,
    quit: bool,
    dropped: Option<String>,
    /// The find bar's matches, for the text version and query they were
    /// found for.
    matches: (u64, String, Vec<Range<usize>>),
}

fn main() {
    let window = match Window::new("Code", WIDTH, HEIGHT) {
        Ok(window) => window,
        Err(problem) => {
            genesis::println!("code: couldn't open a window: {problem}");
            genesis::exit(1);
        }
    };
    window.guard_close(true);
    window.set_resizable(600, 360);
    window.take_files();
    let mut app = App {
        ui: Ui::new(window),
        editor: Editor::new(String::new(), &syntax::PLAIN),
        name: TextField::new("Name, such as main.rs"),
        file: None,
        format: Format::default(),
        saved_version: 0,
        status: String::new(),
        asking: Asking::Nothing,
        bar: Bar::None,
        title: String::new(),
        quit: false,
        dropped: None,
        matches: (u64::MAX, String::new(), Vec::new()),
    };
    app.saved_version = app.editor.buffer.version();
    let path = genesis::args().trim();
    if !path.is_empty() {
        app.open(path);
    }
    app.ui.focus(EDITOR);
    app.draw(None);
    while !app.quit {
        let event = app.ui.next_event();
        match event {
            Event::Close => app.request(Then::Quit),
            Event::Drop { .. } => {
                if let Some(path) = app.ui.window().dropped() {
                    app.dropped = Some(path);
                    app.request(Then::OpenDropped);
                }
            }
            _ => {}
        }
        if !app.quit {
            app.draw(Some(event));
        }
    }
}

fn file_name(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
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

/// Where `query` is in `text`, in order (letters in either case).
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

impl App {
    fn edited(&self) -> bool {
        self.editor.buffer.version() != self.saved_version
    }

    fn display_name(&self) -> &str {
        self.file.as_deref().map_or("Untitled", file_name)
    }

    fn update_title(&mut self) {
        let title = format!("{}{} – Code", if self.edited() { "• " } else { "" }, self.display_name());
        if title != self.title {
            self.ui.window().set_title(&title);
            self.title = title;
        }
    }

    fn open(&mut self, path: &str) {
        let bytes = match genesis::read_file(path) {
            Ok(bytes) => bytes,
            Err(problem) => {
                self.status = format!("Couldn't open {path}: {problem}.");
                return;
            }
        };
        if bytes.len() > MAX_FILE {
            self.status = format!("{} is too big to edit here ({} MB).", file_name(path), bytes.len() >> 20);
            return;
        }
        let (text, lossy) = match String::from_utf8(bytes) {
            Ok(text) => (text, false),
            Err(error) => (String::from_utf8_lossy(error.as_bytes()).into_owned(), true),
        };
        let bom = text.starts_with('\u{feff}');
        let text = if bom { String::from(&text[3..]) } else { text };
        let crlf = text.contains("\r\n");
        let text = if text.contains('\r') { text.replace("\r\n", "\n").replace('\r', "\n") } else { text };
        self.editor = Editor::new(text, syntax::for_file(path));
        self.format = Format { crlf, bom };
        self.saved_version = self.editor.buffer.version();
        self.file = Some(path.to_string());
        self.name.set_text(path);
        self.matches.0 = u64::MAX;
        self.status = if lossy { format!("{} isn't all UTF-8: what wasn't shows as \u{fffd}.", file_name(path)) } else { format!("Opened {}.", file_name(path)) };
    }

    /// Saves under the name in the name field. Returns whether it worked.
    fn save(&mut self) -> bool {
        let name = self.name.text().trim().to_string();
        if name.is_empty() {
            self.status = String::from("Type a name for the file first, then save.");
            self.ui.focus(NAME);
            return false;
        }
        let text = self.editor.buffer.text();
        let mut out = String::with_capacity(text.len() + 3);
        if self.format.bom {
            out.push('\u{feff}');
        }
        if self.format.crlf {
            out.push_str(&text.replace('\n', "\r\n"));
        } else {
            out.push_str(text);
        }
        let written = File::create(&name).and_then(|mut file| {
            file.write_bytes(out.as_bytes())?;
            file.close()
        });
        match written {
            Ok(()) => {
                self.saved_version = self.editor.buffer.version();
                self.status = format!("Saved {}.", file_name(&name));
                self.editor.set_lang(syntax::for_file(&name));
                self.file = Some(name);
                true
            }
            Err(problem) => {
                self.status = format!("Couldn't save {name}: {problem}.");
                false
            }
        }
    }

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
                self.editor = Editor::new(String::new(), &syntax::PLAIN);
                self.format = Format::default();
                self.saved_version = self.editor.buffer.version();
                self.name.set_text("");
                self.file = None;
                self.status = String::from("New file.");
                self.ui.focus(EDITOR);
            }
            Then::Open => {
                self.asking = Asking::Open { files: list_files(), list: ListState::new(Some(0)) };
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

    // The find bar.

    fn open_find(&mut self, replacing: bool) {
        let selected = self.editor.buffer.selected().to_string();
        if !matches!(self.bar, Bar::Find { .. }) {
            self.bar = Bar::Find { query: TextField::new("Find"), replacement: TextField::new("Replace with"), replacing };
        }
        if let Bar::Find { query, replacing: r, .. } = &mut self.bar {
            *r = replacing;
            if !selected.is_empty() && !selected.contains('\n') {
                query.set_text(&selected);
            }
        }
        self.ui.focus(FIND);
    }

    fn query(&self) -> &str {
        match &self.bar {
            Bar::Find { query, .. } => query.text(),
            _ => "",
        }
    }

    /// The matches, found again when the text or the query changed.
    fn update_matches(&mut self) {
        let version = self.editor.buffer.version();
        if self.matches.0 != version || self.matches.1 != self.query() {
            let found = matches(self.editor.buffer.text(), self.query());
            self.matches = (version, self.query().to_string(), found);
        }
    }

    fn find_next(&mut self, forward: bool, from_start: bool) {
        self.update_matches();
        let found = &self.matches.2;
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

    fn replace_one(&mut self) {
        self.update_matches();
        let selection = self.editor.buffer.selection();
        if self.matches.2.contains(&selection)
            && let Bar::Find { replacement, .. } = &self.bar
        {
            let text = replacement.text().to_string();
            self.editor.buffer.insert(&text, false);
        }
        self.find_next(true, false);
    }

    fn replace_all(&mut self) {
        self.update_matches();
        let Bar::Find { replacement, .. } = &self.bar else { return };
        let text = replacement.text().to_string();
        let edits: Vec<(Range<usize>, String)> = self.matches.2.iter().map(|r| (r.clone(), text.clone())).collect();
        if edits.is_empty() {
            self.status = String::from("Nothing to replace.");
            return;
        }
        let cursor = self.editor.buffer.cursor.min(edits[0].0.start);
        self.editor.buffer.replace_many(&edits, (cursor, cursor));
        self.status = format!("Replaced {} match{}.", edits.len(), if edits.len() == 1 { "" } else { "es" });
    }

    /// The bar under the toolbar, if one's open. Returns where the editor
    /// starts.
    fn draw_bar(&mut self) -> i32 {
        let p = self.ui.palette();
        let width = self.ui.width();
        let height = match &self.bar {
            Bar::None => return TOOLBAR,
            Bar::Find { replacing: true, .. } => 2 * BAR_ROW - 4,
            _ => BAR_ROW,
        };
        self.ui.window().fill_rect(0, TOOLBAR, width, height, p.chrome);
        self.ui.window().fill_rect(0, TOOLBAR + height - 1, width, 1, p.stroke);
        let y = TOOLBAR + 6;
        let done = self.ui.button(BAR_DONE, Rect::new(width - 12 - 80, y, 80, 36), "Done", Style::Quiet);
        let in_bar = matches!(self.ui.focused(), Some(FIND | REPLACE | LINE));
        let mut closed = done || (in_bar && self.ui.take_key(keys::ESCAPE));
        match &mut self.bar {
            Bar::Find { query, replacement, replacing } => {
                let response = self.ui.text_field(FIND, Rect::new(12, y, 320, 36), query);
                let previous = self.ui.button(FIND_PREVIOUS, Rect::new(460, y, 44, 36), "↑", Style::Normal);
                let next = self.ui.button(FIND_NEXT, Rect::new(510, y, 44, 36), "↓", Style::Normal);
                let (mut one, mut all) = (false, false);
                if *replacing {
                    let y = y + BAR_ROW - 4;
                    let r = self.ui.text_field(REPLACE, Rect::new(12, y, 320, 36), replacement);
                    one = self.ui.button(REPLACE_ONE, Rect::new(344, y, 96, 36), "Replace", Style::Normal) || r.submitted;
                    all = self.ui.button(REPLACE_ALL, Rect::new(448, y, 106, 36), "Replace all", Style::Normal);
                }
                if response.changed {
                    self.find_next(true, true);
                } else if response.submitted || next {
                    self.find_next(true, false);
                } else if previous {
                    self.find_next(false, false);
                }
                if one {
                    self.replace_one();
                }
                if all {
                    self.replace_all();
                }
            }
            Bar::GoTo { line } => {
                let response = self.ui.text_field(LINE, Rect::new(12, y, 200, 36), line);
                let go = self.ui.button(GO, Rect::new(220, y, 64, 36), "Go", Style::Primary);
                let count = self.editor.buffer.line_count();
                self.ui.label(300, fonts::UI.centered_top(y, 36), &format!("of {count} lines"), p.text_secondary);
                if response.submitted || go {
                    match line.text().trim().parse::<usize>() {
                        Ok(n) if n >= 1 => {
                            self.editor.go_to_line(n);
                            closed = true;
                        }
                        _ => self.status = String::from("Type a line number."),
                    }
                }
            }
            Bar::None => {}
        }
        if closed {
            self.bar = Bar::None;
            self.ui.focus(EDITOR);
            return TOOLBAR;
        }
        TOOLBAR + height
    }

    /// "3 of 12" for the find bar, drawn after the editor took its keys.
    fn draw_find_count(&mut self) {
        if !matches!(self.bar, Bar::Find { .. }) {
            return;
        }
        self.update_matches();
        let p = self.ui.palette();
        let selection = self.editor.buffer.selection();
        let found = &self.matches.2;
        let count = match found.iter().position(|m| *m == selection) {
            _ if self.matches.1.is_empty() => String::new(),
            _ if found.is_empty() => String::from("No matches"),
            Some(i) => format!("{} of {}", i + 1, found.len()),
            None => format!("{} match{}", found.len(), if found.len() == 1 { "" } else { "es" }),
        };
        self.ui.label(344, fonts::UI.centered_top(TOOLBAR + 6, 36), &count, p.text_secondary);
    }

    /// Hands the event to the editor, if it's the editor's.
    fn editor_input(&mut self, event: Event, area: Rect) {
        let focused = self.ui.focused() == Some(EDITOR);
        match event {
            Event::MouseDown { x, y } if area.contains((x, y)) => {
                self.ui.focus(EDITOR);
                let shift = genesis::gui::click_modifiers().shift;
                self.editor.mouse_down(x, y, shift, genesis::uptime_ms());
            }
            Event::MouseMove { x, y } => self.editor.mouse_move(x, y),
            Event::MouseUp { .. } => self.editor.mouse_up(),
            Event::Scroll(rows) => self.editor.scroll(rows),
            Event::Text(c) if focused => self.editor.typed(c),
            Event::Key(_) if focused => {
                if let Some(key) = self.ui.key()
                    && self.editor.key(key)
                {
                    self.ui.forget_event();
                }
            }
            _ => {}
        }
    }

    fn draw(&mut self, event: Option<Event>) {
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
            if self.ui.shortcut(b'g') {
                self.bar = Bar::GoTo { line: TextField::new("Line number") };
                self.ui.focus(LINE);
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
        let save = self.ui.button(SAVE, Rect::new(568, 10, 84, 36), "Save", Style::Primary);
        if name.submitted || save {
            self.save();
        }
        if self.edited() {
            let label = "Unsaved changes";
            let x = width - 20 - fonts::UI.width(label) as i32;
            self.ui.window().fill_circle(x - 12, TOOLBAR / 2, 4, p.accent);
            self.ui.label(x, fonts::UI.centered_top(0, TOOLBAR), label, p.text_secondary);
        }

        // The bar, then the editor.
        let top = self.draw_bar();
        let area = Rect::new(0, top, width, height - top - STATUS_BAR);
        if !asking && let Some(event) = event {
            self.editor_input(event, area);
        }
        if matches!(self.bar, Bar::Find { .. }) {
            self.update_matches();
            self.editor.found = self.matches.2.clone();
        } else {
            self.editor.found.clear();
        }
        let colors = Colors::new(&p);
        let focused = self.ui.focused() == Some(EDITOR) && !asking;
        self.editor.draw(self.ui.window(), area, &colors, focused);
        self.draw_find_count();

        // The status bar.
        let top = height - STATUS_BAR;
        self.ui.window().fill_rect(0, top, width, STATUS_BAR, p.chrome);
        self.ui.window().fill_rect(0, top, width, 1, p.stroke);
        let (line, column) = self.editor.position();
        let selected = self.editor.buffer.selection().len();
        let indent = if self.editor.indent.tabs { String::from("Tabs") } else { format!("Spaces: {}", self.editor.indent.width) };
        let mut position = format!("Ln {line}, Col {column}");
        if selected > 0 {
            position.push_str(&format!(" ({selected} selected)"));
        }
        let position = format!(
            "{position}   ·   {}   ·   {indent}   ·   {}",
            editor::family_name(self.editor.lang),
            if self.format.crlf { "CRLF" } else { "LF" }
        );
        let text_y = fonts::CAPTION.centered_top(top, STATUS_BAR);
        self.ui.text(14, text_y, &position, &fonts::CAPTION, p.text_secondary);
        let note = if self.status.is_empty() { "Ctrl+S saves   ·   Ctrl+F finds   ·   Ctrl+G goes to a line   ·   Ctrl+/ comments" } else { &self.status };
        let note_x = width - 14 - fonts::CAPTION.width(note) as i32;
        self.ui.text(note_x.max(14 + fonts::CAPTION.width(&position) as i32 + 24), text_y, note, &fonts::CAPTION, p.text_secondary);

        self.draw_question();
        self.update_title();
        self.ui.present();
    }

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
                self.ui.text(panel.x + 24, panel.y + 20, "Open a file", &fonts::SUBTITLE, p.text);
                self.ui.label(panel.x + 24, panel.y + 52, "Files in this folder", p.text_secondary);
                let items: Vec<(&str, &str)> = files.iter().map(|(name, size)| (name.as_str(), size.as_str())).collect();
                let area = Rect::new(panel.x + 24, panel.y + 80, panel.w - 48, panel.h - 156);
                let mut chosen = self.ui.list(FILES, area, &items, list).map(|i| files[i].0.clone());
                let buttons_y = panel.bottom() - 56;
                if self.ui.button(OPEN_CHOSEN, Rect::new(panel.right() - 24 - 96, buttons_y, 96, 36), "Open", Style::Primary) {
                    chosen = list.selected.and_then(|i| files.get(i)).map(|(name, _)| name.clone());
                }
                let cancelled = self.ui.button(CANCEL, Rect::new(panel.right() - 24 - 96 - 8 - 96, buttons_y, 96, 36), "Cancel", Style::Normal) || self.ui.take_key(keys::ESCAPE);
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
