//! The desktop's built-in apps: Terminal, Task Manager (in `taskman`), Files, a text
//! viewer and About.

use alloc::boxed::Box;
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, Ordering::Relaxed};

use super::icons::{self, Icon, Symbol};
use super::surface::{BODY, CAPTION, Color, MONO, Surface, TITLE, UI, corners};
use super::theme::{RADIUS, SMALL_RADIUS, palette};
use crate::fat::Entry;
use crate::{console, fs, interrupts, keyboard, memory, process, scheduler};


const MIB: u64 = 1024 * 1024;

pub enum Action {
    Nothing,
    /// The app changed; draw it again.
    Repaint,
    /// Open another window.
    Open(NewWindow),
    /// The user started dragging the file or folder at this path out of
    /// the window: the desktop carries it from here.
    Carry(String),
}

/// Something that runs in a window.
pub trait App: Send {
    /// Draws the app into its window's picture.
    fn paint(&mut self, surface: &mut Surface);

    /// Called every frame, with `second` set once a second. Returns
    /// whether the app needs drawing again.
    fn refresh(&mut self, _second: bool) -> bool {
        false
    }

    /// The left button went down at (x, y) in the window's picture.
    fn click(&mut self, _x: i32, _y: i32) -> Action {
        Action::Nothing
    }

    /// The mouse moved to (x, y): over the window while it's in front, or
    /// anywhere while the button is held after a click in it.
    fn mouse_move(&mut self, _x: i32, _y: i32) -> Action {
        Action::Nothing
    }

    /// The left button came back up, after a click in the window.
    fn mouse_up(&mut self, _x: i32, _y: i32) -> Action {
        Action::Nothing
    }

    /// A key was pressed while the window was in front.
    fn key(&mut self, _key: u8) -> Action {
        Action::Nothing
    }

    /// A key went down, repeated (held) or came up while the window was in
    /// front: every key but the desktop's own, even those that type
    /// nothing, like Shift. A key coming up is told to the window that saw
    /// it go down, and a window that loses the keyboard is told its keys
    /// came up. For a key that types something, `key` follows.
    fn stroke(&mut self, _stroke: keyboard::Stroke) {}

    /// The modifier keys held (`keyboard::MOD_SHIFT` and the rest) changed
    /// by a key the window wasn't told of.
    fn modifiers(&mut self, _modifiers: u32) {}

    /// A character was typed in a layout like Hindi's (only to programs'
    /// windows: see `keyboard::wants_text`).
    fn text(&mut self, _c: char) -> Action {
        Action::Nothing
    }

    /// The mouse wheel turned over the window: positive `rows` scroll down.
    fn scroll(&mut self, _rows: i32) -> Action {
        Action::Nothing
    }

    /// The window's picture is now `width` by `height`; `paint` follows.
    fn resized(&mut self, _width: usize, _height: usize) {}

    /// The window came to the front (and gets the keyboard), or stopped
    /// being there.
    fn focus_changed(&mut self, _focused: bool) {}

    /// The right or middle button went down (or up) at (x, y) in the
    /// window's picture (Genesis's own apps have no use for them yet).
    fn other_button(&mut self, _x: i32, _y: i32, _button: Button, _pressed: bool) -> Action {
        Action::Nothing
    }

    /// The mouse, which was over the window's content, has left it.
    fn mouse_left(&mut self) {}

    /// Whether the window may change size.
    fn resizable(&self) -> bool {
        true
    }

    /// The smallest the window may be resized to.
    fn min_size(&self) -> (usize, usize) {
        (240, 120)
    }

    /// Whether the window should go away now (its program closed it).
    fn closed(&self) -> bool {
        false
    }

    /// The settings changed (the colours, say); `paint` follows.
    fn settings_changed(&mut self) {}

    /// A new title for the window, if the app changed it.
    fn title(&mut self) -> Option<String> {
        None
    }

    /// The user clicked the close button. Returns whether the window
    /// should go now; an app can say no and close it later itself.
    fn close(&mut self) -> bool {
        true
    }

    /// Whether it's a program's window, which may hold unsaved work (the
    /// built-in ones never do).
    fn is_program(&self) -> bool {
        false
    }

    /// The folder something dropped at (x, y) would go into, if the window
    /// shows folders (Files).
    fn drop_folder(&self, _x: i32, _y: i32) -> Option<String> {
        None
    }

    /// Something being dragged is over the window at (x, y), or has left
    /// it (None): show where it would land.
    fn carry_over(&mut self, _at: Option<(i32, i32)>) -> Action {
        Action::Nothing
    }

    /// Whether a file dropped on the window opens in it (its program asked
    /// for them).
    fn takes_files(&self) -> bool {
        false
    }

    /// The file at `path` was dropped at (x, y); only if `takes_files`.
    fn dropped(&mut self, _path: &str, _x: i32, _y: i32) {}

    /// Files were moved or copied by dragging: look again. `note` says
    /// what happened, for the window they were dropped on.
    fn files_changed(&mut self, _note: Option<&str>) {}

    /// Whether the app draws its own title bar and edges (a Linux program
    /// that didn't ask Genesis to, as Wine's windows): the desktop then
    /// draws none, only the shadow and the rounded corners.
    fn frameless(&self) -> bool {
        false
    }

    /// The biggest the window may be resized to (0 for no limit).
    fn max_size(&self) -> (usize, usize) {
        (0, 0)
    }

    /// Where the desktop has the window now; `resized` follows.
    fn placed(&mut self, _placed: Placed) {}

    /// The window came back out of the dock.
    fn restored(&mut self) {}

    /// What the app has asked of its window since it was last asked (a
    /// program with a title bar of its own: to be dragged, maximized...).
    fn requests(&mut self) -> Vec<Request> {
        Vec::new()
    }
}

/// A window's edges, as bits (Wayland's numbers, from xdg-shell).
pub mod edge {
    pub const TOP: u32 = 1;
    pub const BOTTOM: u32 = 2;
    pub const LEFT: u32 = 4;
    pub const RIGHT: u32 = 8;
}

/// Where the desktop has a window: filling the screen, or snapped against
/// some of its edges (`edge`'s bits).
#[derive(Clone, Copy, PartialEq, Eq, Default)]
pub struct Placed {
    pub maximized: bool,
    pub tiled: u32,
}

/// What a program that draws its own title bar asks of its window.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Request {
    /// To follow the mouse until its button comes up (the title bar was
    /// pressed).
    Move,
    /// To be resized by the mouse, by these edges (`edge`'s bits).
    Resize(u32),
    /// To fill the screen, or to stop.
    Maximize(bool),
    /// To go into the dock.
    Minimize,
    /// The desktop's menu for the window, at (x, y) in its picture.
    Menu(i32, i32),
    /// It drew itself this big, knowing the size it was last given: the
    /// window becomes that size.
    Size(usize, usize),
}

/// The mouse's other buttons.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Button {
    Right,
    Middle,
}

/// What dropping something does: where it goes, and whether it's copied
/// there rather than moved.
pub struct CarryPlan {
    pub target: String,
    pub copy: bool,
}

/// A folder's name as the user knows it: its last part, or the drive's.
fn place_name(folder: &str) -> String {
    match folder.trim_end_matches('/').rsplit('/').next() {
        Some("data") if folder.trim_end_matches('/') == "/data" => String::from("Data"),
        Some("boot") if folder.trim_end_matches('/') == "/boot" => String::from("Genesis"),
        Some(name) if !name.is_empty() => String::from(name),
        _ => String::from("All drives"),
    }
}

