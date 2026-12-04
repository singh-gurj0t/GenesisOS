//! Dragging files and folders: picked up from Files or the desktop, and let
//! go in a folder (a row or the sidebar in Files, a Files window's own
//! folder, a folder or drive icon, or the desktop itself), on a program
//! that opens files dropped on it, or on the dock's icon for one. On the
//! same drive it's moved; onto another (or from one that can't change, or
//! with Ctrl held) it's copied. Esc puts it back.

use alloc::format;
use alloc::string::{String, ToString};

use super::dock::Key;
use super::island::{Badge, Notice};
use super::shelf::{DESKTOP_FOLDER, ItemKind};
use super::{Desktop, Drag, Launch, Rect, overlap, pinned};
use crate::gui::apps::{self, Action};
use crate::gui::icons::{self, Icon, Symbol};
use crate::gui::surface::{CAPTION, UI, corners};
use crate::gui::theme::palette;
use crate::{fs, keyboard};

/// The programs that open a file given to them, for their dock icons.
const OPENS_FILES: [&str; 6] = ["notes", "photos", "video", "music", "pdf", "code"];
/// How far the pointer moves, with the button held on a desktop icon,
/// before the icon's picked up.
pub(super) const CARRY_DISTANCE: i32 = 6;

/// A file or folder being dragged.
pub(super) struct Carried {
    path: String,
    name: String,
    icon: Icon,
    /// What letting go here would do ("Move to Pictures"), or why it
    /// can't; and whether it can.
    hint: String,
    can: bool,
    /// The window it's over, to tell when it leaves.
    over: Option<usize>,
    /// Where its picture was drawn last.
    pub(super) drawn: Rect,
}

/// Where something dragged would land.
enum DropTarget {
    /// Into this folder.
    Folder(String),
    /// On window `id`, whose program opens files dropped on it.
    Window(usize),
    /// On a window that doesn't take files: its title.
    Refused(String),
    /// On the dock's icon for a program that opens files: its name, and
    /// the program.
    Program(String, &'static str),
    Nothing,
}

/// The app's part of a window title: "ideas.txt – Notes" is "Notes".
fn app_name(title: &str) -> &str {
    title.rsplit_once(" – ").map_or(title, |(_, app)| app)
}

impl Desktop {
    /// Starts carrying the file or folder at `path`.
    pub(super) fn start_carry(&mut self, path: String) {
        let name = path.rsplit('/').next().unwrap_or(&path).to_string();
        let icon = match () {
            _ if fs::is_dir(&path) => Icon::Folder,
            _ if apps::is_picture(&name) => Icon::Picture,
            _ if apps::is_song(&name) => Icon::Music,
            _ if apps::is_pdf(&name) => Icon::Pdf,
            _ if apps::is_code(&name) => Icon::Code,
            _ if name.to_ascii_lowercase().ends_with(".elf") => Icon::Program,
            _ => Icon::Document,
        };
        // (Letting go on the desktop puts it in its folder.)
        if !fs::is_dir(DESKTOP_FOLDER) && fs::writable("/data") {
            let _ = fs::make_dir(DESKTOP_FOLDER);
        }
        self.dragging = Some(Drag::Carry);
        self.carried = Some(Carried { path, name, icon, hint: String::new(), can: false, over: None, drawn: (0, 0, 0, 0) });
        // (Esc puts it back, even with the terminal in front.)
        self.route_keyboard();
        let (x, y) = self.cursor;
        self.carry_to(x, y);
    }

    /// The window under (x, y) that something carried would go into, by id.
    fn window_under(&self, x: i32, y: i32) -> Option<usize> {
        if self.over_shell(x, y) {
            return None;
        }
        let index = self.windows.iter().rposition(|w| w.contains(x, y))?;
        self.windows[index].content_contains(x, y).then_some(self.windows[index].id)
    }

    /// Tells window `id` where something carried is over it, or that it
    /// left (None).
    fn tell_carry_over(&mut self, id: usize, at: Option<(i32, i32)>) {
        if let Some(index) = self.windows.iter().position(|w| w.id == id) {
            let at = at.map(|(x, y)| self.windows[index].content_point(x, y));
            let action = self.windows[index].app.carry_over(at);
            self.apply(index, action);
        }
    }

