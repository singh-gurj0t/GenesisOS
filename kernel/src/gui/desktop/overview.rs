//! Task View (Win+Tab, or the dock's Task View button): every window glides
//! out of the way into a grid over the blurred wallpaper, its title under
//! it. Click one (or choose with the arrow keys and press Enter) and the
//! others slide back with it in front; Escape, Win+Tab or a click on the
//! wallpaper puts everything back as it was.

use alloc::vec::Vec;

use super::{BAR_HEIGHT, DOCK_HEIGHT, DOCK_MARGIN, Desktop, Rect, TITLE_ICON, WINDOW_RADIUS, draw_window_shadow, inside, lerp_rect, render_window};
use crate::gui::anim::{self, Spring};
use crate::gui::icons;
use crate::gui::surface::{BLACK, Surface, UI, WHITE, corners};
use crate::gui::theme::palette;
use crate::keyboard;

pub(super) struct Overview {
    progress: Spring,
    closing: bool,
    /// Each window shown (by id), with a picture of it.
    pictures: Vec<(usize, Surface)>,
    /// The window chosen with the arrow keys.
    selected: usize,
}

impl Desktop {
    pub(super) fn overview_open(&self) -> bool {
        self.overview.as_ref().is_some_and(|o| !o.closing)
    }

    pub(super) fn overview_visible(&self) -> bool {
        self.overview.is_some()
    }

    /// Opens Task View, or closes it if it's open.
    pub(super) fn toggle_overview(&mut self) {
        if self.overview_open() {
            return self.close_overview(None);
        }
        if self.start.open {
            self.open_start(false);
        }
        if self.popup_open() {
            self.close_popup();
        }
        let focused = self.focused();
        let pictures = self
            .windows
            .iter()
            .enumerate()
            .filter(|(_, w)| !w.minimized)
            .map(|(index, w)| (w.id, render_window(&self.glass, w, Some(index) == focused)))
            .collect::<Vec<_>>();
        let selected = pictures.len().saturating_sub(1);
        if self.backdrop.is_none() {
            self.backdrop = Some(crate::gui::wallpaper::backdrop(&self.wallpaper));
        }
        let mut progress = Spring::new(0, anim::SNAPPY);
        progress.set(1000);
        self.overview = Some(Overview { progress, closing: false, pictures, selected });
        self.damage_all();
    }

    /// Closes Task View, bringing window `chosen` (by id) to the front.
    pub(super) fn close_overview(&mut self, chosen: Option<usize>) {
        if let Some(id) = chosen
            && let Some(index) = self.windows.iter().position(|w| w.id == id)
        {
            self.focus(index);
        }
        if let Some(overview) = &mut self.overview {
            overview.closing = true;
            overview.progress.set(0);
        }
        self.damage_all();
    }

    pub(super) fn animate_overview(&mut self) -> bool {
        let Some(overview) = &mut self.overview else { return false };
        if !overview.progress.step() {
            return false;
        }
        if overview.closing && overview.progress.get() <= 4 {
            self.overview = None;
            if self.lock.is_none() {
                self.backdrop = None;
            }
        }
        self.damage_all();
        true
    }

    /// Where each window goes in the grid: as many columns as make it
    /// roughly square, each window as big as fits its cell (never bigger
    /// than it is).
    fn overview_targets(&self) -> Vec<(usize, Rect)> {
        let Some(overview) = &self.overview else { return Vec::new() };
        self.grid(&sizes(overview))
    }

    /// The grid for windows of these sizes (id, width, height).
    fn grid(&self, sizes: &[(usize, i32, i32)]) -> Vec<(usize, Rect)> {
        let count = sizes.len() as i32;
        if count == 0 {
            return Vec::new();
        }
        let columns = (1..=count).find(|c| c * c >= count).unwrap_or(1);
        let rows = (count + columns - 1) / columns;
        let area = (48, BAR_HEIGHT + 56, self.width - 96, self.height - BAR_HEIGHT - 56 - DOCK_HEIGHT - DOCK_MARGIN - 48);
        let (cell_w, cell_h) = (area.2 / columns, area.3 / rows);
        sizes
            .iter()
            .enumerate()
            .map(|(i, &(id, pw, ph))| {
                let (column, row) = (i as i32 % columns, i as i32 / columns);
                let (room_w, room_h) = (cell_w - 40, cell_h - 56);
                // Scaled (in thousandths) to fit, never up.
                let scale = (room_w * 1000 / pw.max(1)).min(room_h * 1000 / ph.max(1)).min(1000).max(50);
                let (w, h) = (pw * scale / 1000, ph * scale / 1000);
                // The last row is centred, if it isn't full.
                let in_row = if row == rows - 1 { count - row * columns } else { columns };
                let offset = (columns - in_row) * cell_w / 2;
                let x = area.0 + offset + column * cell_w + (cell_w - w) / 2;
                let y = area.1 + row * cell_h + (cell_h - 36 - h) / 2;
                (id, (x, y, w, h))
            })
            .collect()
    }