/// What dropping `source` into `folder` would do: move it there on the same
/// drive, or copy it onto another drive (or from one that can't be
/// changed), or anywhere when `copy` (Ctrl held). None if it would stay
/// where it is; the reason if it can't go there.
pub fn plan_carry(source: &str, folder: &str, copy: bool) -> Result<Option<CarryPlan>, String> {
    let name = source.rsplit('/').next().unwrap_or(source);
    let parent = match source.rsplit_once('/') {
        Some(("", _)) | None => "/",
        Some((parent, _)) => parent,
    };
    let drive = |path: &str| path.trim_start_matches('/').split('/').next().unwrap_or("").to_ascii_lowercase();
    let inside = |path: &str| {
        path.eq_ignore_ascii_case(source)
            || (path.len() > source.len() && path.as_bytes()[..source.len()].eq_ignore_ascii_case(source.as_bytes()) && path.as_bytes()[source.len()] == b'/')
    };
    if inside(folder) {
        return if folder.eq_ignore_ascii_case(source) { Ok(None) } else { Err(String::from("A folder can't go inside itself")) };
    }
    if !fs::writable(folder) {
        return Err(format!("Nothing can be put in {}", place_name(folder)));
    }
    let copy = copy || drive(source) != drive(folder) || !fs::writable(parent);
    let here = parent.eq_ignore_ascii_case(folder);
    if here && !copy {
        return Ok(None);
    }
    let mut target = fs::absolute(folder, name);
    if fs::exists(&target) {
        if !copy {
            return Err(format!("{} has a {name} already", place_name(folder)));
        }
        let (stem, extension) = match name.rfind('.') {
            Some(dot) if dot > 0 && !fs::is_dir(source) => (&name[..dot], &name[dot..]),
            _ => (name, ""),
        };
        let mut number = 1;
        loop {
            let tried = if number == 1 { format!("{stem} (copy){extension}") } else { format!("{stem} (copy {number}){extension}") };
            target = fs::absolute(folder, &tried);
            if !fs::exists(&target) {
                break;
            }
            number += 1;
            if number > 99 {
                return Err(format!("{} has too many copies of {name}", place_name(folder)));
            }
        }
    }
    Ok(Some(CarryPlan { target, copy }))
}

/// What `plan` will do, said before it's done: "Move to Pictures".
pub fn plan_hint(plan: &CarryPlan) -> String {
    let folder = plan.target.rsplit_once('/').map_or("/", |(folder, _)| if folder.is_empty() { "/" } else { folder });
    format!("{} to {}", if plan.copy { "Copy" } else { "Move" }, place_name(folder))
}

/// Moves or copies `source` as `plan` says. Says what happened.
pub fn carry(source: &str, plan: &CarryPlan) -> Result<String, String> {
    let name = plan.target.rsplit('/').next().unwrap_or(&plan.target);
    let folder = plan.target.rsplit_once('/').map_or("/", |(folder, _)| if folder.is_empty() { "/" } else { folder });
    let done = if plan.copy { fs::copy(source, &plan.target) } else { fs::move_to(source, &plan.target) };
    match done {
        Ok(()) => Ok(format!("{} {name} to {}.", if plan.copy { "Copied" } else { "Moved" }, place_name(folder))),
        Err(problem) => Err(format!("Couldn't {} {name}: {problem}.", if plan.copy { "copy" } else { "move" })),
    }
}

/// Opens the file at `path` in `program` (one that takes a file to open,
/// as Notes and Photos do). Says what happened.
pub fn open_with(program: &str, path: &str) -> Result<String, String> {
    let name = path.rsplit('/').next().unwrap_or(path);
    let folder = path.rsplit_once('/').map_or("/", |(folder, _)| if folder.is_empty() { "/" } else { folder });
    let module = process::find(program).ok_or_else(|| format!("{program} isn't installed"))?;
    let id = process::spawn(program, process::module_file(module), path, folder).map_err(|problem| format!("Couldn't start {program}: {problem}"))?;
    scheduler::detach(id);
    Ok(format!("Opening {name}"))
}

/// How far (in pixels, across plus down) the mouse moves with the button
/// held before a click on something becomes dragging it.
const CARRY_DISTANCE: i32 = 6;

/// A card with a thin border, for grouping things.
fn card(surface: &mut Surface, x: i32, y: i32, w: i32, h: i32) {
    surface.fill_round_rect(x, y, w, h, RADIUS, palette().card);
    surface.round_outline(x, y, w, h, RADIUS, palette().stroke, 255);
}

/// Draws a thin scrollbar down the right edge, if there's more than fits.
fn scrollbar(surface: &mut Surface, top: i32, height: i32, first: usize, visible: usize, total: usize) {
    if total <= visible {
        return;
    }
    let x = surface.width as i32 - 8;
    let thumb_height = (height as usize * visible / total).max(24) as i32;
    let thumb_top = top + ((height - thumb_height) as usize * first / (total - visible)) as i32;
    surface.fill_round_rect(x, thumb_top, 4, thumb_height, 2, palette().text_tertiary);
}

/// Where `first` ends up after scrolling `rows`, given `total` rows of
/// which `visible` fit.
fn scrolled(first: usize, rows: i32, visible: usize, total: usize) -> usize {
    first.saturating_add_signed(rows as isize).min(total.saturating_sub(visible))
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Terminal,
    Monitor,
    Files,
    About,
}

pub struct NewWindow {
    pub title: String,
    pub width: usize,
    pub height: usize,
    pub app: Box<dyn App>,
    pub kind: Option<Kind>,
    pub icon: Icon,
}

/// A Files window showing the folder `path`.
pub fn files_at(path: &str) -> NewWindow {
    let mut window = create(Kind::Files);
    window.app = Box::new(FilesWindow::new(path));
    window
}

/// The width of Files' sidebar of places.
const PLACES_WIDTH: i32 = 172;
const PLACE_ROW: i32 = 32;

/// Files with a sidebar of places (every drive, and the desktop's folder),
/// glass in the window in front; the folder it's showing beside it.
struct FilesWindow {
    files: Files,
    /// The folder view's own picture, drawn beside the sidebar.
    inner: Surface,
    hovered_place: Option<usize>,
    /// The place something dragged is over.
    drop_place: Option<usize>,
}

impl FilesWindow {
    fn new(path: &str) -> FilesWindow {
        FilesWindow { files: Files::new(path), inner: Surface::new(1, 1), hovered_place: None, drop_place: None }
    }

    /// The places: a name, an icon and a folder each.
    fn places() -> Vec<(String, Icon, String)> {
        let mut places = alloc::vec![(String::from("All drives"), Icon::Files, String::from("/"))];
        if fs::is_dir("/data/Desktop") {
            places.push((String::from("Desktop"), Icon::Folder, String::from("/data/Desktop")));
        }
        for mount in fs::mounts().iter() {
            let name = match mount.name.as_str() {
                "data" => String::from("Data"),
                "boot" => String::from("Genesis"),
                other => String::from(other),
            };
            places.push((name, Icon::Folder, format!("/{}", mount.name)));
        }
        places
    }

    fn place_at(y: i32, count: usize) -> Option<usize> {
        let index = usize::try_from((y - 44).div_euclid(PLACE_ROW)).ok()?;
        (y >= 44 && index < count).then_some(index)
    }
}

impl App for FilesWindow {
    fn paint(&mut self, surface: &mut Surface) {
        let (width, height) = (surface.width, surface.height);
        let inner_width = width.saturating_sub(PLACES_WIDTH as usize).max(1);
        if (self.inner.width, self.inner.height) != (inner_width, height) {
            self.inner = Surface::new(inner_width, height);
        }
        self.files.paint(&mut self.inner);
        surface.blit(&self.inner, PLACES_WIDTH, 0);

        // The sidebar: glass, with the places on it.
        let p = palette();
        surface.fill_rect(0, 0, PLACES_WIDTH, height as i32, p.sidebar);
        surface.fill_rect(PLACES_WIDTH - 1, 0, 1, height as i32, p.stroke);
        surface.draw_text(18, 16, "Places", CAPTION, p.text_tertiary, None);
        let places = FilesWindow::places();
        // The place the folder shown is in: the longest that holds it.
        let current = places
            .iter()
            .enumerate()
            .filter(|(_, (_, _, path))| self.files.path == *path || (path.len() > 1 && self.files.path.starts_with(&format!("{path}/"))))
            .max_by_key(|(_, (_, _, path))| path.len())
            .map(|(i, _)| i);
        for (index, (name, icon, _)) in places.iter().enumerate() {
            let y = 44 + index as i32 * PLACE_ROW;
            if self.drop_place == Some(index) {
                surface.round_rect(8, y + 2, PLACES_WIDTH - 16, PLACE_ROW - 4, SMALL_RADIUS, p.accent, 46, corners::ALL);
                surface.round_outline(8, y + 2, PLACES_WIDTH - 16, PLACE_ROW - 4, SMALL_RADIUS, p.accent, 255);
            } else if current == Some(index) {
                surface.round_rect(8, y + 2, PLACES_WIDTH - 16, PLACE_ROW - 4, SMALL_RADIUS, p.hover, if p.dark { 40 } else { 24 }, corners::ALL);
            } else if self.hovered_place == Some(index) {
                surface.round_rect(8, y + 2, PLACES_WIDTH - 16, PLACE_ROW - 4, SMALL_RADIUS, p.hover, if p.dark { 20 } else { 12 }, corners::ALL);
            }
            icons::draw(surface, *icon, 18, y + (PLACE_ROW - 18) / 2, 18);
            let label = UI.ellipsize(name, (PLACES_WIDTH - 60) as usize);
            surface.draw_text(46, UI.centered_top(y, PLACE_ROW), &label, UI, p.text, None);
        }
    }