    /// The pointer moved to (x, y) while carrying.
    pub(super) fn carry_to(&mut self, x: i32, y: i32) {
        let Some(was_over) = self.carried.as_ref().map(|c| c.over) else { return };
        let over = self.window_under(x, y);
        if let Some(left) = was_over.filter(|&id| Some(id) != over) {
            self.tell_carry_over(left, None);
        }
        if let Some(id) = over {
            self.tell_carry_over(id, Some((x, y)));
        }
        let target = self.drop_target(x, y);
        let (hint, can) = self.drop_hint(&target);
        let Some(carried) = &mut self.carried else { return };
        let (w, h) = ((UI.width(&carried.name).max(CAPTION.width(&hint)) as i32 + 58).clamp(140, 320), 48);
        // Beside the pointer, below and to the right unless that's off the
        // screen.
        let gx = if x + 14 + w <= self.width { x + 14 } else { x - 14 - w };
        let gy = if y + 16 + h <= self.height { y + 16 } else { y - 12 - h };
        let rect = (gx, gy, w, h);
        let old = carried.drawn;
        (carried.hint, carried.can, carried.over, carried.drawn) = (hint, can, over, rect);
        self.damage(old);
        self.damage(rect);
    }

    /// What's under (x, y) for something carried.
    fn drop_target(&self, x: i32, y: i32) -> DropTarget {
        if self.over_shell(x, y) {
            let launchers = pinned();
            return match self.dock_slot_at(x, y) {
                Some(Key::Pinned(index)) => match &launchers[index].launch {
                    Launch::Window(program) if OPENS_FILES.contains(program) => DropTarget::Program(launchers[index].name.clone(), program),
                    _ => DropTarget::Refused(launchers[index].name.clone()),
                },
                Some(Key::Window(id)) => match self.windows.iter().find(|w| w.id == id) {
                    Some(window) if window.app.takes_files() => DropTarget::Window(id),
                    Some(window) => DropTarget::Refused(window.title.clone()),
                    None => DropTarget::Nothing,
                },
                _ => DropTarget::Nothing,
            };
        }
        if let Some(index) = self.windows.iter().rposition(|w| w.contains(x, y)) {
            let window = &self.windows[index];
            if !window.content_contains(x, y) {
                return DropTarget::Nothing;
            }
            let (cx, cy) = window.content_point(x, y);
            if let Some(folder) = window.app.drop_folder(cx, cy) {
                return DropTarget::Folder(folder);
            }
            return if window.app.takes_files() { DropTarget::Window(window.id) } else { DropTarget::Refused(window.title.clone()) };
        }
        // The desktop: a folder or drive icon, or the desktop's own folder.
        match self.shelf_at(x, y).and_then(|i| self.shelf.items.get(i)) {
            Some(item) if item.kind != ItemKind::File => DropTarget::Folder(item.path.clone()),
            Some(_) => DropTarget::Nothing,
            None => DropTarget::Folder(String::from(DESKTOP_FOLDER)),
        }
    }

    /// What letting go on `target` would do, and whether it can.
    fn drop_hint(&self, target: &DropTarget) -> (String, bool) {
        let Some(carried) = &self.carried else { return (String::new(), false) };
        let copy = keyboard::modifiers() & keyboard::MOD_CTRL != 0;
        match target {
            DropTarget::Folder(folder) => match apps::plan_carry(&carried.path, folder, copy) {
                Ok(Some(plan)) => (apps::plan_hint(&plan), true),
                Ok(None) => (String::from("It's here already"), false),
                Err(why) => (why, false),
            },
            DropTarget::Window(id) => {
                let title = self.windows.iter().find(|w| w.id == *id).map_or("", |w| w.title.as_str());
                (format!("Open in {}", app_name(title)), true)
            }
            DropTarget::Refused(title) => (format!("{} doesn't open files", app_name(title)), false),
            DropTarget::Program(name, _) => (format!("Open in {name}"), true),
            DropTarget::Nothing => (String::new(), false),
        }
    }

