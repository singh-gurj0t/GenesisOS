//! Popups: panels of frosted glass that open over everything else, one at a
//! time, and close when you click elsewhere or press Escape.
//! - Control Center (the menu bar's status icons, or Win+A): tiles for the
//!   network, dark mode, Do Not Disturb and the firewall, sliders for the
//!   screen's brightness and the volume, and Settings and Lock.
//! - Notifications (the menu bar's date, or Win+N): this month's calendar,
//!   and what the island has said.
//! - Search (Ctrl+Space or Win+S): apps, files and settings, as you type.
//! - Menus (the right mouse button): what can be done with what's under it.
//! - Snap layouts (pointing at a window's green button): where to put it.

use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

use super::island::Badge;
use super::{BAR_HEIGHT, Desktop, Drag, Launch, Rect, Snap, WORK_TOP, grow, inside, launcher, pinned, weekday};
use crate::gui::anim::{self, Spring};
use crate::gui::icons::{self, Icon, Symbol};
use crate::gui::surface::{BLACK, BODY_STRONG, CAPTION, Color, SUBTITLE, Surface, UI, WHITE, corners, shape};
use crate::gui::theme::palette;
use crate::{backlight, fs, net, rtc};

const PANEL_WIDTH: i32 = 360;
const RADIUS: i32 = 16;
const PAD: i32 = 14;
const MAX_QUERY: usize = 40;
const RESULT_ROW: i32 = 44;
const MENU_ROW: i32 = 30;
/// How long the pointer rests on a green button before its layouts show.
pub(super) const LAYOUT_DELAY_MS: u64 = 450;

/// A notice the island showed, kept for the notification center.
pub(super) struct Past {
    pub badge: Badge,
    pub text: String,
    pub detail: String,
    pub time: String,
}

/// Which popup, and what it holds.
pub(super) enum Kind2 {
    Control,
    Notifications,
    Search(Search),
    Menu(Menu),
    /// Where to snap window `window` (by id).
    Layouts { window: usize },
}

pub(super) struct Popup {
    pub kind: Kind2,
    progress: Spring,
    pub closing: bool,
}

pub(super) struct Search {
    query: String,
    selected: usize,
    /// Every file and folder on the data drives, gathered when search opens.
    files: Vec<String>,
}

/// Something a menu item or a search result does.
#[derive(Clone)]
pub(super) enum Action {
    Launch(Launch),
    /// Opens a file (in its app) or a folder (in Files).
    Open(String),
    /// Brings window `id` to the front (back from the dock if need be).
    Focus(usize),
    Minimize(usize),
    ToggleMaximize(usize),
    Close(usize),
    Snap(usize, Snap),
    NewFolder,
    ToggleIcons,
    /// Every window side by side.
    TaskView,
}

pub(super) struct Item {
    pub label: String,
    /// What it does; none for a heading.
    pub action: Option<Action>,
    /// A line after it.
    pub divider: bool,
}

pub(super) struct Menu {
    pub at: (i32, i32),
    pub items: Vec<Item>,
}

/// The sliders a Control Center drag moves.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Slider {
    Brightness,
    Volume,
}

/// A search result.
struct Found {
    icon: Icon,
    title: String,
    detail: String,
    group: &'static str,
    action: Action,
}

/// Where Control Center's parts are.
struct ControlLayout {
    tiles: [Rect; 5],
    brightness: Rect,
    volume: Rect,
    settings: Rect,
    lock: Rect,
}

/// The snap layouts offered: each a little screen with its zones, as
/// thousandths of it.
const LAYOUTS: [&[(Snap, (i32, i32, i32, i32))]; 4] = [
    &[(Snap::Left, (0, 0, 500, 1000)), (Snap::Right, (500, 0, 500, 1000))],
    &[(Snap::TopLeft, (0, 0, 500, 500)), (Snap::TopRight, (500, 0, 500, 500)), (Snap::BottomLeft, (0, 500, 500, 500)), (Snap::BottomRight, (500, 500, 500, 500))],
    &[(Snap::LeftThird, (0, 0, 333, 1000)), (Snap::MiddleThird, (333, 0, 334, 1000)), (Snap::RightThird, (667, 0, 333, 1000))],
    &[(Snap::Full, (0, 0, 1000, 1000))],
];
const LAYOUT_W: i32 = 64;
const LAYOUT_H: i32 = 44;

/// Settings pages search can find (they open Settings).
const SETTINGS_PAGES: [(&str, &str); 7] = [
    ("Appearance", "Dark or light, accent colour, wallpaper"),
    ("Wallpaper", "Aurora, contours, dots or plain"),
    ("Accent colour", "Orange, blue, green or graphite"),
    ("Sound", "Volume and the startup chime"),
    ("Account", "Your name and password"),
    ("Pointer and clock", "Pointer speed, 12- or 24-hour time"),
    ("About this PC", "Processor, memory, screen, network"),
];

