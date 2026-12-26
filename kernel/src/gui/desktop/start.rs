//! The launcher: the island grows into it (from the Genesis mark on the
//! shelf or at the top left, or the Genesis key), and shrinks back into the
//! island when it closes. Like the island it's black, in light mode too,
//! with the time at the top where the island had it. Typing searches it at
//! once; below the search box are the apps and every other program, and at
//! the bottom the account and the Restart and Shut down buttons (each asks
//! to be clicked again, to be sure).

use alloc::string::String;
use alloc::vec::Vec;

use super::{DOCK_HEIGHT, DOCK_MARGIN, Desktop, Launch, Launcher, Power, Rect, grow, inside, launcher, lerp_rect, other_apps, pinned, union};
use crate::gui::anim::{self, Spring, lerp};
use crate::gui::icons::{self, Icon, Symbol};
use crate::gui::surface::{BLACK, BODY_STRONG, CAPTION, UI, WHITE, corners, shape};
use crate::gui::theme::{Appearance, Palette};
use crate::keyboard;

const WIDTH: i32 = 720;
const HEIGHT: i32 = 620;
const RADIUS: i32 = 24;
const PAD: i32 = 28;
const COLUMNS: usize = 6;
const CELL_HEIGHT: i32 = 92;
const ICON: i32 = 46;
const SEARCH_HEIGHT: i32 = 38;
const FOOTER: i32 = 66;
const MAX_QUERY: usize = 24;
/// How much of the blurred wallpaper the black glass lets through, out of
/// 255, when fully open.
const SEE_THROUGH: i32 = 40;

pub struct Start {
    pub open: bool,
    /// How open it is, from 0 (the island) to 1000.
    progress: Spring,
    query: String,
    /// The app chosen with the mouse or the arrow keys.
    selected: Option<usize>,
    /// The power button that was clicked once, and asks to be clicked
    /// again.
    armed: Option<Power>,
}

impl Start {
    pub fn new() -> Start {
        Start { open: false, progress: Spring::new(0, anim::SNAPPY), query: String::new(), selected: None, armed: None }
    }

    /// Open, or still shrinking back into the island.
    pub fn visible(&self) -> bool {
        self.open || self.progress.get() > 0
    }
}

/// An app in the launcher, where it's drawn.
struct Tile {
    rect: Rect,
    launcher: Launcher,
}

/// Where everything in the launcher goes.
struct Layout {
    search: Rect,
    /// Section headings: their text and where.
    headings: Vec<(&'static str, i32, i32)>,
    tiles: Vec<Tile>,
    /// What's left out for want of room.
    more: usize,
    footer: Rect,
    power: [(Rect, Power); 2],
}

/// A program that prints in the terminal: its initial on a tile of its own
/// colour.
fn program_icon(name: &str) -> Icon {
    Icon::Letter(name.chars().next().unwrap_or('?').to_ascii_uppercase())
}

impl Desktop {
    /// Where the launcher is when open: hanging from the island, above the
    /// shelf.
    pub(super) fn start_panel(&self) -> Rect {
        let island = self.island_idle_rect();
        let width = WIDTH.min(self.width - 32);
        let shelf_top = self.height - DOCK_MARGIN - DOCK_HEIGHT;
        let height = HEIGHT.min(shelf_top - 24 - island.1);
        ((self.width - width) / 2, island.1, width, height)
    }

    /// How open it is, 0 to 1000.
    fn start_progress(&self) -> i32 {
        self.start.progress.get().clamp(0, 1000)
    }

    /// Where it's drawn now: grown that far from the island.
    pub(super) fn start_panel_drawn(&self) -> Rect {
        lerp_rect(self.island_idle_rect(), self.start_panel(), self.start_progress())
    }

    /// Everything drawing it touches, from the island to fully open: its
    /// shadow reaches 40 px round it and 56 below.
    pub(super) fn start_reach(&self) -> Rect {
        let (x, y, w, h) = grow(self.start_panel(), 46);
        union((x, y, w, h + 14), grow(self.island_idle_rect(), 30))
    }

    /// The power button waiting for a second click, if one is.
    pub(super) fn start_armed(&self) -> Option<Power> {
        self.start.armed
    }

    /// Makes a power button ask to be clicked again, as a first click does.
    pub(super) fn arm_power(&mut self, power: Power) {
        self.start.armed = Some(power);
        self.damage(self.start_reach());
    }

