//! Desktop icons: the drives, then whatever is in the Desktop folder on the
//! data drive (/data/Desktop), in a column down the right of the screen.
//! Click one to choose it; double-click to open it (a drive or folder in
//! Files, a file in its app). The right mouse button offers more.

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use super::{BAR_HEIGHT, DOCK_HEIGHT, DOCK_MARGIN, DOUBLE_CLICK, Desktop, Rect, inside};
use crate::gui::icons::{self, Icon};
use crate::gui::surface::{BLACK, CAPTION, Color, Surface, WHITE, corners};
use crate::gui::theme::palette;
use crate::{fs, interrupts};

const CELL_W: i32 = 96;
const CELL_H: i32 = 96;
const ICON: i32 = 52;
/// The folder on the data drive shown on the desktop.
pub(super) const DESKTOP_FOLDER: &str = "/data/Desktop";

#[derive(Clone, PartialEq, Eq)]
pub(super) enum ItemKind {
    Drive,
    Folder,
    File,
}

#[derive(Clone, PartialEq, Eq)]
pub(super) struct Item {
    pub name: String,
    pub path: String,
    pub kind: ItemKind,
}

pub struct Shelf {
    pub items: Vec<Item>,
    pub selected: Option<usize>,
    /// The icon clicked last, and when, for double-clicks.
    last_click: Option<(usize, u64)>,
    /// Shown or hidden (from the desktop's menu).
    pub shown: bool,
    /// Where the button went down on an icon, while it's held: moving far
    /// enough picks it up to drag it.
    pub press: Option<(usize, i32, i32)>,
}

impl Shelf {
    pub fn new() -> Shelf {
        Shelf { items: Vec::new(), selected: None, last_click: None, shown: true, press: None }
    }
}

/// What a drive's mount name is shown as.
fn drive_name(mount: &str) -> String {
    match mount {
        "data" => String::from("Data"),
        "boot" => String::from("Genesis"),
        other => {
            let mut name = String::from(other);
            if let Some(first) = name.get_mut(..1) {
                first.make_ascii_uppercase();
            }
            name
        }
    }
}

impl Desktop {
    /// Looks again at the drives and the Desktop folder; redraws if they
    /// changed.
    pub(super) fn rescan_shelf(&mut self) {
        let mut items: Vec<Item> = fs::mounts()
            .iter()
            .map(|m| Item { name: drive_name(&m.name), path: format!("/{}", m.name), kind: ItemKind::Drive })
            .collect();
        if let Ok(mut entries) = fs::list(DESKTOP_FOLDER) {
            entries.sort_by(|a, b| b.is_dir.cmp(&a.is_dir).then_with(|| a.name.to_ascii_lowercase().cmp(&b.name.to_ascii_lowercase())));
            for entry in entries.into_iter().take(40) {
                let kind = if entry.is_dir { ItemKind::Folder } else { ItemKind::File };
                items.push(Item { path: format!("{DESKTOP_FOLDER}/{}", entry.name), name: entry.name, kind });
            }
        }
        if items != self.shelf.items {
            let reach = self.shelf_reach();
            self.shelf.items = items;
            self.shelf.selected = None;
            self.damage(reach);
            self.damage(self.shelf_reach());
        }
    }

    /// Where icon `index` is: in columns down the right, from the top.
    fn shelf_cell(&self, index: usize) -> Rect {
        let rows = ((self.height - BAR_HEIGHT - DOCK_HEIGHT - DOCK_MARGIN - 40) / CELL_H).max(1);
        let (column, row) = (index as i32 / rows, index as i32 % rows);
        (self.width - 16 - (column + 1) * CELL_W, BAR_HEIGHT + 16 + row * CELL_H, CELL_W, CELL_H)
    }

    /// Everything drawing the icons touches.
    pub(super) fn shelf_reach(&self) -> Rect {
        if self.shelf.items.is_empty() {
            return (0, 0, 0, 0);
        }
        let first = self.shelf_cell(0);
        let columns = (0..self.shelf.items.len()).map(|i| self.shelf_cell(i).0).min().unwrap_or(first.0);
        let bottom = (0..self.shelf.items.len()).map(|i| self.shelf_cell(i).1 + CELL_H).max().unwrap_or(first.1);
        (columns - 4, first.1 - 4, self.width - columns + 4, bottom - first.1 + 8)
    }