fn same_kind(a: &Kind2, b: &Kind2) -> bool {
    matches!((a, b), (Kind2::Control, Kind2::Control) | (Kind2::Notifications, Kind2::Notifications) | (Kind2::Search(_), Kind2::Search(_)))
}

impl Desktop {
    /// Opens a popup (closing any other); the same one again closes it.
    pub(super) fn open_popup(&mut self, kind: Kind2) {
        if let Some(popup) = &self.popup
            && !popup.closing
            && same_kind(&popup.kind, &kind)
        {
            return self.close_popup();
        }
        if self.popup.is_some() {
            self.damage(self.popup_reach());
        }
        if self.start.open {
            self.open_start(false);
        }
        let mut progress = Spring::new(0, anim::SNAPPY);
        progress.set(1000);
        self.popup = Some(Popup { kind, progress, closing: false });
        self.damage(self.popup_reach());
    }

    pub(super) fn close_popup(&mut self) {
        if let Some(popup) = &mut self.popup {
            popup.closing = true;
            popup.progress.set(0);
        }
        self.damage(self.popup_reach());
    }

    /// A popup is open (not just fading away).
    pub(super) fn popup_open(&self) -> bool {
        self.popup.as_ref().is_some_and(|p| !p.closing)
    }

    /// Opens search, gathering the files it can find.
    pub(super) fn open_search(&mut self) {
        let mut files = Vec::new();
        for mount in fs::mounts().iter().filter(|m| !m.read_only) {
            gather(&alloc::format!("/{}", mount.name), 0, &mut files);
        }
        self.open_popup(Kind2::Search(Search { query: String::new(), selected: 0, files }));
    }

    /// Where the popup is when fully open.
    fn popup_rect_for(&self, kind: &Kind2) -> Rect {
        let right = self.width - 12 - PANEL_WIDTH;
        match kind {
            Kind2::Control => (right, BAR_HEIGHT + 8, PANEL_WIDTH, 434),
            Kind2::Notifications => {
                let cards = self.past.len().max(1) as i32;
                let most = self.height - BAR_HEIGHT - 24;
                (right, BAR_HEIGHT + 8, PANEL_WIDTH, (320 + cards * 64).min(most))
            }
            Kind2::Search(search) => {
                let width = 640.min(self.width - 32);
                let results = self.search_results(search);
                let headings = results.windows(2).filter(|w| w[0].group != w[1].group).count() as i32 + results.len().min(1) as i32;
                let height = 64 + results.len() as i32 * RESULT_ROW + headings * 26 + if results.is_empty() { 0 } else { 10 };
                ((self.width - width) / 2, self.height * 18 / 100, width, height)
            }
            Kind2::Menu(menu) => {
                let width = menu.items.iter().map(|i| UI.width(&i.label) as i32).max().unwrap_or(0).max(150) + 48;
                let height = 12 + menu.items.len() as i32 * MENU_ROW + menu.items.iter().filter(|i| i.divider).count() as i32 * 9;
                let x = menu.at.0.min(self.width - width - 4).max(4);
                let y = if menu.at.1 + height > self.height - 4 { (menu.at.1 - height).max(WORK_TOP) } else { menu.at.1 };
                (x, y, width, height)
            }
            Kind2::Layouts { window } => {
                let width = PAD + 4 * LAYOUT_W + 3 * 12 + PAD;
                let (lx, ly) = self
                    .windows
                    .iter()
                    .find(|w| w.id == *window)
                    .map_or((0, 0), |w| {
                        let (bx, by, bw, bh) = w.title_button(super::TitleButton::Maximize);
                        (bx + bw / 2, by + bh)
                    });
                ((lx - width / 2).clamp(4, self.width - width - 4), ly + 6, width, PAD + LAYOUT_H + PAD)
            }
        }
    }

    /// Where the popup is drawn now: sliding into place as it opens.
    pub(super) fn popup_drawn(&self) -> Option<Rect> {
        let popup = self.popup.as_ref()?;
        let (x, y, w, h) = self.popup_rect_for(&popup.kind);
        let progress = popup.progress.get().clamp(0, 1000);
        let slide = if matches!(popup.kind, Kind2::Menu(_)) { 0 } else { (1000 - progress) * 14 / 1000 };
        Some((x, y - slide, w, h))
    }

    /// Everything drawing the popup touches.
    pub(super) fn popup_reach(&self) -> Rect {
        let Some(popup) = &self.popup else { return (0, 0, 0, 0) };
        let (x, y, w, h) = self.popup_rect_for(&popup.kind);
        grow((x, y - 14, w, h + 14), 44)
    }

    /// Moves the popup's animation on. Returns what to draw again.
    pub(super) fn animate_popup(&mut self) -> Option<Rect> {
        let popup = self.popup.as_mut()?;
        if !popup.progress.step() {
            return None;
        }
        let done = popup.closing && popup.progress.get() <= 4;
        let reach = self.popup_reach();
        if done {
            self.popup = None;
        }
        Some(reach)
    }

    // Input.