    fn refresh(&mut self, second: bool) -> bool {
        self.files.refresh(second)
    }

    fn click(&mut self, x: i32, y: i32) -> Action {
        if x >= PLACES_WIDTH {
            return self.files.click(x - PLACES_WIDTH, y);
        }
        let places = FilesWindow::places();
        if let Some(index) = FilesWindow::place_at(y, places.len()) {
            self.files.path = places[index].2.clone();
            self.files.status = None;
            self.files.load();
            return Action::Repaint;
        }
        Action::Nothing
    }

    fn mouse_move(&mut self, x: i32, y: i32) -> Action {
        let hovered = if x < PLACES_WIDTH { FilesWindow::place_at(y, FilesWindow::places().len()) } else { None };
        let changed = hovered != self.hovered_place;
        self.hovered_place = hovered;
        match self.files.mouse_move(x - PLACES_WIDTH, y) {
            Action::Nothing if changed => Action::Repaint,
            action => action,
        }
    }

    fn mouse_up(&mut self, x: i32, y: i32) -> Action {
        self.files.mouse_up(x - PLACES_WIDTH, y)
    }

    fn key(&mut self, key: u8) -> Action {
        self.files.key(key)
    }

    fn scroll(&mut self, rows: i32) -> Action {
        self.files.scroll(rows)
    }

    fn resized(&mut self, width: usize, height: usize) {
        self.files.resized(width.saturating_sub(PLACES_WIDTH as usize), height);
    }

    fn min_size(&self) -> (usize, usize) {
        let (width, height) = self.files.min_size();
        (width + PLACES_WIDTH as usize, height)
    }

    fn settings_changed(&mut self) {
        self.files.settings_changed();
    }

    fn title(&mut self) -> Option<String> {
        self.files.title()
    }

    fn drop_folder(&self, x: i32, y: i32) -> Option<String> {
        if x >= PLACES_WIDTH {
            return self.files.drop_folder(x - PLACES_WIDTH, y);
        }
        let places = FilesWindow::places();
        match FilesWindow::place_at(y, places.len()) {
            Some(index) => Some(places[index].2.clone()),
            None => Some(self.files.path.clone()),
        }
    }

    fn carry_over(&mut self, at: Option<(i32, i32)>) -> Action {
        let places = FilesWindow::places();
        let place = at.filter(|&(x, _)| x < PLACES_WIDTH).and_then(|(_, y)| FilesWindow::place_at(y, places.len())).filter(|&i| places[i].2 != "/");
        let changed = place != self.drop_place;
        self.drop_place = place;
        let inner = at.filter(|&(x, _)| x >= PLACES_WIDTH).map(|(x, y)| (x - PLACES_WIDTH, y));
        match self.files.carry_over(inner) {
            Action::Nothing if changed => Action::Repaint,
            action => action,
        }
    }

    fn files_changed(&mut self, note: Option<&str>) {
        self.drop_place = None;
        self.files.files_changed(note);
    }
}

/// Opens the file at `path` as Files would: a program runs, pictures open
/// in Photos, videos in Video, source files in Code and text in Notes, and
/// other text in a viewer (returned, for the desktop to show). Says what
/// happened.
pub fn open_path(path: &str) -> Result<(String, Option<NewWindow>), String> {
    let name = path.rsplit('/').next().unwrap_or(path);
    let folder = path.rsplit_once('/').map_or("/", |(folder, _)| if folder.is_empty() { "/" } else { folder });
    // Videos can be big: Video reads them itself.
    if is_video(name)
        && let Some(module) = process::find("video")
    {
        let id = process::spawn("video", process::module_file(module), path, folder).map_err(|problem| format!("Couldn't start Video: {problem}"))?;
        scheduler::detach(id);
        return Ok((format!("Opening {name} in Video"), None));
    }
    if is_song(name)
        && let Some(module) = process::find("music")
    {
        let id = process::spawn("music", process::module_file(module), path, folder).map_err(|problem| format!("Couldn't start Music: {problem}"))?;
        scheduler::detach(id);
        return Ok((format!("Playing {name} in Music"), None));
    }
    if is_pdf(name)
        && let Some(module) = process::find("pdf")
    {
        let id = process::spawn("pdf", process::module_file(module), path, folder).map_err(|problem| format!("Couldn't start PDF: {problem}"))?;
        scheduler::detach(id);
        return Ok((format!("Opening {name}"), None));
    }
    if is_code(name)
        && let Some(module) = process::find("code")
    {
        let id = process::spawn("code", process::module_file(module), path, folder).map_err(|problem| format!("Couldn't start Code: {problem}"))?;
        scheduler::detach(id);
        return Ok((format!("Opening {name} in Code"), None));
    }
    let contents = fs::read(path).map_err(|problem| format!("Can't open {name}: {problem}"))?;
    if let Some(program) = name.strip_suffix(".elf") {
        let id = process::spawn(program, &contents, "", folder).map_err(|problem| format!("Couldn't start {program}: {problem}"))?;
        scheduler::detach(id);
        return Ok((format!("Started {program}"), None));
    }
    let opener = match () {
        _ if is_picture(name) => Some(("photos", "Photos")),
        _ if core::str::from_utf8(&contents).is_ok() => Some(("notes", "Notes")),
        _ => None,
    };
    if let Some((program, app_name)) = opener
        && let Some(module) = process::find(program)
    {
        let id = process::spawn(program, process::module_file(module), path, folder).map_err(|problem| format!("Couldn't start {app_name}: {problem}"))?;
        scheduler::detach(id);
        return Ok((format!("Opening {name} in {app_name}"), None));
    }
    match String::from_utf8(contents) {
        Ok(text) => Ok((format!("Opened {name}"), Some(NewWindow {
            title: String::from(name),
            width: 600,
            height: 400,
            app: Box::new(TextViewer::new(text)),
            kind: None,
            icon: Icon::Document,
        }))),
        Err(_) => Err(format!("Genesis has no app that opens {name}")),
    }
}

pub fn create(kind: Kind) -> NewWindow {
    let (title, (width, height), app, icon): (&str, _, Box<dyn App>, _) = match kind {
        Kind::Terminal => ("Terminal", Terminal::size(), Box::new(Terminal::new()), Icon::Terminal),
        Kind::Monitor => ("Task Manager", if roomy() { (760, 600) } else { (680, 500) }, Box::new(super::taskman::TaskManager::new()), Icon::Monitor),
        Kind::Files => ("Files", if roomy() { (980, 560) } else { (840, 460) }, Box::new(FilesWindow::new("/")), Icon::Files),
        Kind::About => ("About Genesis", (500, 300), Box::new(About), Icon::About),
    };
    NewWindow { title: String::from(title), width, height, app, kind: Some(kind), icon }
}

/// The shell's console, shown in a window.
struct Terminal;

/// The console moves into the terminal's window only once; closing and
/// reopening the window keeps what's in it.
static CONSOLE_MOVED: AtomicBool = AtomicBool::new(false);