    /// The icon under (x, y), if they're shown.
    pub(super) fn shelf_at(&self, x: i32, y: i32) -> Option<usize> {
        if !self.shelf.shown {
            return None;
        }
        (0..self.shelf.items.len()).find(|&i| inside(self.shelf_cell(i), x, y))
    }

    /// A click on the desktop itself (not a window): chooses an icon, opens
    /// it on a double-click, or clears the choice.
    pub(super) fn shelf_click(&mut self, x: i32, y: i32) {
        let now = interrupts::ticks();
        let index = self.shelf_at(x, y);
        let double = index.is_some() && self.shelf.last_click.is_some_and(|(last, at)| Some(last) == index && now - at <= DOUBLE_CLICK);
        self.shelf.last_click = index.map(|i| (i, now));
        self.shelf.press = index.filter(|_| !double).map(|i| (i, x, y));
        if self.shelf.selected != index {
            self.shelf.selected = index;
            self.damage(self.shelf_reach());
        }
        if double && let Some(item) = index.and_then(|i| self.shelf.items.get(i).cloned()) {
            self.shelf.last_click = None;
            self.run_action(super::popup::Action::Open(item.path));
        }
    }

    /// The icons, on the wallpaper (under every window).
    pub(super) fn draw_shelf(&mut self) {
        if !self.shelf.shown {
            return;
        }
        let p = palette();
        let items = self.shelf.items.clone();
        for (index, item) in items.iter().enumerate() {
            let cell @ (cx, cy, cw, _) = self.shelf_cell(index);
            let selected = self.shelf.selected == Some(index);
            let frame = &mut self.frame;
            if selected {
                frame.round_rect(cell.0 + 4, cell.1, cell.2 - 8, cell.3 - 4, 12, WHITE, if p.dark { 46 } else { 90 }, corners::ALL);
                frame.round_outline(cell.0 + 4, cell.1, cell.2 - 8, cell.3 - 4, 12, WHITE, 70);
            }
            let (ix, iy) = (cx + (cw - ICON) / 2, cy + 8);
            match item.kind {
                ItemKind::Drive => drive_icon(frame, ix, iy, ICON, item.path == "/boot"),
                ItemKind::Folder => icons::draw(frame, Icon::Folder, ix, iy, ICON),
                ItemKind::File if crate::gui::apps::is_picture(&item.name) => icons::draw(frame, Icon::Picture, ix, iy, ICON),
                ItemKind::File => icons::draw(frame, Icon::Document, ix, iy, ICON),
            }
            // The name, white with a soft dark edge, readable on any wallpaper.
            let label = CAPTION.ellipsize(&item.name, (cw - 8) as usize);
            let lx = cx + (cw - CAPTION.width(&label) as i32) / 2;
            let ly = iy + ICON + 6;
            for (dx, dy) in [(1, 1), (0, 1), (1, 0), (-1, 0), (0, -1)] {
                frame.draw_text(lx + dx, ly + dy, &label, CAPTION, BLACK, None);
            }
            frame.draw_text(lx, ly, &label, CAPTION, WHITE, None);
        }
    }
}

/// A drive: a silver box with a light, or Genesis's own (the boot drive).
fn drive_icon(frame: &mut Surface, x: i32, y: i32, size: i32, genesis: bool) {
    let (bx, by, bw, bh) = (x + size / 12, y + size / 4, size * 10 / 12, size / 2);
    let (top, bottom) = (Color(232, 234, 240), Color(168, 172, 184));
    let r = size / 10;
    let px = crate::gui::surface::shape::PX;
    let (sx, sy, sw, sh, sr) = (bx * px, by * px, bw * px, bh * px, r * px);
    frame.draw_shape_with((bx, by, bx + bw, by + bh), 255, |qx, qy| crate::gui::surface::shape::round_rect(qx, qy, sx, sy, sw, sh, sr), |_, qy| {
        top.mix(bottom, ((qy - by).clamp(0, bh) * 255 / bh.max(1)) as u8)
    });
    frame.round_outline(bx, by, bw, bh, r, BLACK, 60);
    frame.fill_round_rect(bx + bw / 8, by + bh * 2 / 3, bw / 2, bh / 8 + 1, 2, Color(120, 124, 136));
    let light = if genesis { palette().accent } else { Color(70, 210, 120) };
    frame.fill_circle((bx + bw * 7 / 8) * 16, (by + bh * 3 / 4) * 16, (size / 22).max(2) * 16, light);
    if genesis {
        icons::draw(frame, Icon::Logo, bx + bw / 2 - size / 8, by + 3, size / 4);
    }
}