    /// The popup is 4000, its parts 4001 on.
    pub(super) fn popup_hover_key(&self, x: i32, y: i32) -> Option<u64> {
        let rect = self.popup_drawn().filter(|_| self.popup_open())?;
        if !inside(rect, x, y) {
            return None;
        }
        let popup = self.popup.as_ref()?;
        let part = match &popup.kind {
            Kind2::Control => {
                let layout = control_layout(rect);
                let parts = [layout.tiles[0], layout.tiles[1], layout.tiles[2], layout.tiles[3], layout.tiles[4], layout.brightness, layout.volume, layout.settings, layout.lock];
                parts.iter().position(|&r| inside(r, x, y)).map_or(0, |i| i + 1)
            }
            Kind2::Search(search) => self.search_rows(search, rect).iter().position(|(r, _)| inside(*r, x, y)).map_or(0, |i| i + 1),
            Kind2::Menu(menu) => menu_rows(menu, rect).iter().position(|(r, _)| inside(*r, x, y)).map_or(0, |i| i + 1),
            Kind2::Layouts { .. } => layout_zones(rect).iter().position(|(r, _)| inside(*r, x, y)).map_or(0, |i| i + 1),
            Kind2::Notifications => {
                if inside(notifications_clear(rect), x, y) {
                    1
                } else {
                    0
                }
            }
        };
        Some(4000 + part as u64)
    }

    /// A click while a popup is open. Returns whether it was used (a click
    /// outside closes the popup, and is used up doing so).
    pub(super) fn popup_click(&mut self, x: i32, y: i32) -> bool {
        let Some(rect) = self.popup_drawn().filter(|_| self.popup_open()) else { return false };
        if !inside(rect, x, y) {
            self.close_popup();
            return true;
        }
        let Some(popup) = self.popup.take() else { return true };
        let mut keep = true;
        match &popup.kind {
            Kind2::Control => {
                let layout = control_layout(rect);
                if inside(layout.tiles[1], x, y) {
                    // No driver yet. With a card, the tile tests starting it
                    // (the next step towards one), saving how it went in the
                    // hardware report; without, it says what works instead.
                    let notice = if crate::wifi::start_in_background() {
                        super::island::Notice::new(Badge::Symbol(Symbol::Wifi), String::from("Testing the Wi-Fi card"), String::from("a few seconds"))
                    } else {
                        super::island::Notice::new(
                            Badge::Symbol(Symbol::Wifi),
                            String::from("Wi-Fi doesn't work in Genesis yet"),
                            String::from("a phone's USB tethering does"),
                        )
                    };
                    self.notify(notice, 4000);
                } else if inside(layout.tiles[2], x, y) {
                    let dark = palette().dark;
                    let _ = crate::gui::settings::change(if dark { "appearance=light" } else { "appearance=dark" });
                } else if inside(layout.tiles[3], x, y) {
                    self.do_not_disturb = !self.do_not_disturb;
                } else if inside(layout.tiles[4], x, y) {
                    let answer = !net::with(|n| n.firewall.answer_pings).unwrap_or(false);
                    net::with(|n| n.firewall.answer_pings = answer);
                    let _ = crate::gui::settings::change(if answer { "pings=on" } else { "pings=off" });
                } else if inside(grow(slider_track(layout.brightness), 10), x, y) && backlight::available() {
                    self.dragging = Some(Drag::Panel(Slider::Brightness));
                } else if inside(grow(slider_track(layout.volume), 10), x, y) {
                    self.dragging = Some(Drag::Panel(Slider::Volume));
                } else if inside(layout.settings, x, y) {
                    keep = false;
                    self.launch(&Launch::Window("settings"));
                } else if inside(layout.lock, x, y) {
                    keep = false;
                    self.lock_now();
                }
            }
            Kind2::Notifications => {
                if inside(notifications_clear(rect), x, y) {
                    // (Where it was, before it shrinks.)
                    self.damage(self.popup_reach_of(&popup));
                    self.past.clear();
                }
            }
            Kind2::Search(search) => {
                if let Some((_, found)) = self.search_rows(search, rect).into_iter().find(|(r, _)| inside(*r, x, y)) {
                    self.popup = Some(popup);
                    self.close_popup();
                    self.run_action(found.action);
                    return true;
                }
            }
            Kind2::Menu(menu) => {
                if let Some((_, item)) = menu_rows(menu, rect).into_iter().find(|(r, _)| inside(*r, x, y))
                    && let Some(action) = item.action.clone()
                {
                    self.popup = Some(popup);
                    self.close_popup();
                    self.run_action(action);
                    return true;
                }
            }
            Kind2::Layouts { window } => {
                if let Some(&(_, snap)) = layout_zones(rect).iter().find(|(r, _)| inside(*r, x, y)) {
                    let id = *window;
                    self.popup = Some(popup);
                    self.close_popup();
                    self.run_action(Action::Snap(id, snap));
                    return true;
                }
            }
        }
        self.popup = Some(popup);
        if keep {
            self.damage(self.popup_reach());
            self.drag_popup(x);
        } else {
            self.close_popup();
        }
        true
    }