/// Whether the screen is big enough (1600 by 900 or more) for roomier
/// windows.
fn roomy() -> bool {
    let screen = console::screen_surface();
    screen.width >= 1600 && screen.height >= 900
}

impl Terminal {
    fn size() -> (usize, usize) {
        if roomy() { (960, 600) } else { (800, 480) }
    }

    fn new() -> Terminal {
        if !CONSOLE_MOVED.swap(true, Relaxed) {
            let (width, height) = Terminal::size();
            console::move_to_window(width, height);
        }
        Terminal
    }
}

impl App for Terminal {
    fn paint(&mut self, surface: &mut Surface) {
        console::copy_into(surface);
    }

    fn refresh(&mut self, _second: bool) -> bool {
        console::take_changed()
    }

    // Typing goes straight to the shell; only paging reaches here.
    fn key(&mut self, key: u8) -> Action {
        let page = console::visible_rows() as isize - 1;
        match key {
            keyboard::PAGE_UP => console::scroll(-page),
            keyboard::PAGE_DOWN => console::scroll(page),
            _ => {}
        }
        Action::Nothing
    }

    fn scroll(&mut self, rows: i32) -> Action {
        console::scroll(rows as isize);
        Action::Nothing
    }

    fn resized(&mut self, width: usize, height: usize) {
        console::resize(width, height);
    }
}

/// Browses folders, and organizes them. Click to select, double-click (or
/// Enter) to open: a folder opens, a program runs, and text opens in Notes.
/// The toolbar makes folders, renames, cuts, copies, pastes and deletes, as
/// do Ctrl+N, F2, Ctrl+X, Ctrl+C, Ctrl+V and Delete (pasting what was cut
/// moves it). The arrow keys move the
/// highlight, and Backspace goes up a folder.
struct Files {
    path: String,
    entries: Vec<Entry>,
    status: Option<String>,
    /// The first entry shown, the highlighted one, and the one under the
    /// mouse.
    first: usize,
    selected: usize,
    hovered: Option<usize>,
    /// The toolbar button under the mouse.
    hovered_button: Option<FileButton>,
    /// How many entries fit, as of the last paint.
    visible: usize,
    /// The entry last clicked, and when (in timer ticks): a second click
    /// soon after opens it.
    last_click: Option<(usize, u64)>,
    /// Renaming an entry: its name, the name typed so far, and whether
    /// that's still the whole old name (typing then replaces it).
    renaming: Option<(String, String, bool)>,
    /// Delete was pressed once, and asks to be pressed again.
    confirm_delete: bool,
    /// The window's width, as of the last paint (for finding the buttons).
    last_width: i32,
    /// Where the button went down on an entry, while it's held: moving far
    /// enough from there picks the entry up to drag it.
    pressed: Option<(usize, i32, i32)>,
    /// The folder something dragged is over.
    drop_row: Option<usize>,
}

/// What was copied or cut, for pasting into another folder (or another
/// Files window).
static FILE_CLIPBOARD: crate::sync::Mutex<Option<Clipped>> = crate::sync::Mutex::new(None);

#[derive(Clone)]
struct Clipped {
    path: String,
    /// Cut, so pasting moves it.
    cut: bool,
}

const FILES_TOOLBAR: i32 = 52;
const FILES_HEADER: i32 = 28;
const FILES_ROW: i32 = 32;
const FILES_FOOTER: i32 = 30;
const UP_BUTTON: (i32, i32, i32, i32) = (12, 10, 32, 32);
const MAX_NAME: usize = 100;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum FileButton {
    NewFolder,
    Rename,
    Cut,
    Copy,
    Paste,
    Delete,
}

impl FileButton {
    const ALL: [FileButton; 6] = [FileButton::NewFolder, FileButton::Rename, FileButton::Cut, FileButton::Copy, FileButton::Paste, FileButton::Delete];

    fn label(self, confirming: bool) -> &'static str {
        match self {
            FileButton::NewFolder => "New folder",
            FileButton::Rename => "Rename",
            FileButton::Cut => "Cut",
            FileButton::Copy => "Copy",
            FileButton::Paste => "Paste",
            FileButton::Delete if confirming => "Delete?",
            FileButton::Delete => "Delete",
        }
    }
}

impl Files {
    fn new(path: &str) -> Files {
        let mut files = Files {
            path: String::from(path),
            entries: Vec::new(),
            status: None,
            first: 0,
            selected: 0,
            hovered: None,
            hovered_button: None,
            visible: 1,
            last_click: None,
            renaming: None,
            confirm_delete: false,
            last_width: 0,
            pressed: None,
            drop_row: None,
        };
        files.load();
        files
    }

    fn load(&mut self) {
        (self.first, self.selected, self.hovered) = (0, 0, None);
        (self.renaming, self.confirm_delete, self.last_click) = (None, false, None);
        match fs::list(&self.path) {
            Ok(mut entries) => {
                entries.sort_by_key(|e| (!e.is_dir, e.name.to_ascii_lowercase()));
                self.entries = entries;
            }
            Err(problem) => {
                self.entries.clear();
                self.status = Some(format!("Can't open {}: {problem}", self.path));
            }
        }
    }

    /// Reloads the folder, highlighting the entry called `name`.
    fn reload_at(&mut self, name: &str) {
        self.load();
        if let Some(index) = self.entries.iter().position(|e| e.name.eq_ignore_ascii_case(name)) {
            self.select(index);
        }
    }

    fn list_top() -> i32 {
        FILES_TOOLBAR + FILES_HEADER
    }

    /// The entry at height `y` in the window, if any.
    fn entry_at(&self, y: i32) -> Option<usize> {
        let row = usize::try_from((y - Files::list_top()).div_euclid(FILES_ROW)).ok()?;
        let index = self.first + row;
        (row < self.visible && index < self.entries.len()).then_some(index)
    }

    /// Highlights entry `index`, scrolling so it's in view.
    fn select(&mut self, index: usize) {
        self.selected = index.min(self.entries.len().saturating_sub(1));
        if self.selected < self.first {
            self.first = self.selected;
        } else if self.selected >= self.first + self.visible {
            self.first = self.selected + 1 - self.visible;
        }
    }

    fn selected_entry(&self) -> Option<&Entry> {
        self.entries.get(self.selected).filter(|_| self.path != "/")
    }

    /// The toolbar buttons, right-aligned in a window `width` wide.
    fn buttons(&self, width: i32) -> Vec<(FileButton, (i32, i32, i32, i32))> {
        let mut right = width - 12;
        let mut buttons: Vec<_> = FileButton::ALL
            .iter()
            .rev()
            .map(|&button| {
                let w = UI.width(button.label(false)) as i32 + 26;
                right -= w;
                let rect = (right, 10, w, 32);
                right -= 6;
                (button, rect)
            })
            .collect();
        buttons.reverse();
        buttons
    }

    fn enabled(&self, button: FileButton) -> bool {
        let writable = fs::writable(&self.path);
        match button {
            FileButton::NewFolder => writable,
            FileButton::Rename | FileButton::Cut | FileButton::Delete => writable && self.selected_entry().is_some(),
            FileButton::Copy => self.selected_entry().is_some(),
            FileButton::Paste => writable && FILE_CLIPBOARD.lock().is_some(),
        }
    }

    fn press(&mut self, button: FileButton) -> Action {
        if !self.enabled(button) {
            return Action::Nothing;
        }
        if button != FileButton::Delete {
            self.confirm_delete = false;
        }
        match button {
            FileButton::NewFolder => self.new_folder(),
            FileButton::Rename => self.start_rename(),
            FileButton::Cut => self.copy(true),
            FileButton::Copy => self.copy(false),
            FileButton::Paste => self.paste(),
            FileButton::Delete => self.delete(),
        }
        Action::Repaint
    }