    /// The button came up while carrying: lets go of it there.
    pub(super) fn drop_carried(&mut self) {
        let Some(carried) = self.carried.take() else { return };
        self.damage(carried.drawn);
        self.route_keyboard();
        if let Some(id) = carried.over {
            self.tell_carry_over(id, None);
        }
        let (x, y) = self.cursor;
        let copy = keyboard::modifiers() & keyboard::MOD_CTRL != 0;
        match self.drop_target(x, y) {
            DropTarget::Folder(folder) => {
                let plan = match apps::plan_carry(&carried.path, &folder, copy) {
                    Ok(Some(plan)) => plan,
                    Ok(None) => return,
                    Err(why) => return self.carry_failed(format!("Can't put {} there", carried.name), why),
                };
                match apps::carry(&carried.path, &plan) {
                    Ok(note) => self.files_moved(carried.over, Some(&note)),
                    Err(why) => {
                        // (A copy may have got part of the way.)
                        self.files_moved(None, None);
                        self.carry_failed(format!("Couldn't {} {}", if plan.copy { "copy" } else { "move" }, carried.name), why);
                    }
                }
            }
            DropTarget::Window(id) => {
                if let Some(index) = self.windows.iter().position(|w| w.id == id) {
                    let (cx, cy) = self.windows[index].content_point(x, y);
                    self.windows[index].app.dropped(&carried.path, cx, cy);
                    if self.windows[index].minimized {
                        self.unminimize(index);
                    } else {
                        self.focus(index);
                    }
                }
            }
            DropTarget::Program(_, program) => {
                if let Err(why) = apps::open_with(program, &carried.path) {
                    self.carry_failed(format!("Couldn't open {}", carried.name), why);
                }
            }
            DropTarget::Refused(_) | DropTarget::Nothing => {}
        }
    }

    /// Puts down what's carried without doing anything with it (Esc, or
    /// the screen locking).
    pub(super) fn cancel_carry(&mut self) {
        if let Some(carried) = self.carried.take() {
            self.damage(carried.drawn);
            self.route_keyboard();
            if let Some(id) = carried.over {
                self.tell_carry_over(id, None);
            }
        }
        if matches!(self.dragging, Some(Drag::Carry)) {
            self.dragging = None;
        }
    }

    /// Files were moved or copied: every window looks again (the one they
    /// went to, `over`, says what happened), and so do the desktop icons.
    fn files_moved(&mut self, over: Option<usize>, note: Option<&str>) {
        for index in 0..self.windows.len() {
            let told = note.filter(|_| Some(self.windows[index].id) == over);
            self.windows[index].app.files_changed(told);
            self.apply(index, Action::Repaint);
        }
        self.rescan_shelf();
    }

    fn carry_failed(&mut self, text: String, why: String) {
        self.notify(Notice::new(Badge::Symbol(Symbol::Drive), text, why), 4000);
    }

    /// What's carried, by the pointer: its icon and name, and what letting
    /// go would do.
    pub(super) fn draw_carried(&mut self, area: Rect) {
        let Some(carried) = &self.carried else { return };
        if !overlap(carried.drawn, area) {
            return;
        }
        let (x, y, w, h) = carried.drawn;
        let p = palette();
        let frame = &mut self.frame;
        frame.round_rect(x, y, w, h, 12, p.layer, 240, corners::ALL);
        frame.round_outline(x, y, w, h, 12, if carried.can { p.accent } else { p.stroke }, 255);
        icons::draw(frame, carried.icon, x + 12, y + (h - 26) / 2, 26);
        let name = UI.ellipsize(&carried.name, (w - 58) as usize);
        frame.draw_text(x + 48, y + 7, &name, UI, p.text, None);
        if !carried.hint.is_empty() {
            let hint = CAPTION.ellipsize(&carried.hint, (w - 58) as usize);
            let color = if carried.can { p.text_secondary } else { p.close_red };
            frame.draw_text(x + 48, y + 27, &hint, CAPTION, color, None);
        }
    }
}