    pub(super) fn open_start(&mut self, open: bool) {
        if open && self.popup_open() {
            self.close_popup();
        }
        self.start.open = open;
        self.start.query.clear();
        self.start.selected = None;
        self.start.armed = None;
        self.start.progress.set(if open { 1000 } else { 0 });
        self.damage(self.start_reach());
        self.damage(self.bar_reach());
        self.damage(self.dock_reach());
    }

    pub(super) fn animate_start(&mut self) -> Option<Rect> {
        self.start.progress.step().then(|| self.start_reach())
    }

    /// Lays out the launcher as it is when open.
    fn start_layout(&self) -> Layout {
        let (x, y, w, h) = self.start_panel();
        let search = (x + PAD, y + self.island_idle_rect().3 + 14, w - 2 * PAD, SEARCH_HEIGHT);
        let footer = (x, y + h - FOOTER, w, FOOTER);
        let grid_left = x + PAD - 10;
        let cell_width = (w - 2 * PAD + 20) / COLUMNS as i32;
        let bottom = footer.1 - 10;
        let mut tiles = Vec::new();
        let mut headings = Vec::new();
        let mut more = 0;
        let mut top = search.1 + SEARCH_HEIGHT + 22;
        // Puts a section's apps in rows under its heading, as many as fit.
        let mut section = |title: &'static str, apps: Vec<Launcher>, top: &mut i32| {
            if apps.is_empty() {
                return;
            }
            if *top + 28 + CELL_HEIGHT > bottom {
                more += apps.len();
                return;
            }
            headings.push((title, x + PAD, *top));
            *top += 28;
            for (i, launcher) in apps.into_iter().enumerate() {
                let (row, column) = ((i / COLUMNS) as i32, (i % COLUMNS) as i32);
                let cell_y = *top + row * CELL_HEIGHT;
                if cell_y + CELL_HEIGHT > bottom {
                    more += 1;
                    continue;
                }
                tiles.push(Tile { rect: (grid_left + column * cell_width, cell_y, cell_width, CELL_HEIGHT), launcher });
            }
            let rows = tiles.last().map_or(0, |t| (t.rect.1 - *top) / CELL_HEIGHT + 1);
            *top += rows * CELL_HEIGHT + 14;
        };
        let programs: Vec<Launcher> =
            self.console_programs.iter().map(|name| launcher(name, program_icon(name), Launch::Console(name.clone()))).collect();
        if self.start.query.is_empty() {
            section("Apps", pinned().into_iter().chain(other_apps()).collect(), &mut top);
            section("Programs", programs, &mut top);
        } else {
            let query = self.start.query.to_ascii_lowercase();
            let matches = pinned().into_iter().chain(other_apps()).chain(programs).filter(|l| l.name.to_ascii_lowercase().contains(&query)).collect();
            section("Results", matches, &mut top);
        }

        // Restart and Shut down, bottom right: round buttons, which grow to
        // ask "now?" when clicked once.
        let size = 36;
        let button_y = footer.1 + (FOOTER - size) / 2;
        let width_of = |power: Power| if self.start.armed == Some(power) { UI.width(power.confirm()) as i32 + 52 } else { size };
        let shut_down = (x + w - PAD - width_of(Power::ShutDown), button_y, width_of(Power::ShutDown), size);
        let restart = (shut_down.0 - 10 - width_of(Power::Restart), button_y, width_of(Power::Restart), size);
        Layout { search, headings, tiles, more, footer, power: [(restart, Power::Restart), (shut_down, Power::ShutDown)] }
    }

    /// The power buttons are 1 and 2, the search box 3, apps 10 on.
    pub(super) fn start_hover_key(&self, x: i32, y: i32) -> u64 {
        if !inside(self.start_panel_drawn(), x, y) {
            return 0;
        }
        let layout = self.start_layout();
        if let Some(i) = layout.power.iter().position(|(button, _)| inside(*button, x, y)) {
            return 1 + i as u64;
        }
        if inside(layout.search, x, y) {
            return 3;
        }
        match layout.tiles.iter().position(|tile| inside(grow(tile.rect, -4), x, y)) {
            Some(i) => 10 + i as u64,
            None => 4,
        }
    }

    /// The pointer moved onto something else in the launcher: an app it's
    /// on becomes the one chosen.
    pub(super) fn start_hovered(&mut self, hover: u64) {
        if self.start.open && (10..900).contains(&hover) {
            self.start.selected = Some(hover as usize - 10);
        }
    }