    /// Makes a folder called "New folder" (or "New folder 2", ...) and
    /// starts renaming it.
    fn new_folder(&mut self) {
        let name = self.unused_name("New folder", "");
        match fs::make_dir(&fs::absolute(&self.path, &name)) {
            Ok(()) => {
                self.reload_at(&name);
                self.status = Some(String::from("Type a name for the folder, then press Enter."));
                self.start_rename();
            }
            Err(problem) => self.status = Some(format!("Couldn't make a folder: {problem}")),
        }
    }

    /// Unpacks a zip archive (`name`, holding `data`) into a new folder
    /// beside it, named after it. Paths that would lead out of the folder
    /// (`..`, absolute ones) are skipped, and an archive that unpacks to
    /// more than 512 MiB or 10,000 files isn't (a "zip bomb").
    fn unzip(&mut self, name: &str, data: &[u8]) {
        use genesis_image::zip;
        const MOST_FILES: usize = 10_000;
        const MOST_BYTES: u64 = 512 << 20;
        const MOST_PER_FILE: usize = 64 << 20;
        let entries = match zip::entries(data, MOST_FILES) {
            Ok(entries) => entries,
            Err(problem) => {
                self.status = Some(format!("Can't unpack {name}: {problem}."));
                return;
            }
        };
        let total: u64 = entries.iter().map(|e| e.size).sum();
        if total > MOST_BYTES {
            self.status = Some(format!("Can't unpack {name}: it would take {} MB, more than Genesis unpacks at once.", total >> 20));
            return;
        }
        let folder = self.unused_name(&name[..name.len() - 4], "");
        let root = fs::absolute(&self.path, &folder);
        if let Err(problem) = fs::make_dir(&root) {
            self.status = Some(format!("Can't unpack {name}: {problem}."));
            return;
        }
        let (mut unpacked, mut skipped, mut failed) = (0usize, 0usize, None);
        for entry in &entries {
            let Some(parts) = zip::safe_path(&entry.name) else {
                skipped += 1;
                continue;
            };
            let folders = if entry.is_dir { &parts[..] } else { &parts[..parts.len() - 1] };
            let mut path = root.clone();
            for part in folders {
                path = fs::absolute(&path, part);
                if !fs::is_dir(&path)
                    && let Err(problem) = fs::make_dir(&path)
                {
                    failed.get_or_insert(format!("{}: {problem}", entry.name));
                }
            }
            if entry.is_dir {
                continue;
            }
            let file = fs::absolute(&path, parts[parts.len() - 1]);
            match zip::extract(data, entry, MOST_PER_FILE).map_err(String::from).and_then(|contents| fs::write(&file, &contents).map_err(String::from)) {
                Ok(()) => unpacked += 1,
                Err(problem) => {
                    failed.get_or_insert(format!("{}: {problem}", entry.name));
                }
            }
        }
        self.reload_at(&folder);
        let skipped = if skipped > 0 { format!(" (skipped {skipped} whose paths led outside it)") } else { String::new() };
        self.status = Some(match failed {
            None => format!("Unpacked {unpacked} files into {folder}{skipped}."),
            Some(problem) => format!("Unpacked {unpacked} files into {folder}{skipped}; couldn't unpack {problem}."),
        });
    }

    /// `stem` + `extension`, or with " 2", " 3", ... after the stem if that's
    /// taken.
    fn unused_name(&self, stem: &str, extension: &str) -> String {
        let taken = |name: &str| self.entries.iter().any(|e| e.name.eq_ignore_ascii_case(name));
        let mut name = format!("{stem}{extension}");
        let mut number = 2;
        while taken(&name) {
            name = format!("{stem} {number}{extension}");
            number += 1;
        }
        name
    }

    fn start_rename(&mut self) {
        if let Some(entry) = self.selected_entry() {
            let name = entry.name.clone();
            self.renaming = Some((name.clone(), name, true));
        }
    }

    /// Typing while renaming. Returns false for keys it doesn't use.
    fn rename_key(&mut self, key: u8) -> bool {
        let Some((old, text, whole)) = &mut self.renaming else { return false };
        match key {
            keyboard::ESCAPE => self.renaming = None,
            b'\n' => {
                let (old, new) = (old.clone(), text.trim().to_string());
                if new.is_empty() || new == old {
                    self.renaming = None;
                    return true;
                }
                match fs::rename(&fs::absolute(&self.path, &old), &new) {
                    Ok(()) => {
                        self.reload_at(&new);
                        self.status = Some(format!("Renamed {old} to {new}."));
                    }
                    Err(problem) => self.status = Some(format!("Couldn't rename it: {problem}.")),
                }
            }
            keyboard::BACKSPACE if *whole => (text.clear(), *whole = false).1,
            keyboard::BACKSPACE => {
                text.pop();
            }
            keyboard::LEFT | keyboard::RIGHT | keyboard::END | keyboard::HOME => *whole = false,
            b' '..=b'~' if !b"/\\:*?\"<>|".contains(&key) => {
                if *whole {
                    (text.clear(), *whole = false).1;
                }
                if text.len() < MAX_NAME {
                    text.push(key as char);
                }
            }
            _ => {}
        }
        true
    }

    /// Copies the highlighted entry, or cuts it (`cut`), for pasting.
    fn copy(&mut self, cut: bool) {
        if let Some(entry) = self.selected_entry() {
            let name = entry.name.clone();
            *FILE_CLIPBOARD.lock() = Some(Clipped { path: fs::absolute(&self.path, &name), cut });
            self.status = Some(if cut {
                format!("Cut {name}. Paste it into another folder on /data to move it there.")
            } else {
                format!("Copied {name}. Paste it into any folder on /data.")
            });
        }
    }

    /// Pastes what was copied, as "name (copy)" if the name's taken here,
    /// or moves what was cut.
    fn paste(&mut self) {
        let Some(Clipped { path: source, cut }) = FILE_CLIPBOARD.lock().clone() else { return };
        let name = source.rsplit('/').next().unwrap_or(&source).to_string();
        if cut {
            let target = fs::absolute(&self.path, &name);
            if target.eq_ignore_ascii_case(&source) {
                self.status = Some(format!("{name} is in this folder already."));
                return;
            }
            match fs::move_to(&source, &target) {
                Ok(()) => {
                    *FILE_CLIPBOARD.lock() = None;
                    self.reload_at(&name);
                    self.status = Some(format!("Moved {name} here."));
                }
                Err(problem) => self.status = Some(format!("Couldn't move {name}: {problem}.")),
            }
            return;
        }
        let target_name = if self.entries.iter().any(|e| e.name.eq_ignore_ascii_case(&name)) {
            let (stem, extension) = match name.rfind('.') {
                Some(dot) if dot > 0 && !fs::is_dir(&source) => (&name[..dot], &name[dot..]),
                _ => (name.as_str(), ""),
            };
            self.unused_name(&format!("{stem} (copy)"), extension)
        } else {
            name.clone()
        };
        match fs::copy(&source, &fs::absolute(&self.path, &target_name)) {
            Ok(()) => {
                self.reload_at(&target_name);
                self.status = Some(format!("Pasted {target_name}."));
            }
            Err(problem) => self.status = Some(format!("Couldn't paste {name}: {problem}.")),
        }
    }

    /// The first press asks; the second deletes.
    fn delete(&mut self) {
        let Some(entry) = self.selected_entry() else { return };
        let name = entry.name.clone();
        let what = if entry.is_dir { "and everything in it" } else { "for good" };
        if !self.confirm_delete {
            self.confirm_delete = true;
            self.status = Some(format!("Delete {name} {what}? Press Delete again to confirm, or Esc."));
            return;
        }
        self.confirm_delete = false;
        let index = self.selected;
        match fs::remove_all(&fs::absolute(&self.path, &name)) {
            Ok(()) => {
                self.load();
                self.select(index);
                self.status = Some(format!("Deleted {name}."));
            }
            Err(problem) => self.status = Some(format!("Couldn't delete {name}: {problem}.")),
        }
    }

    fn go_up(&mut self) -> Action {
        if self.path == "/" {
            return Action::Nothing;
        }
        self.path = fs::absolute(&self.path, "..");
        self.status = None;
        self.load();
        Action::Repaint
    }