    fn popup_reach_of(&self, popup: &Popup) -> Rect {
        let (x, y, w, h) = self.popup_rect_for(&popup.kind);
        grow((x, y - 14, w, h + 14), 44)
    }

    /// Moves the slider being dragged in Control Center to the pointer.
    pub(super) fn drag_popup(&mut self, x: i32) {
        let Some(Drag::Panel(slider)) = self.dragging else { return };
        let Some(rect) = self.popup_drawn() else { return };
        let layout = control_layout(rect);
        let card = if slider == Slider::Brightness { layout.brightness } else { layout.volume };
        let (tx, _, tw, _) = slider_track(card);
        let level = ((x - tx) * 100 / tw.max(1)).clamp(0, 100) as u8;
        match slider {
            Slider::Brightness => backlight::set(level),
            Slider::Volume => self.set_volume(level, false),
        }
        self.damage(self.popup_reach());
    }

    /// A key while a popup is open. Returns whether the popup used it.
    pub(super) fn popup_key(&mut self, key: u8) -> bool {
        if !self.popup_open() {
            return false;
        }
        if key == crate::keyboard::ESCAPE {
            self.close_popup();
            return true;
        }
        let Some(mut popup) = self.popup.take() else { return false };
        // Where it is now: typing can shrink it.
        let before = self.popup_reach_of(&popup);
        let mut used = true;
        let mut run = None;
        if let Kind2::Search(search) = &mut popup.kind {
            let count = self.search_results(search).len();
            match key {
                crate::keyboard::BACKSPACE => {
                    search.query.pop();
                    search.selected = 0;
                }
                crate::keyboard::DOWN if count > 0 => search.selected = (search.selected + 1) % count,
                crate::keyboard::UP if count > 0 => search.selected = (search.selected + count - 1) % count,
                b'\n' => run = self.search_results(search).into_iter().nth(search.selected).map(|f| f.action),
                b' '..=b'~' if search.query.len() < MAX_QUERY => {
                    search.query.push(key as char);
                    search.selected = 0;
                }
                _ => {}
            }
        } else {
            used = false;
        }
        self.popup = Some(popup);
        self.damage(before);
        self.damage(self.popup_reach());
        if let Some(action) = run {
            self.close_popup();
            self.run_action(action);
        }
        used
    }

    /// Carries out a menu item or search result. Returns true.
    pub(super) fn run_action(&mut self, action: Action) -> bool {
        let index_of = |desktop: &Desktop, id: usize| desktop.windows.iter().position(|w| w.id == id);
        match action {
            Action::Launch(launch) => self.launch(&launch),
            Action::Open(path) => {
                if fs::is_dir(&path) {
                    self.add(crate::gui::apps::files_at(&path));
                } else {
                    match crate::gui::apps::open_path(&path) {
                        Ok((_, Some(window))) => self.add(window),
                        Ok((_, None)) => {}
                        Err(problem) => {
                            let notice = super::island::Notice::new(Badge::Symbol(Symbol::Drive), problem, String::new());
                            self.notify(notice, 3000);
                        }
                    }
                }
            }
            Action::Focus(id) => {
                if let Some(index) = index_of(self, id) {
                    self.unminimize(index);
                }
            }
            Action::Minimize(id) => {
                if let Some(index) = index_of(self, id) {
                    self.minimize(index);
                }
            }
            Action::ToggleMaximize(id) => {
                if let Some(index) = index_of(self, id) {
                    self.toggle_maximize(index);
                }
            }
            Action::Close(id) => {
                if let Some(index) = index_of(self, id) {
                    self.close_window(index);
                }
            }
            Action::Snap(id, snap) => {
                if let Some(index) = index_of(self, id) {
                    self.focus(index);
                    let index = self.windows.len() - 1;
                    self.snap(index, Some(snap));
                }
            }
            Action::NewFolder => {
                let desktop_folder = "/data/Desktop";
                if !fs::is_dir(desktop_folder) {
                    let _ = fs::make_dir(desktop_folder);
                }
                let name = (1..100)
                    .map(|n| if n == 1 { String::from("New folder") } else { format!("New folder {n}") })
                    .find(|name| !fs::exists(&format!("{desktop_folder}/{name}")))
                    .unwrap_or_else(|| String::from("New folder"));
                if fs::make_dir(&format!("{desktop_folder}/{name}")).is_err() {
                    let notice = super::island::Notice::new(Badge::Symbol(Symbol::Drive), String::from("Couldn't make a folder"), String::from("is the data drive there?"));
                    self.notify(notice, 3000);
                }
                self.rescan_shelf();
            }
            Action::ToggleIcons => {
                self.shelf.shown = !self.shelf.shown;
                self.damage_all();
            }
            Action::TaskView => self.toggle_overview(),
        }
        true
    }

    // Search.