    pub(super) fn start_click(&mut self, x: i32, y: i32) {
        let layout = self.start_layout();
        if let Some(&(_, power)) = layout.power.iter().find(|(button, _)| inside(*button, x, y)) {
            if self.start.armed == Some(power) {
                return self.start_power(power);
            }
            self.start.armed = Some(power);
            return self.damage(self.start_reach());
        }
        if let Some(tile) = layout.tiles.iter().find(|tile| inside(grow(tile.rect, -4), x, y)) {
            let launch = tile.launcher.launch.clone();
            self.open_start(false);
            self.launch(&launch);
        }
    }

    /// Typing searches; the arrow keys choose, Enter opens and Escape
    /// closes.
    pub(super) fn start_key(&mut self, key: u8) {
        let count = self.start_layout().tiles.len();
        match key {
            keyboard::ESCAPE => return self.open_start(false),
            keyboard::BACKSPACE => {
                self.start.query.pop();
                self.start.selected = None;
            }
            keyboard::LEFT | keyboard::RIGHT | keyboard::UP | keyboard::DOWN if count > 0 => {
                let next = match (self.start.selected.filter(|&s| s < count), key) {
                    (None, _) => 0,
                    (Some(i), keyboard::RIGHT) => (i + 1) % count,
                    (Some(i), keyboard::LEFT) => (i + count - 1) % count,
                    (Some(i), keyboard::DOWN) => (i + COLUMNS).min(count - 1),
                    (Some(i), _) => i.saturating_sub(COLUMNS),
                };
                self.start.selected = Some(next);
            }
            b'\n' => {
                let tiles = self.start_layout().tiles;
                let chosen = self.start.selected.filter(|&s| s < tiles.len()).unwrap_or(0);
                if let Some(tile) = tiles.get(chosen) {
                    let launch = tile.launcher.launch.clone();
                    self.open_start(false);
                    self.launch(&launch);
                    return;
                }
            }
            b' '..=b'~' if self.start.query.len() < MAX_QUERY => {
                self.start.query.push(key as char);
                self.start.selected = None;
            }
            _ => {}
        }
        self.damage(self.start_reach());
    }