    fn open(&mut self, entry: &Entry) -> Action {
        let path = fs::absolute(&self.path, &entry.name);
        if entry.is_dir {
            self.path = path;
            self.status = None;
            self.load();
            return Action::Repaint;
        }
        // Videos can be big: Video reads them itself.
        if is_video(&entry.name)
            && let Some(module) = process::find("video")
        {
            self.status = Some(match process::spawn("video", process::module_file(module), &path, &self.path) {
                Ok(id) => {
                    scheduler::detach(id);
                    format!("Opened {} in Video.", entry.name)
                }
                Err(problem) => format!("Couldn't start Video: {problem}"),
            });
            return Action::Repaint;
        }
        if is_pdf(&entry.name)
            && let Some(module) = process::find("pdf")
        {
            self.status = Some(match process::spawn("pdf", process::module_file(module), &path, &self.path) {
                Ok(id) => {
                    scheduler::detach(id);
                    format!("Opened {}.", entry.name)
                }
                Err(problem) => format!("Couldn't start PDF: {problem}"),
            });
            return Action::Repaint;
        }
        if is_code(&entry.name)
            && let Some(module) = process::find("code")
        {
            self.status = Some(match process::spawn("code", process::module_file(module), &path, &self.path) {
                Ok(id) => {
                    scheduler::detach(id);
                    format!("Opened {} in Code.", entry.name)
                }
                Err(problem) => format!("Couldn't start Code: {problem}"),
            });
            return Action::Repaint;
        }
        if is_song(&entry.name)
            && let Some(module) = process::find("music")
        {
            self.status = Some(match process::spawn("music", process::module_file(module), &path, &self.path) {
                Ok(id) => {
                    scheduler::detach(id);
                    format!("Playing {} in Music.", entry.name)
                }
                Err(problem) => format!("Couldn't start Music: {problem}"),
            });
            return Action::Repaint;
        }
        let contents = match fs::read(&path) {
            Ok(contents) => contents,
            Err(problem) => {
                self.status = Some(format!("Can't open {}: {problem}", entry.name));
                return Action::Repaint;
            }
        };
        // A zip archive: unpacked into a folder beside it.
        if entry.name.to_ascii_lowercase().ends_with(".zip") && genesis_image::zip::is_zip(&contents) {
            self.unzip(&entry.name, &contents);
            return Action::Repaint;
        }
        if let Some(name) = entry.name.strip_suffix(".elf") {
            self.status = Some(match process::spawn(name, &contents, "", &self.path) {
                Ok(id) => {
                    scheduler::detach(id);
                    format!("Started {name}.")
                }
                Err(problem) => format!("Couldn't start {name}: {problem}"),
            });
            return Action::Repaint;
        }
        // Pictures open in the picture viewer, text in Notes (if they're on
        // the boot drive).
        let opener = match () {
            _ if is_picture(&entry.name) => Some(("photos", "Photos")),
            _ if core::str::from_utf8(&contents).is_ok() => Some(("notes", "Notes")),
            _ => None,
        };
        if let Some((program, app_name)) = opener
            && let Some(module) = process::find(program)
        {
            self.status = Some(match process::spawn(program, process::module_file(module), &path, &self.path) {
                Ok(id) => {
                    scheduler::detach(id);
                    format!("Opened {} in {app_name}.", entry.name)
                }
                Err(problem) => format!("Couldn't start {app_name}: {problem}"),
            });
            return Action::Repaint;
        }
        match String::from_utf8(contents) {
            Ok(text) => Action::Open(NewWindow {
                title: entry.name.clone(),
                width: 600,
                height: 400,
                app: Box::new(TextViewer::new(text)),
                kind: None,
                icon: Icon::Document,
            }),
            Err(_) => {
                self.status = Some(format!("Genesis has no app that opens {}.", entry.name));
                Action::Repaint
            }
        }
    }

    /// The path as "Genesis › data › notes".
    fn draw_address(&self, surface: &mut Surface, x: i32, y: i32, w: i32, h: i32) {
        surface.fill_round_rect(x, y, w, h, SMALL_RADIUS, palette().card);
        surface.round_outline(x, y, w, h, SMALL_RADIUS, palette().stroke, 255);
        icons::draw(surface, Icon::Folder, x + 10, y + (h - 16) / 2, 16);
        let mut tx = x + 34;
        let text_y = BODY.centered_top(y, h);
        let parts = core::iter::once("Genesis").chain(self.path.split('/').filter(|p| !p.is_empty()));
        for (i, part) in parts.enumerate() {
            if i > 0 {
                icons::symbol(surface, Symbol::Chevron, tx + 2, y + (h - 10) / 2, 10, palette().text_tertiary);
                tx += 18;
            }
            if tx > x + w - 20 {
                break;
            }
            tx = surface.draw_text(tx, text_y, part, BODY, palette().text, Some(palette().card)) + 6;
        }
    }

    fn draw_buttons(&self, surface: &mut Surface) {
        for (button, (x, y, w, h)) in self.buttons(surface.width as i32) {
            let enabled = self.enabled(button);
            let armed = button == FileButton::Delete && self.confirm_delete;
            let hovered = enabled && self.hovered_button == Some(button);
            if armed {
                let red = palette().close_red;
                surface.fill_round_rect(x, y, w, h, SMALL_RADIUS, if hovered { red } else { red.mix(palette().layer, 30) });
            } else {
                surface.round_rect(x, y, w, h, SMALL_RADIUS, palette().hover, if hovered { 30 } else { 12 }, corners::ALL);
                surface.round_outline(x, y, w, h, SMALL_RADIUS, palette().stroke, 255);
            }
            let color = match () {
                _ if armed => Color(255, 255, 255),
                _ if enabled => palette().text,
                _ => palette().text_tertiary,
            };
            let label = button.label(armed);
            let text_x = x + (w - UI.width(label) as i32) / 2;
            surface.draw_text(text_x, UI.centered_top(y, h), label, UI, color, None);
        }
    }

    /// The name being typed, in place of the entry's name in row `y`.
    fn draw_rename_field(&self, surface: &mut Surface, y: i32, right: i32) {
        let Some((_, text, whole)) = &self.renaming else { return };
        let (x, fy, w, h) = (42, y + 3, right - 42, FILES_ROW - 6);
        surface.fill_round_rect(x, fy, w, h, SMALL_RADIUS, palette().layer);
        surface.round_outline(x, fy, w, h, SMALL_RADIUS, palette().accent, 255);
        let shown = BODY.ellipsize(text, (w - 20) as usize);
        let text_y = BODY.centered_top(fy, h);
        if *whole {
            let tw = BODY.width(&shown) as i32;
            surface.fill_rect(x + 7, fy + 4, tw + 2, h - 8, palette().accent.mix(palette().layer, 120));
        }
        let end = surface.draw_text(x + 8, text_y, &shown, BODY, palette().text, None);
        surface.fill_rect(end + 1, fy + 5, 1, h - 10, palette().text);
    }
}

fn file_icon(entry: &Entry) -> Icon {
    let lower = entry.name.to_ascii_lowercase();
    if entry.is_dir {
        Icon::Folder
    } else if lower.ends_with(".elf") {
        Icon::Program
    } else if is_picture(&lower) {
        Icon::Picture
    } else if is_song(&lower) {
        Icon::Music
    } else if is_pdf(&lower) {
        Icon::Pdf
    } else if is_code(&lower) {
        Icon::Code
    } else {
        Icon::Document
    }
}

fn file_size(bytes: u64) -> String {
    match bytes {
        0..1024 => format!("{bytes} bytes"),
        1024..1_048_576 => format!("{} KB", bytes.div_ceil(1024)),
        _ => {
            let tenths = bytes * 10 / 1_048_576;
            format!("{}.{} MB", tenths / 10, tenths % 10)
        }
    }
}