    fn search_results(&self, search: &Search) -> Vec<Found> {
        let query = search.query.to_ascii_lowercase();
        let matches = |text: &str| text.to_ascii_lowercase().contains(&query);
        let mut found = Vec::new();
        let apps = pinned().into_iter().chain(self.console_programs.iter().map(|name| launcher(name, Icon::Letter(name.chars().next().unwrap_or('?').to_ascii_uppercase()), Launch::Console(name.clone()))));
        for app in apps.filter(|a| matches(&a.name)).take(if query.is_empty() { 5 } else { 4 }) {
            let detail = String::from(if matches!(app.launch, Launch::Console(_)) { "Program, runs in the terminal" } else { "App" });
            found.push(Found { icon: app.icon, title: app.name, detail, group: if query.is_empty() { "Suggestions" } else { "Apps" }, action: Action::Launch(app.launch) });
        }
        if query.is_empty() {
            return found;
        }
        for (page, about) in SETTINGS_PAGES.iter().filter(|(page, _)| matches(page)).take(2) {
            found.push(Found {
                icon: Icon::Settings,
                title: page.to_string(),
                detail: about.to_string(),
                group: "Settings",
                action: Action::Launch(Launch::Window("settings")),
            });
        }
        for path in search.files.iter().filter(|p| matches(p.rsplit('/').next().unwrap_or(p))).take(5) {
            let name = path.rsplit('/').next().unwrap_or(path).to_string();
            let folder = path.rsplit_once('/').map_or("/", |(f, _)| f).to_string();
            let icon = if path.ends_with('/') || fs::is_dir(path) {
                Icon::Folder
            } else if crate::gui::apps::is_picture(&name) {
                Icon::Picture
            } else {
                Icon::Document
            };
            found.push(Found { icon, title: name, detail: folder, group: "Files", action: Action::Open(path.clone()) });
        }
        found
    }

    /// Each search result's row, where the popup is at `rect`.
    fn search_rows(&self, search: &Search, (x, y, w, _): Rect) -> Vec<(Rect, Found)> {
        let mut rows = Vec::new();
        let mut top = y + 64 + 4;
        let mut group = "";
        for found in self.search_results(search) {
            if found.group != group {
                group = found.group;
                top += 26;
            }
            rows.push(((x + 8, top, w - 16, RESULT_ROW), found));
            top += RESULT_ROW;
        }
        rows
    }

    // Drawing.

    pub(super) fn draw_popup(&mut self) {
        let Some(rect @ (x, y, w, h)) = self.popup_drawn() else { return };
        let Some(popup) = self.popup.take() else { return };
        let p = palette();
        let alpha = (popup.progress.get().clamp(0, 1000) * 255 / 1000) as u8;
        let around = grow(rect, 44);
        let saved = (alpha < 255).then(|| self.frame.copy_part(around));
        let radius = if matches!(popup.kind, Kind2::Menu(_)) { 10 } else { RADIUS };
        let frame = &mut self.frame;
        frame.drop_shadow((x, y + 12, w, h), radius, 32, if p.dark { 140 } else { 70 }, (x, y, w, h - radius));
        frame.frost(rect, radius, p.glass, p.glass_amount);
        frame.round_outline(x - 1, y - 1, w + 2, h + 2, radius + 1, BLACK, if p.dark { 110 } else { 26 });
        frame.round_outline(x, y, w, h, radius, p.rim, p.rim_amount);
        match &popup.kind {
            Kind2::Control => self.draw_control(rect),
            Kind2::Notifications => self.draw_notifications(rect),
            Kind2::Search(search) => self.draw_search(search, rect),
            Kind2::Menu(menu) => self.draw_menu(menu, rect),
            Kind2::Layouts { .. } => self.draw_layouts(rect),
        }
        if let Some(saved) = saved {
            self.frame.fade_toward(&saved, (around.0, around.1), 255 - alpha);
        }
        self.popup = Some(popup);
    }