    pub(super) fn draw_start(&mut self) {
        // Black like the island, whatever the appearance.
        let p = Palette::new(Appearance::Dark, self.settings.accent);
        let progress = self.start_progress();
        let island = self.island_idle_rect();
        let drawn @ (x, y, w, h) = self.start_panel_drawn();
        let radius = lerp(island.3 / 2, RADIUS, progress).min(h / 2);
        let layout = self.start_layout();
        let (cursor, selected, hover) = (self.cursor, self.start.selected, self.hover);
        let initial: String = self.user.chars().next().map(|c| c.to_uppercase().collect()).unwrap_or_else(|| String::from("G"));
        let name = if self.user.is_empty() { String::from(crate::OS_NAME) } else { self.user.clone() };
        let query = self.start.query.clone();
        let armed = self.start.armed;
        let panel = self.start_panel();
        let clock = self.clock.clone();
        let frame = &mut self.frame;

        // The black glass, floating more the more it has grown.
        let lift = (progress * 150 / 1000) as u8;
        if lift > 0 {
            frame.drop_shadow((x, y + 16, w, h), radius, 40, lift, (x, y, w, h - radius));
        }
        let black = (255 - SEE_THROUGH * progress / 1000) as u8;
        frame.frost(drawn, radius, BLACK, black);
        frame.round_outline(x, y, w, h, radius, WHITE, 26);
        // The time stays where the island showed it.
        let clock_x = island.0 + (island.2 - UI.width(&clock) as i32) / 2;
        frame.draw_text(clock_x, UI.centered_top(island.1, island.3), &clock, UI, WHITE, None);

        // What's inside appears as it opens: drawn over a copy of the empty
        // glass, then mixed back toward the copy, inside the glass only.
        let alpha = ((progress - 350) * 255 / 650).clamp(0, 255) as u8;
        if alpha == 0 {
            return;
        }
        let saved = (alpha < 255).then(|| frame.copy_part(panel));
        let clip @ (cl, ct, cw, ch) = frame.clip_area();
        let inner = grow(drawn, -1);
        let (left, top) = (inner.0.max(cl), inner.1.max(ct));
        let (right, bottom) = ((inner.0 + inner.2).min(cl + cw), (inner.1 + inner.3).min(ct + ch));
        frame.set_clip(left, top, right - left, bottom - top);

        // The search box.
        let (sx, sy, sw, sh) = layout.search;
        frame.round_rect(sx, sy, sw, sh, sh / 2, WHITE, 18, corners::ALL);
        if !query.is_empty() {
            frame.round_outline(sx, sy, sw, sh, sh / 2, p.accent, 255);
        }
        icons::symbol(frame, Symbol::Search, sx + 15, sy + (sh - 16) / 2, 16, p.text_secondary);
        let text_y = UI.centered_top(sy, sh);
        if query.is_empty() {
            frame.draw_text(sx + 42, text_y, "Search apps and programs", UI, p.text_tertiary, None);
        } else {
            let end = frame.draw_text(sx + 42, text_y, &query, UI, p.text, None);
            frame.fill_rect(end + 1, sy + 10, 2, sh - 20, p.accent);
        }

        for &(title, hx, hy) in &layout.headings {
            frame.draw_text(hx, hy, title, BODY_STRONG, p.text, None);
        }
        if layout.tiles.is_empty() {
            let text = "No apps match";
            frame.draw_text(panel.0 + (panel.2 - UI.width(text) as i32) / 2, sy + sh + 80, text, UI, p.text_secondary, None);
        }
        for (index, tile) in layout.tiles.iter().enumerate() {
            let (tx, ty, tw, _) = tile.rect;
            let cell = grow(tile.rect, -4);
            let hovered = hover == 10 + index as u64;
            if hovered || selected == Some(index) {
                frame.round_rect(cell.0, cell.1, cell.2, cell.3, 14, p.hover, 26, corners::ALL);
                if !hovered {
                    frame.round_outline(cell.0, cell.1, cell.2, cell.3, 14, p.accent, 160);
                }
            }
            icons::draw(frame, tile.launcher.icon, tx + (tw - ICON) / 2, ty + 12, ICON);
            let label = CAPTION.ellipsize(&tile.launcher.name, (tw - 12) as usize);
            frame.draw_text(tx + (tw - CAPTION.width(&label) as i32) / 2, ty + 12 + ICON + 9, &label, CAPTION, p.text, None);
        }
        if layout.more > 0 {
            let note = alloc::format!("and {} more: type to search", layout.more);
            frame.draw_text(panel.0 + PAD, layout.footer.1 - 26, &note, CAPTION, p.text_tertiary, None);
        }

        // The footer: a band a shade lighter, with the account and the
        // power buttons.
        let (fx, fy, fw, fh) = layout.footer;
        frame.round_rect(fx, fy, fw, fh, RADIUS, WHITE, 8, corners::BOTTOM);
        frame.blend_rect(fx, fy, fw, 1, WHITE, 22);
        let (ax, ay) = (fx + PAD + 17, fy + fh / 2);
        frame.fill_circle(ax * shape::PX, ay * shape::PX, 17 * shape::PX, p.accent);
        let initial_color = if p.accent.1 > 190 { BLACK } else { WHITE };
        frame.draw_text(ax - BODY_STRONG.width(&initial) as i32 / 2, BODY_STRONG.centered_top(ay - 17, 34), &initial, BODY_STRONG, initial_color, None);
        frame.draw_text(ax + 28, UI.centered_top(fy, fh), &name, UI, p.text, None);
        for (button, power) in layout.power {
            let (bx, by, bw, bh) = button;
            let hovered = inside(button, cursor.0, cursor.1);
            let is_armed = armed == Some(power);
            let red = p.close_red;
            if is_armed {
                frame.fill_round_rect(bx, by, bw, bh, bh / 2, if hovered { red } else { red.mix(BLACK, 30) });
            } else {
                frame.round_rect(bx, by, bw, bh, bh / 2, p.hover, if hovered { 44 } else { 18 }, corners::ALL);
            }
            let color = if is_armed { WHITE } else { p.text };
            let symbol = if power == Power::Restart { Symbol::Restart } else { Symbol::Power };
            if is_armed {
                icons::symbol(frame, symbol, bx + 14, by + (bh - 16) / 2, 16, color);
                frame.draw_text(bx + 38, UI.centered_top(by, bh), power.confirm(), UI, color, None);
            } else {
                icons::symbol(frame, symbol, bx + (bw - 16) / 2, by + (bh - 16) / 2, 16, color);
            }
        }

        frame.set_clip(clip.0, clip.1, clip.2, clip.3);
        if let Some(saved) = saved {
            frame.fade_toward(&saved, (panel.0, panel.1), 255 - alpha);
        }
    }
}