impl App for Files {
    fn paint(&mut self, surface: &mut Surface) {
        surface.fill(palette().layer);
        let width = surface.width as i32;
        self.last_width = width;

        // The toolbar: up a folder, where we are, and what can be done.
        let (ux, uy, uw, uh) = UP_BUTTON;
        if self.path != "/" {
            surface.round_rect(ux, uy, uw, uh, SMALL_RADIUS, palette().hover, 16, corners::ALL);
        }
        let arrow = if self.path == "/" { palette().text_tertiary } else { palette().text };
        icons::symbol(surface, Symbol::Up, ux + 8, uy + 8, 16, arrow);
        let buttons_left = self.buttons(width).first().map_or(width - 12, |(_, rect)| rect.0);
        self.draw_address(surface, ux + uw + 8, uy, (buttons_left - 10 - ux - uw - 8).max(40), uh);
        self.draw_buttons(surface);

        // The list, on a card.
        let footer = surface.height as i32 - FILES_FOOTER;
        let list_top = Files::list_top();
        surface.fill_rect(0, FILES_TOOLBAR, width, footer - FILES_TOOLBAR, palette().card);
        surface.fill_rect(0, FILES_TOOLBAR, width, 1, palette().stroke);
        surface.draw_text(48, CAPTION.centered_top(FILES_TOOLBAR, FILES_HEADER), "Name", CAPTION, palette().text_secondary, None);
        let size_x = width - 120;
        surface.draw_text(size_x, CAPTION.centered_top(FILES_TOOLBAR, FILES_HEADER), "Size", CAPTION, palette().text_secondary, None);
        // When each was changed, if there's room.
        let date_x = (width >= 560).then_some(width - 310);
        let name_end = date_x.unwrap_or(size_x);
        if let Some(x) = date_x {
            surface.draw_text(x, CAPTION.centered_top(FILES_TOOLBAR, FILES_HEADER), "Modified", CAPTION, palette().text_secondary, None);
        }
        surface.fill_rect(12, list_top - 1, width - 24, 1, palette().stroke);

        self.visible = ((footer - list_top) / FILES_ROW).max(1) as usize;
        for (index, entry) in self.entries.iter().enumerate().skip(self.first).take(self.visible) {
            let y = list_top + (index - self.first) as i32 * FILES_ROW;
            if Some(index) == self.drop_row {
                surface.round_rect(6, y + 2, width - 20, FILES_ROW - 4, SMALL_RADIUS, palette().accent, 46, corners::ALL);
                surface.round_outline(6, y + 2, width - 20, FILES_ROW - 4, SMALL_RADIUS, palette().accent, 255);
            } else if index == self.selected {
                surface.fill_round_rect(6, y + 2, width - 20, FILES_ROW - 4, SMALL_RADIUS, palette().selected);
                surface.fill_round_rect(6, y + 9, 3, FILES_ROW - 18, 1, palette().accent);
            } else if Some(index) == self.hovered {
                surface.round_rect(6, y + 2, width - 20, FILES_ROW - 4, SMALL_RADIUS, palette().hover, 12, corners::ALL);
            }
            icons::draw(surface, file_icon(entry), 18, y + (FILES_ROW - 20) / 2, 20);
            if index == self.selected && self.renaming.is_some() {
                self.draw_rename_field(surface, y, name_end - 16);
            } else {
                let name = BODY.ellipsize(&entry.name, (name_end - 60) as usize);
                surface.draw_text(48, BODY.centered_top(y, FILES_ROW), &name, BODY, palette().text, None);
            }
            if let (Some(x), Some(date)) = (date_x, entry.modified_text()) {
                surface.draw_text(x, BODY.centered_top(y, FILES_ROW), &date, BODY, palette().text_secondary, None);
            }
            if !entry.is_dir {
                let size = file_size(entry.size as u64);
                surface.draw_text(size_x, BODY.centered_top(y, FILES_ROW), &size, BODY, palette().text_secondary, None);
            }
        }
        if self.entries.is_empty() && self.status.is_none() {
            surface.draw_text(48, list_top + 12, "This folder is empty.", BODY, palette().text_secondary, None);
        }
        scrollbar(surface, list_top, footer - list_top, self.first, self.visible, self.entries.len());

        // The status bar.
        surface.fill_rect(0, footer, width, 1, palette().stroke);
        let count = match self.entries.len() {
            1 => String::from("1 item"),
            n => format!("{n} items"),
        };
        let status = self.status.as_deref().unwrap_or(&count);
        let status = CAPTION.ellipsize(status, (width - 28) as usize);
        let color = if self.confirm_delete { palette().close_red } else { palette().text_secondary };
        surface.draw_text(14, CAPTION.centered_top(footer, FILES_FOOTER), &status, CAPTION, color, Some(palette().layer));
    }

    fn click(&mut self, x: i32, y: i32) -> Action {
        let (ux, uy, uw, uh) = UP_BUTTON;
        if (ux..ux + uw).contains(&x) && (uy..uy + uh).contains(&y) {
            return self.go_up();
        }
        if y < FILES_TOOLBAR {
            if let Some((button, _)) = self
                .buttons(self.last_width)
                .into_iter()
                .find(|&(_, (bx, by, bw, bh))| (bx..bx + bw).contains(&x) && (by..by + bh).contains(&y))
            {
                return self.press(button);
            }
            return Action::Nothing;
        }
        let Some(index) = self.entry_at(y) else {
            return Action::Nothing;
        };
        // A click elsewhere finishes renaming, as Enter does.
        if self.renaming.is_some() && index != self.selected {
            self.rename_key(b'\n');
        }
        self.confirm_delete = false;
        let now = interrupts::ticks();
        let double = self.last_click.is_some_and(|(last, at)| last == index && now - at <= DOUBLE_CLICK_TICKS);
        self.last_click = if double { None } else { Some((index, now)) };
        self.select(index);
        if double && self.renaming.is_none() {
            if let Some(entry) = self.entries.get(index).cloned() {
                return self.open(&entry);
            }
        }
        // (Drives, in "All drives", stay where they are.)
        self.pressed = (self.renaming.is_none() && self.path != "/").then_some((index, x, y));
        Action::Repaint
    }

    fn mouse_up(&mut self, _x: i32, _y: i32) -> Action {
        self.pressed = None;
        Action::Nothing
    }

    fn drop_folder(&self, _x: i32, y: i32) -> Option<String> {
        if let Some(index) = self.entry_at(y)
            && self.entries[index].is_dir
        {
            return Some(fs::absolute(&self.path, &self.entries[index].name));
        }
        Some(self.path.clone())
    }

    fn carry_over(&mut self, at: Option<(i32, i32)>) -> Action {
        let row = at.and_then(|(_, y)| self.entry_at(y)).filter(|&i| self.entries[i].is_dir);
        if row == self.drop_row {
            return Action::Nothing;
        }
        self.drop_row = row;
        Action::Repaint
    }

    fn files_changed(&mut self, note: Option<&str>) {
        let (first, name) = (self.first, self.entries.get(self.selected).map(|e| e.name.clone()));
        let status = self.status.take();
        self.load();
        if let Some(name) = name
            && let Some(index) = self.entries.iter().position(|e| e.name.eq_ignore_ascii_case(&name))
        {
            self.selected = index;
        }
        self.first = first.min(self.entries.len().saturating_sub(self.visible));
        self.drop_row = None;
        self.status = note.map(String::from).or(status);
    }

    fn mouse_move(&mut self, x: i32, y: i32) -> Action {
        // Held on an entry and moved: picked up.
        if let Some((index, px, py)) = self.pressed
            && (x - px).abs() + (y - py).abs() > CARRY_DISTANCE
        {
            self.pressed = None;
            self.last_click = None;
            if let Some(entry) = self.entries.get(index) {
                return Action::Carry(fs::absolute(&self.path, &entry.name));
            }
        }
        let hovered = self.entry_at(y);
        let button = if y < FILES_TOOLBAR {
            self.buttons(self.last_width)
                .into_iter()
                .find(|&(_, (bx, by, bw, bh))| (bx..bx + bw).contains(&x) && (by..by + bh).contains(&y))
                .map(|(button, _)| button)
        } else {
            None
        };
        if hovered == self.hovered && button == self.hovered_button {
            return Action::Nothing;
        }
        (self.hovered, self.hovered_button) = (hovered, button);
        Action::Repaint
    }