    fn draw_control(&mut self, rect: Rect) {
        let p = palette();
        let layout = control_layout(rect);
        let hover = self.hover;
        let network = net::with(|n| (n.link_up(), n.ip()));
        let pings = net::with(|n| n.firewall.answer_pings).unwrap_or(false);
        let (network_title, network_detail, connected) = match network {
            None => ("Network", String::from("No network card"), false),
            Some((_, ip)) if ip != [0; 4] => ("Ethernet", net::ip_text(&ip), true),
            Some((true, _)) => ("Ethernet", String::from("Connecting…"), false),
            Some((false, _)) => ("Ethernet", String::from("No cable"), false),
        };
        // Wi-Fi: the card, if there is one, and that it can't be used yet
        // (the tile says why when clicked).
        let wifi_detail = String::from(if crate::wifi::card_name().is_some() { "No driver yet · click to test the card" } else { "No Wi-Fi card" });
        let tiles = [
            (Symbol::Network, network_title, network_detail, connected),
            (Symbol::Wifi, "Wi-Fi", wifi_detail, false),
            (Symbol::Moon, "Dark mode", String::from(if p.dark { "On" } else { "Off" }), p.dark),
            (Symbol::Bell, "Focus", String::from(if self.do_not_disturb { "On · notices wait" } else { "Off" }), self.do_not_disturb),
            (Symbol::Shield, "Firewall", String::from(if pings { "On · answers pings" } else { "On · stealth" }), true),
        ];
        let volume = self.settings.volume;
        let frame = &mut self.frame;
        for (i, (symbol, title, detail, on)) in tiles.into_iter().enumerate() {
            let (tx, ty, tw, th) = layout.tiles[i];
            let hovered = hover == 4001 + i as u64 && i != 0;
            card(frame, layout.tiles[i], hovered);
            let (cx, cy) = (tx + 12 + 17, ty + th / 2);
            let circle = if on { p.accent } else if p.dark { Color(72, 72, 80) } else { Color(206, 206, 214) };
            frame.fill_circle(cx * shape::PX, cy * shape::PX, 17 * shape::PX, circle);
            let ink = if on || p.dark { WHITE } else { p.text };
            icons::symbol(frame, symbol, cx - 9, cy - 9, 18, ink);
            frame.draw_text(tx + 56, ty + 13, &UI.ellipsize(title, (tw - 64) as usize), BODY_STRONG, p.text, None);
            frame.draw_text(tx + 56, ty + 35, &CAPTION.ellipsize(&detail, (tw - 64) as usize), CAPTION, p.text_secondary, None);
        }
        let brightness = backlight::level();
        let sliders = [
            (layout.brightness, "Display", Symbol::Sun, brightness, 4006),
            (layout.volume, "Sound", super::volume_symbol(volume), Some(volume), 4007),
        ];
        for (card_rect, label, symbol, level, key) in sliders {
            let (cx, cy, _, _) = card_rect;
            card(frame, card_rect, hover == key && level.is_some());
            frame.draw_text(cx + 14, cy + 10, label, BODY_STRONG, p.text, None);
            let track = slider_track(card_rect);
            icons::symbol(frame, symbol, cx + 14, track.1 - 5, 18, p.text_secondary);
            match level {
                Some(level) => {
                    slider(frame, track, level);
                    frame.draw_text(track.0 + track.2 + 14, UI.centered_top(track.1 - 8, 24), &format!("{level}%"), UI, p.text_secondary, None);
                }
                None => {
                    frame.draw_text(track.0, UI.centered_top(track.1 - 8, 24), "Not available on this screen", UI, p.text_tertiary, None);
                }
            }
        }
        for (button, label, symbol, key) in [(layout.settings, "Settings", Symbol::Chevron, 4008), (layout.lock, "Lock", Symbol::Lock, 4009)] {
            card(frame, button, hover == key);
            let (bx, by, bw, bh) = button;
            let span = 16 + 8 + UI.width(label) as i32;
            let left = bx + (bw - span) / 2;
            icons::symbol(frame, if label == "Settings" { Symbol::Grid } else { symbol }, left, by + (bh - 16) / 2, 16, p.text);
            frame.draw_text(left + 24, UI.centered_top(by, bh), label, UI, p.text, None);
        }
    }

    fn draw_notifications(&mut self, rect @ (x, y, w, h): Rect) {
        let p = palette();
        let time = rtc::now();
        let (year, month, today) = (time.year as i32, time.month as i32, time.day as i32);
        const MONTHS: [&str; 12] = ["January", "February", "March", "April", "May", "June", "July", "August", "September", "October", "November", "December"];
        let frame = &mut self.frame;
        // This month: Monday first, today in the accent colour.
        let calendar = (x + PAD, y + PAD, w - 2 * PAD, 236);
        card(frame, calendar, false);
        let title = format!("{} {year}", MONTHS.get(month as usize - 1).copied().unwrap_or("?"));
        frame.draw_text(calendar.0 + 14, calendar.1 + 12, &title, BODY_STRONG, p.text, None);
        let cell_w = (calendar.2 - 20) / 7;
        let grid_x = calendar.0 + 10;
        for (i, day) in ["Mo", "Tu", "We", "Th", "Fr", "Sa", "Su"].iter().enumerate() {
            let cx = grid_x + i as i32 * cell_w + (cell_w - CAPTION.width(day) as i32) / 2;
            frame.draw_text(cx, calendar.1 + 44, day, CAPTION, p.text_tertiary, None);
        }
        let first = (weekday(year, month, 1) as i32 + 6) % 7; // Monday is 0
        let days = days_in_month(year, month);
        for day in 1..=days {
            let slot = first + day - 1;
            let (column, row) = (slot % 7, slot / 7);
            let (cx, cy) = (grid_x + column * cell_w + cell_w / 2, calendar.1 + 80 + row * 28);
            let text = format!("{day}");
            if day == today {
                frame.fill_circle(cx * shape::PX, cy * shape::PX, 13 * shape::PX, p.accent);
            }
            let color = if day == today { WHITE } else { p.text };
            frame.draw_text(cx - UI.width(&text) as i32 / 2, UI.centered_top(cy - 12, 24), &text, UI, color, None);
        }

        // What the island said, newest first.
        let header_y = calendar.1 + calendar.3 + 14;
        frame.draw_text(x + PAD + 4, header_y, "Notifications", BODY_STRONG, p.text, None);
        if !self.past.is_empty() {
            let clear = notifications_clear(rect);
            card(frame, clear, self.hover == 4001);
            frame.draw_text(clear.0 + 12, UI.centered_top(clear.1, clear.3), "Clear", UI, p.text, None);
        }
        let mut top = header_y + 34;
        if self.past.is_empty() {
            let text = "Nothing new";
            frame.draw_text(x + (w - UI.width(text) as i32) / 2, top + 14, text, UI, p.text_tertiary, None);
        }
        for past in &self.past {
            if top + 56 > y + h - PAD {
                break;
            }
            let item = (x + PAD, top, w - 2 * PAD, 56);
            card(frame, item, false);
            match past.badge {
                Badge::App(icon) => icons::draw(frame, icon, item.0 + 12, top + 16, 24),
                Badge::Symbol(symbol) => icons::symbol(frame, symbol, item.0 + 15, top + 19, 18, p.text),
            }
            let room = (item.2 - 48 - 60) as usize;
            frame.draw_text(item.0 + 48, top + 9, &UI.ellipsize(&past.text, room), BODY_STRONG, p.text, None);
            frame.draw_text(item.0 + 48, top + 31, &CAPTION.ellipsize(&past.detail, room), CAPTION, p.text_secondary, None);
            let time_x = item.0 + item.2 - 12 - CAPTION.width(&past.time) as i32;
            frame.draw_text(time_x, top + 10, &past.time, CAPTION, p.text_tertiary, None);
            top += 64;
        }
    }