    /// Task View's windows are 3000 on.
    pub(super) fn overview_hover_key(&self, x: i32, y: i32) -> u64 {
        match self.overview_targets().iter().position(|(_, rect)| inside(*rect, x, y)) {
            Some(i) => 3000 + i as u64,
            None => 2999,
        }
    }

    pub(super) fn overview_click(&mut self, x: i32, y: i32) {
        let chosen = self.overview_targets().into_iter().find(|(_, rect)| inside(*rect, x, y)).map(|(id, _)| id);
        self.close_overview(chosen);
    }

    pub(super) fn overview_key(&mut self, key: u8) {
        let count = self.overview.as_ref().map_or(0, |o| o.pictures.len());
        match key {
            keyboard::ESCAPE | keyboard::WIN_TAB => self.close_overview(None),
            keyboard::LEFT | keyboard::UP if count > 0 => {
                if let Some(o) = &mut self.overview {
                    o.selected = (o.selected + count - 1) % count;
                }
            }
            keyboard::RIGHT | keyboard::DOWN | b'\t' if count > 0 => {
                if let Some(o) = &mut self.overview {
                    o.selected = (o.selected + 1) % count;
                }
            }
            b'\n' => {
                let chosen = self.overview.as_ref().and_then(|o| o.pictures.get(o.selected).map(|(id, _)| *id));
                self.close_overview(chosen);
            }
            _ => {}
        }
        self.damage_all();
    }

    /// Task View over the wallpaper: it blurs as the windows glide to
    /// their places in the grid.
    pub(super) fn draw_overview(&mut self) {
        let Some(overview) = self.overview.take() else { return };
        let p = palette();
        let progress = overview.progress.get().clamp(0, 1000);
        let blur = (progress * 255 / 1000) as u8;
        let targets: Vec<Rect> = self.grid(&sizes(&overview)).into_iter().map(|(_, rect)| rect).collect();
        if let Some(backdrop) = self.backdrop.as_ref() {
            self.frame.fade_toward(backdrop, (0, 0), blur);
        }
        self.frame.blend_rect(0, 0, self.width, self.height, BLACK, (progress * 60 / 1000) as u8);
        let hovered = self.hover.checked_sub(3000).map(|i| i as usize);
        for (index, ((id, picture), target)) in overview.pictures.iter().zip(&targets).enumerate() {
            let Some(window) = self.windows.iter().find(|w| w.id == *id) else { continue };
            let from = window.rect();
            let rect = lerp_rect(from, *target, progress);
            let radius = WINDOW_RADIUS * rect.2 / from.2.max(1);
            draw_window_shadow(&mut self.frame, rect, radius.max(6), true, 255);
            self.frame.blit_scaled(picture, rect, radius.max(6), 255);
            // The chosen one, outlined; titles appear as they settle.
            let chosen = hovered == Some(index) || (hovered.is_none() && index == overview.selected);
            if chosen && progress > 500 {
                let (x, y, w, h) = rect;
                self.frame.round_outline(x - 4, y - 4, w + 8, h + 8, radius + 4, p.accent, 255);
                self.frame.round_outline(x - 3, y - 3, w + 6, h + 6, radius + 3, p.accent, 200);
            }
            if progress > 700 {
                let title = UI.ellipsize(&window.title, (target.2 - 30).max(20) as usize);
                let span = TITLE_ICON + 8 + UI.width(&title) as i32;
                let (tx, ty) = (target.0 + (target.2 - span) / 2, target.1 + target.3 + 12);
                self.frame.round_rect(tx - 10, ty - 4, span + 20, 26, 13, BLACK, 110, corners::ALL);
                icons::draw(&mut self.frame, window.icon, tx, ty + 1, TITLE_ICON);
                self.frame.draw_text(tx + TITLE_ICON + 8, UI.centered_top(ty - 4, 26), &title, UI, WHITE, None);
            }
        }
        if overview.pictures.is_empty() && progress > 500 {
            let text = "No windows open";
            self.frame.draw_text((self.width - UI.width(text) as i32) / 2, self.height / 2, text, UI, WHITE, None);
        }
        self.overview = Some(overview);
    }

}

/// Each window's id and size, in Task View.
fn sizes(overview: &Overview) -> Vec<(usize, i32, i32)> {
    overview.pictures.iter().map(|(id, picture)| (*id, picture.width as i32, picture.height as i32)).collect()
}