    fn key(&mut self, key: u8) -> Action {
        if self.rename_key(key) {
            return Action::Repaint;
        }
        if self.confirm_delete && !matches!(key, keyboard::DELETE | b'\n') {
            self.confirm_delete = false;
            self.status = None;
            if key == keyboard::ESCAPE {
                return Action::Repaint;
            }
        }
        let page = self.visible.saturating_sub(1).max(1);
        match key {
            keyboard::UP => self.select(self.selected.saturating_sub(1)),
            keyboard::DOWN => self.select(self.selected + 1),
            keyboard::PAGE_UP => self.select(self.selected.saturating_sub(page)),
            keyboard::PAGE_DOWN => self.select(self.selected + page),
            keyboard::HOME => self.select(0),
            keyboard::END => self.select(usize::MAX),
            b'\n' if self.confirm_delete => return self.press(FileButton::Delete),
            b'\n' => {
                if let Some(entry) = self.entries.get(self.selected).cloned() {
                    return self.open(&entry);
                }
            }
            keyboard::BACKSPACE => return self.go_up(),
            keyboard::DELETE => return self.press(FileButton::Delete),
            keyboard::F2 => return self.press(FileButton::Rename),
            CTRL_X => return self.press(FileButton::Cut),
            CTRL_C => return self.press(FileButton::Copy),
            CTRL_V => return self.press(FileButton::Paste),
            CTRL_N => return self.press(FileButton::NewFolder),
            _ => return Action::Nothing,
        }
        Action::Repaint
    }

    fn scroll(&mut self, rows: i32) -> Action {
        self.first = scrolled(self.first, rows, self.visible, self.entries.len());
        Action::Repaint
    }

    fn min_size(&self) -> (usize, usize) {
        (640, 300)
    }
}

/// Ctrl+letter arrives as the letter's place in the alphabet.
const CTRL_C: u8 = 3;
const CTRL_N: u8 = 14;
const CTRL_V: u8 = 22;
const CTRL_X: u8 = 24;
/// Two clicks this close together (in timer ticks) are a double-click.
const DOUBLE_CLICK_TICKS: u64 = 450 * interrupts::TIMER_HZ / 1000;
/// Shows a text file, wrapping long lines to the window's width.
struct TextViewer {
    text: String,
    /// The text cut into rows that fit, as of the last paint.
    rows: Vec<String>,
    /// The first row shown, and how many fit.
    first: usize,
    visible: usize,
}

const VIEWER_ROW: i32 = 20;
const VIEWER_MARGIN: i32 = 18;

impl TextViewer {
    fn new(text: String) -> TextViewer {
        TextViewer { text, rows: Vec::new(), first: 0, visible: 1 }
    }

    fn wrap(&mut self, columns: usize) {
        self.rows.clear();
        for line in self.text.lines() {
            let chars: Vec<char> = line.chars().collect();
            if chars.is_empty() {
                self.rows.push(String::new());
            }
            for piece in chars.chunks(columns.max(1)) {
                self.rows.push(piece.iter().collect());
            }
        }
    }
}

impl App for TextViewer {
    fn paint(&mut self, surface: &mut Surface) {
        surface.fill(palette().layer);
        self.wrap((surface.width - 2 * VIEWER_MARGIN as usize - 8) / MONO.char_width());
        self.visible = ((surface.height as i32 - 2 * VIEWER_MARGIN) / VIEWER_ROW).max(1) as usize;
        self.first = self.first.min(self.rows.len().saturating_sub(self.visible));
        for (i, row) in self.rows.iter().skip(self.first).take(self.visible).enumerate() {
            let y = VIEWER_MARGIN + i as i32 * VIEWER_ROW;
            surface.draw_text(VIEWER_MARGIN, y, row, MONO, palette().text, Some(palette().layer));
        }
        let height = surface.height as i32 - 16;
        scrollbar(surface, 8, height, self.first, self.visible, self.rows.len());
    }

    fn key(&mut self, key: u8) -> Action {
        let page = self.visible.saturating_sub(1).max(1) as i32;
        let rows = match key {
            keyboard::UP => -1,
            keyboard::DOWN => 1,
            keyboard::PAGE_UP => -page,
            keyboard::PAGE_DOWN => page,
            keyboard::HOME => i32::MIN / 2,
            keyboard::END => i32::MAX / 2,
            _ => return Action::Nothing,
        };
        self.scroll(rows)
    }

    fn scroll(&mut self, rows: i32) -> Action {
        self.first = scrolled(self.first, rows, self.visible, self.rows.len());
        Action::Repaint
    }
}

struct About;

impl App for About {
    fn paint(&mut self, surface: &mut Surface) {
        surface.fill(palette().layer);
        icons::draw(surface, Icon::Logo, 28, 28, 64);
        surface.draw_text(110, 30, crate::OS_NAME, TITLE, palette().text, Some(palette().layer));
        let version = format!("Version {}", crate::OS_VERSION.trim_start_matches('v'));
        surface.draw_text(112, 68, &version, BODY, palette().text_secondary, Some(palette().layer));

        let lines = ["An operating system written from scratch in Rust.", "The bootloader, kernel, drivers and desktop are all our own."];
        let mut y = 116;
        for text in lines {
            surface.draw_text(28, y, text, BODY, palette().text, Some(palette().layer));
            y += 22;
        }

        let width = surface.width as i32 - 56;
        card(surface, 28, y + 14, width, 96);
        let cores = scheduler::cores().iter().flatten().count();
        let ram = memory::stats().total / MIB;
        let screen = console::screen_surface();
        let facts = [
            ("Processor", format!("{cores} cores")),
            ("Memory", format!("{ram} MiB")),
            ("Display", format!("{} × {}", screen.width, screen.height)),
        ];
        let mut row = y + 26;
        for (name, value) in facts {
            surface.draw_text(44, row, name, BODY, palette().text_secondary, Some(palette().card));
            surface.draw_text(160, row, &value, BODY, palette().text, Some(palette().card));
            row += 24;
        }
    }

    fn resizable(&self) -> bool {
        false
    }
}

/// Whether a file is a picture Photos opens, by its name.
/// Whether `name` is a PDF.
pub fn is_pdf(name: &str) -> bool {
    name.to_ascii_lowercase().ends_with(".pdf")
}

/// Whether `name` is source code, which Code opens (the languages it
/// colours: programs/code/src/syntax.rs, without plain text and Markdown).
pub fn is_code(name: &str) -> bool {
    let lower = name.rsplit('/').next().unwrap_or(name).to_ascii_lowercase();
    const EXTENSIONS: [&str; 48] = [
        "rs", "c", "h", "cpp", "cc", "cxx", "hpp", "hh", "hxx", "ino", "py", "pyw", "pyi", "js", "mjs", "cjs", "jsx", "ts", "tsx", "mts", "cts", "go", "java", "cs", "sh",
        "bash", "zsh", "ps1", "psm1", "psd1", "json", "jsonc", "toml", "lock", "ini", "cfg", "conf", "inf", "properties", "yml", "yaml", "html", "htm", "xhtml", "xml", "xaml", "plist",
        "css",
    ];
    lower == "makefile" || lower.rsplit_once('.').is_some_and(|(_, extension)| EXTENSIONS.contains(&extension))
}

/// Whether `name` is a song Music opens.
pub fn is_song(name: &str) -> bool {
    let name = name.to_ascii_lowercase();
    [".flac", ".wav", ".opus", ".ogg", ".oga", ".mp3", ".m4a", ".aac"].iter().any(|e| name.ends_with(e))
}

pub fn is_picture(name: &str) -> bool {
    let name = name.to_ascii_lowercase();
    [".bmp", ".png", ".jpg", ".jpeg", ".gif", ".webp", ".svg"].iter().any(|extension| name.ends_with(extension))
}

/// Videos the Video app plays: WebM (and IVF, libvpx's test files).
pub fn is_video(name: &str) -> bool {
    let name = name.to_ascii_lowercase();
    [".webm", ".ivf"].iter().any(|extension| name.ends_with(extension))
}