    fn draw_search(&mut self, search: &Search, rect @ (x, y, w, _): Rect) {
        let p = palette();
        let rows = self.search_rows(search, rect);
        let hover = self.hover;
        let frame = &mut self.frame;
        icons::symbol(frame, Symbol::Search, x + 22, y + 20, 24, p.text_secondary);
        let text_y = SUBTITLE.centered_top(y, 64);
        if search.query.is_empty() {
            frame.draw_text(x + 60, text_y, "Search apps, files and settings", SUBTITLE, p.text_tertiary, None);
        } else {
            let end = frame.draw_text(x + 60, text_y, &search.query, SUBTITLE, p.text, None);
            frame.fill_rect(end + 2, y + 18, 2, 28, p.accent);
        }
        if rows.is_empty() {
            return;
        }
        frame.blend_rect(x + 12, y + 63, w - 24, 1, p.text, 40);
        let mut group = "";
        for (index, (row, found)) in rows.iter().enumerate() {
            let (rx, ry, rw, rh) = *row;
            if found.group != group {
                group = found.group;
                frame.draw_text(rx + 12, ry - 22, group, CAPTION, p.text_tertiary, None);
            }
            let chosen = index == search.selected || hover == 4001 + index as u64;
            if chosen {
                frame.round_rect(row.0, row.1, row.2, row.3, 10, p.accent, if index == search.selected { 255 } else { 120 }, corners::ALL);
            }
            let (ink, faint) = if chosen && index == search.selected { (WHITE, WHITE.mix(p.accent, 70)) } else { (p.text, p.text_secondary) };
            icons::draw(frame, found.icon, rx + 10, ry + (rh - 28) / 2, 28);
            let end = frame.draw_text(rx + 50, UI.centered_top(ry, rh), &found.title, BODY_STRONG, ink, None);
            let room = (rw - (end - rx) - 24).max(0) as usize;
            frame.draw_text(end + 10, UI.centered_top(ry, rh), &CAPTION.ellipsize(&found.detail, room), CAPTION, faint, None);
        }
    }

    fn draw_menu(&mut self, menu: &Menu, rect: Rect) {
        let p = palette();
        let hover = self.hover;
        let frame = &mut self.frame;
        for (index, ((rx, ry, rw, rh), item)) in menu_rows(menu, rect).into_iter().enumerate() {
            let hovered = hover == 4001 + index as u64 && item.action.is_some();
            if hovered {
                frame.round_rect(rx, ry, rw, rh, 6, p.accent, 255, corners::ALL);
            }
            let color = match () {
                _ if hovered => WHITE,
                _ if item.action.is_none() => p.text_tertiary,
                _ => p.text,
            };
            let font = if item.action.is_none() { CAPTION } else { UI };
            frame.draw_text(rx + 12, font.centered_top(ry, rh), &item.label, font, color, None);
            if item.divider {
                frame.blend_rect(rx + 6, ry + rh + 4, rw - 12, 1, p.text, 40);
            }
        }
    }

    fn draw_layouts(&mut self, rect: Rect) {
        let p = palette();
        let hover = self.hover;
        let frame = &mut self.frame;
        for (index, ((zx, zy, zw, zh), _)) in layout_zones(rect).into_iter().enumerate() {
            let hovered = hover == 4001 + index as u64;
            let (fill, amount) = if hovered { (p.accent, 255) } else { (p.hover, if p.dark { 60 } else { 40 }) };
            frame.round_rect(zx, zy, zw, zh, 4, fill, amount, corners::ALL);
        }
    }
}

// Layouts of the popups' parts.

fn control_layout((x, y, w, _): Rect) -> ControlLayout {
    let tile_w = (w - 3 * PAD) / 2;
    let tile = |column: i32, row: i32| (x + PAD + column * (tile_w + PAD), y + PAD + row * 74, tile_w, 64);
    let card_w = w - 2 * PAD;
    // Wired and Wi-Fi, dark mode and Focus, then the firewall across.
    ControlLayout {
        tiles: [tile(0, 0), tile(1, 0), tile(0, 1), tile(1, 1), (x + PAD, y + PAD + 148, card_w, 64)],
        brightness: (x + PAD, y + PAD + 222, card_w, 64),
        volume: (x + PAD, y + PAD + 296, card_w, 64),
        settings: (x + PAD, y + PAD + 370, tile_w, 36),
        lock: (x + 2 * PAD + tile_w, y + PAD + 370, tile_w, 36),
    }
}

/// The slider in a Control Center card.
fn slider_track((x, y, w, _): Rect) -> Rect {
    (x + 44, y + 42, w - 44 - 64, 6)
}

fn notifications_clear((x, y, w, _): Rect) -> Rect {
    let width = UI.width("Clear") as i32 + 24;
    (x + w - PAD - width, y + PAD + 236 + 8, width, 28)
}

fn menu_rows<'a>(menu: &'a Menu, (x, y, w, _): Rect) -> Vec<(Rect, &'a Item)> {
    let mut top = y + 6;
    menu.items
        .iter()
        .map(|item| {
            let row = (x + 6, top, w - 12, MENU_ROW);
            top += MENU_ROW + if item.divider { 9 } else { 0 };
            (row, item)
        })
        .collect()
}

/// Each zone of each snap layout, where the flyout is at `rect`.
fn layout_zones((x, y, _, _): Rect) -> Vec<(Rect, Snap)> {
    let mut zones = Vec::new();
    for (index, layout) in LAYOUTS.iter().enumerate() {
        let (lx, ly) = (x + PAD + index as i32 * (LAYOUT_W + 12), y + PAD);
        for &(snap, (zx, zy, zw, zh)) in layout.iter() {
            let gap = 2;
            let rect = (
                lx + zx * LAYOUT_W / 1000 + gap,
                ly + zy * LAYOUT_H / 1000 + gap,
                zw * LAYOUT_W / 1000 - 2 * gap,
                zh * LAYOUT_H / 1000 - 2 * gap,
            );
            zones.push((rect, snap));
        }
    }
    zones
}

/// A rounded, slightly lighter (or darker) patch of the glass.
fn card(frame: &mut Surface, (x, y, w, h): Rect, hovered: bool) {
    let p = palette();
    let amount = match (p.dark, hovered) {
        (true, false) => 20,
        (true, true) => 36,
        (false, false) => 120,
        (false, true) => 180,
    };
    let fill = if p.dark { WHITE } else { WHITE };
    frame.round_rect(x, y, w, h, 12, fill, amount, corners::ALL);
    if !p.dark {
        frame.round_outline(x, y, w, h, 12, BLACK, 18);
    }
}

/// A slider's track, filled to `level` (0 to 100), with its knob.
fn slider(frame: &mut Surface, (x, y, w, h): Rect, level: u8) {
    let p = palette();
    let filled = w * level.min(100) as i32 / 100;
    frame.round_rect(x, y, w, h, h / 2, p.text, if p.dark { 50 } else { 40 }, corners::ALL);
    frame.fill_round_rect(x, y, filled.max(h), h, h / 2, p.accent);
    let (kx, ky) = ((x + filled) * shape::PX, (y + h / 2) * shape::PX);
    frame.fill_circle(kx, ky, 10 * shape::PX, WHITE);
    frame.faint_circle(kx, ky, 10 * shape::PX, shape::PX, BLACK, 50);
}

fn days_in_month(year: i32, month: i32) -> i32 {
    match month {
        2 if (year % 4 == 0 && year % 100 != 0) || year % 400 == 0 => 29,
        2 => 28,
        4 | 6 | 9 | 11 => 30,
        _ => 31,
    }
}

/// Collects the files and folders under `folder` for search, a few levels
/// deep and up to a few thousand (skipping Genesis's own folder).
fn gather(folder: &str, depth: usize, out: &mut Vec<String>) {
    if depth > 5 || out.len() >= 3000 {
        return;
    }
    let Ok(entries) = fs::list(folder) else { return };
    for entry in entries {
        if out.len() >= 3000 {
            return;
        }
        if depth == 0 && entry.name.eq_ignore_ascii_case("genesis") {
            continue;
        }
        let path = format!("{}/{}", folder.trim_end_matches('/'), entry.name);
        out.push(path.clone());
        if entry.is_dir {
            gather(&path, depth + 1, out);
        }
    }
}

