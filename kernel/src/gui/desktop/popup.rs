//! Popups: panels of frosted glass that open over everything else, one at a
//! time, and close when you click elsewhere or press Escape.
//! - Control Center (the menu bar's status icons, or Win+A): tiles for the
//!   network (Wi-Fi, or the cable on a PC without), Bluetooth, dark mode,
//!   Do Not Disturb and the firewall, sliders for the screen's brightness and the
//!   volume, and Settings and Lock.
//! - Notifications (the menu bar's date, or Win+N): this month's calendar,
//!   and what the island has said.
//! - Search (Ctrl+Space or Win+S): apps, files and settings, as you type;
//!   and arithmetic's answer (`12*7+3`), which Enter copies.
//! - Menus (the right mouse button): what can be done with what's under it.
//! - Snap layouts (pointing at a window's green button): where to put it.
//! - Wi-Fi (Control Center's Wi-Fi tile): on or off, the networks around,
//!   and a password to join one.
//! - Bluetooth (its tile, on a PC that has it; see `bluetooth`): on or off,
//!   the devices around, and pairing one.

use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

use super::bluetooth::{self, BluetoothPanel};
use super::island::Badge;
use super::{BAR_HEIGHT, Desktop, Drag, Launch, Rect, Snap, WORK_TOP, grow, inside, launcher, other_apps, pinned, weekday};
use crate::gui::anim::{self, Spring};
use crate::gui::icons::{self, Icon, Symbol};
use crate::gui::surface::{BLACK, BODY_STRONG, CAPTION, Color, SUBTITLE, Surface, UI, WHITE, corners, shape};
use crate::gui::theme::{Accent, Appearance, Palette, palette};
use crate::{backlight, fs, net, rtc};

/// What a switched-on circle (a Control Center tile's, the badge of the
/// network Wi-Fi is in) is filled with, and the ink for its icon: the
/// accent colour and white, except Graphite in the dark look, whose mid
/// grey is too close to an off circle's dark grey: there it's near-white
/// with dark ink, so on and off can't be mistaken.
pub(super) fn on_circle(p: &Palette) -> (Color, Color) {
    if p.dark && p.accent == Accent::Graphite.color(Appearance::Dark) {
        (Color(232, 232, 236), Color(30, 30, 34))
    } else {
        (p.accent, WHITE)
    }
}

const PANEL_WIDTH: i32 = 360;
const RADIUS: i32 = 16;
pub(super) const PAD: i32 = 14;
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
    Wifi(WifiPanel),
    Bluetooth(BluetoothPanel),
}

/// The Wi-Fi panel: the network opened in it (to join, or to leave), and
/// the password typed for it.
pub(super) struct WifiPanel {
    selected: Option<(crate::wifi::Network, String)>,
}

impl WifiPanel {
    pub(super) fn new() -> WifiPanel {
        WifiPanel { selected: None }
    }

    /// Whether the password field is showing (and takes typing): not for
    /// a network it's in, or one it remembers.
    fn asking(&self) -> bool {
        self.selected
            .as_ref()
            .is_some_and(|(network, _)| network.security != crate::wifi::Security::Open && !is_joined(network) && !crate::wifi::remembered(network))
    }
}

impl Drop for WifiPanel {
    fn drop(&mut self) {
        // A password typed and not used isn't left in memory.
        if let Some((_, password)) = &mut self.selected {
            wipe(password);
        }
    }
}

/// Zeroes a password before it's let go.
fn wipe(text: &mut String) {
    // SAFETY: zero bytes are still UTF-8; volatile, so it isn't skipped.
    for byte in unsafe { text.as_bytes_mut() } {
        unsafe { core::ptr::write_volatile(byte, 0) };
    }
    text.clear();
}

/// A row in the Wi-Fi and Bluetooth panels, their header, the space a
/// section's name takes, and the most rows.
pub(super) const WIFI_ROW: i32 = 40;
pub(super) const WIFI_HEADER: i32 = 50;
pub(super) const WIFI_SECTION: i32 = 26;
pub(super) const WIFI_ROWS: usize = 8;
/// The panel at its tallest (for redrawing as it changes size).
const WIFI_TALLEST: i32 = WIFI_HEADER + 2 * WIFI_SECTION + (WIFI_ROWS as i32 + 1) * (WIFI_ROW + 2) + 100 + 16;

/// A network opened in the panel: its card, and its parts.
struct Opened {
    field: Option<Rect>,
    /// Connect (or Disconnect), and Cancel.
    main: Rect,
    cancel: Rect,
}

/// Where the Wi-Fi panel's parts are.
struct WifiLayout {
    toggle: Rect,
    scan: Option<Rect>,
    sections: Vec<(i32, &'static str)>,
    rows: Vec<(Rect, crate::wifi::Found)>,
    opened: Option<Opened>,
    /// Where text goes when there's nothing to list.
    note: Option<i32>,
    /// Where the last join's failure is said (if it failed).
    failure: Option<i32>,
    bottom: i32,
}

/// The networks to list: one row per name (its strongest router), named
/// ones only, strongest first.
fn wifi_list() -> Vec<crate::wifi::Found> {
    let mut list: Vec<crate::wifi::Found> = Vec::new();
    for found in crate::wifi::networks() {
        if found.network.ssid.is_empty() || list.iter().any(|f| f.network.ssid == found.network.ssid) {
            continue;
        }
        list.push(found);
    }
    list.truncate(WIFI_ROWS);
    list
}

fn wifi_on(state: &crate::wifi::State) -> bool {
    !matches!(state, crate::wifi::State::Off | crate::wifi::State::Failed(_))
}

/// The network Wi-Fi is in (or joining), by name.
fn joined_name() -> Option<String> {
    match crate::wifi::state() {
        crate::wifi::State::Joined(name) | crate::wifi::State::Joining(name) => Some(name),
        _ => None,
    }
}

fn is_joined(network: &crate::wifi::Network) -> bool {
    joined_name().is_some_and(|name| name == network.name())
}

fn wifi_layout(panel: &WifiPanel, (x, y, w, _): Rect) -> WifiLayout {
    let toggle = (x + w - PAD - 40, y + PAD + 1, 40, 22);
    let mut layout = WifiLayout { toggle, scan: None, sections: Vec::new(), rows: Vec::new(), opened: None, note: None, failure: None, bottom: 0 };
    let mut top = y + WIFI_HEADER;
    if wifi_on(&crate::wifi::state()) && crate::wifi::last_failure().is_some() {
        layout.failure = Some(top);
        top += 24;
    }
    if !wifi_on(&crate::wifi::state()) {
        layout.note = Some(top);
        layout.bottom = top + 34;
        return layout;
    }
    let list = wifi_list();
    let joined = joined_name();
    let (connected, others): (Vec<_>, Vec<_>) = list.into_iter().partition(|f| joined.as_deref() == Some(f.network.name().as_str()));
    let place = |layout: &mut WifiLayout, top: &mut i32, found: crate::wifi::Found| {
        let opened = panel.selected.as_ref().is_some_and(|(n, _)| n.ssid == found.network.ssid);
        let asks = opened && panel.asking();
        let height = match (opened, asks) {
            (false, _) => WIFI_ROW,
            (true, true) => WIFI_ROW + 94,
            (true, false) => WIFI_ROW + 50,
        };
        let row @ (rx, ry, rw, rh) = (x + 6, *top, w - 12, height);
        if opened {
            let main = (rx + rw - 12 - 100, ry + rh - 12 - 30, 100, 30);
            let cancel = (main.0 - 8 - 84, main.1, 84, 30);
            let field = asks.then_some((rx + 44, ry + 46, rw - 44 - 12, 34));
            layout.opened = Some(Opened { field, main, cancel });
        }
        layout.rows.push((row, found));
        *top += height + 2;
    };
    for found in connected {
        layout.sections.push((top, "Connected"));
        top += WIFI_SECTION;
        place(&mut layout, &mut top, found);
        top += 6;
    }
    layout.sections.push((top, "Networks"));
    layout.scan = Some((x + w - PAD - 52, top - 3, 52, 22));
    top += WIFI_SECTION;
    if others.is_empty() {
        layout.note = Some(top);
        top += 34;
    }
    for found in others {
        place(&mut layout, &mut top, found);
    }
    layout.bottom = top + 8;
    layout
}

/// Arcs (1 to 3) of the Wi-Fi fan for a signal in dBm.
fn strength(signal: i8) -> usize {
    match signal {
        -60.. => 3,
        -72..=-61 => 2,
        _ => 1,
    }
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
    /// Puts this text on the clipboard (a sum's answer).
    Copy(String),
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

/// Control Center's tiles.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Tile {
    Network,
    Bluetooth,
    Dark,
    Focus,
    Firewall,
}

/// Hover keys of Control Center's other parts (its tiles are 4001 on).
const BRIGHTNESS: usize = 11;
const VOLUME: usize = 12;
const SETTINGS: usize = 13;
const LOCK: usize = 14;

/// Where Control Center's parts are.
struct ControlLayout {
    tiles: Vec<(Tile, Rect)>,
    brightness: Rect,
    volume: Rect,
    settings: Rect,
    lock: Rect,
    height: i32,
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
    matches!(
        (a, b),
        (Kind2::Control, Kind2::Control) | (Kind2::Notifications, Kind2::Notifications) | (Kind2::Search(_), Kind2::Search(_)) | (Kind2::Wifi(_), Kind2::Wifi(_)) | (Kind2::Bluetooth(_), Kind2::Bluetooth(_))
    )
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
            Kind2::Control => (right, BAR_HEIGHT + 8, PANEL_WIDTH, control_layout((0, 0, PANEL_WIDTH, 0)).height),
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
            Kind2::Wifi(panel) => {
                let top = BAR_HEIGHT + 8;
                let height = wifi_layout(panel, (right, top, PANEL_WIDTH, 0)).bottom - top;
                (right, top, PANEL_WIDTH, height)
            }
            Kind2::Bluetooth(panel) => {
                let top = BAR_HEIGHT + 8;
                (right, top, PANEL_WIDTH, panel.height((right, top, PANEL_WIDTH, 0)))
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
                let others = [(BRIGHTNESS, layout.brightness), (VOLUME, layout.volume), (SETTINGS, layout.settings), (LOCK, layout.lock)];
                let tiles = layout.tiles.iter().enumerate().map(|(i, (_, tile))| (i + 1, *tile));
                tiles.chain(others).find(|(_, rect)| inside(*rect, x, y)).map_or(0, |(key, _)| key)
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
            Kind2::Wifi(panel) => {
                let layout = wifi_layout(panel, rect);
                let opened = layout.opened.as_ref();
                if inside(layout.toggle, x, y) {
                    1
                } else if layout.scan.is_some_and(|scan| inside(scan, x, y)) {
                    2
                } else if opened.is_some_and(|o| inside(o.main, x, y)) {
                    50
                } else if opened.is_some_and(|o| inside(o.cancel, x, y)) {
                    51
                } else {
                    layout.rows.iter().position(|(r, _)| inside(*r, x, y)).map_or(0, |i| i + 3)
                }
            }
            Kind2::Bluetooth(panel) => panel.part_at(rect, x, y),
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
        let Some(mut popup) = self.popup.take() else { return true };
        let mut keep = true;
        // Another popup to open instead.
        let mut open = None;
        match &mut popup.kind {
            Kind2::Control => {
                let layout = control_layout(rect);
                let tile = layout.tiles.iter().find(|(_, rect)| inside(*rect, x, y)).map(|(tile, _)| *tile);
                if let Some(tile) = tile {
                    match tile {
                        // Wi-Fi on (if it isn't) and its panel. (On a PC
                        // without Wi-Fi it just says how the cable is.)
                        Tile::Network => {
                            if crate::wifi::present() {
                                if !wifi_on(&crate::wifi::state()) {
                                    crate::wifi::turn_on();
                                }
                                open = Some(Kind2::Wifi(WifiPanel::new()));
                            }
                        }
                        // Its panel, where it's turned on.
                        Tile::Bluetooth => open = Some(Kind2::Bluetooth(BluetoothPanel::new())),
                        Tile::Dark => {
                            let dark = palette().dark;
                            let _ = crate::gui::settings::change(if dark { "appearance=light" } else { "appearance=dark" });
                        }
                        Tile::Focus => self.do_not_disturb = !self.do_not_disturb,
                        Tile::Firewall => {
                            let answer = !net::with(|n| n.firewall.answer_pings).unwrap_or(false);
                            net::with(|n| n.firewall.answer_pings = answer);
                            let _ = crate::gui::settings::change(if answer { "pings=on" } else { "pings=off" });
                        }
                    }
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
            Kind2::Bluetooth(panel) => {
                panel.click(rect, x, y);
                self.damage(self.popup_reach_of(&popup));
            }
            Kind2::Wifi(panel) => {
                let before = self.popup_reach_of_kind(&Kind2::Wifi(WifiPanel::new()));
                self.damage(before);
                let layout = wifi_layout(panel, rect);
                let opened = layout.opened.as_ref();
                if inside(layout.toggle, x, y) {
                    // (Remembered: off stays off at the next sign-in.)
                    if wifi_on(&crate::wifi::state()) {
                        crate::wifi::request(crate::wifi::Request::Off);
                        let _ = crate::gui::settings::change("wifi=off");
                    } else {
                        crate::wifi::turn_on();
                        let _ = crate::gui::settings::change("wifi=on");
                    }
                    panel.selected = None;
                } else if layout.scan.is_some_and(|scan| inside(scan, x, y)) {
                    crate::wifi::request(crate::wifi::Request::Scan);
                } else if let (Some(opened), Some((network, password))) = (opened, &mut panel.selected) {
                    if inside(opened.main, x, y) {
                        if is_joined(network) {
                            crate::wifi::request(crate::wifi::Request::Leave);
                            panel.selected = None;
                        } else if crate::wifi::remembered(network) {
                            crate::wifi::request(crate::wifi::Request::JoinSaved(network.clone()));
                            panel.selected = None;
                        } else if network.security == crate::wifi::Security::Open || password.len() >= 8 {
                            let password = core::mem::take(password);
                            crate::wifi::request(crate::wifi::Request::Join(network.clone(), password));
                            panel.selected = None;
                        }
                    } else if inside(opened.cancel, x, y) {
                        // For a network it remembers, this is Forget.
                        if crate::wifi::remembered(network) {
                            if is_joined(network) {
                                crate::wifi::request(crate::wifi::Request::Leave);
                            }
                            crate::wifi::forget(network);
                        }
                        panel.selected = None;
                    } else if let Some((_, found)) = layout.rows.iter().find(|(r, _)| inside(*r, x, y))
                        && found.network.ssid != network.ssid
                    {
                        // Another network: that one opens instead.
                        wipe(password);
                        panel.selected = Some((found.network.clone(), String::new()));
                    }
                } else if let Some((_, found)) = layout.rows.iter().find(|(r, _)| inside(*r, x, y)) {
                    let security = found.network.security;
                    if security.joinable() || is_joined(&found.network) {
                        panel.selected = Some((found.network.clone(), String::new()));
                    } else {
                        let why = format!("Genesis can't join {} networks yet", security.name());
                        let notice = super::island::Notice::new(Badge::Symbol(Symbol::Wifi), found.network.name(), why);
                        self.notify(notice, 4000);
                    }
                }
            }
        }
        if let Some(kind) = open {
            self.popup = Some(popup);
            self.close_popup();
            self.popup = None;
            self.open_popup(kind);
            // (What was under the pointer in Control Center isn't, now.)
            self.update_hover();
            return true;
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

    /// Draws the popup again, and where it was if it was bigger.
    pub(super) fn damage_popup(&mut self) {
        if let Some(popup) = &self.popup {
            self.damage(self.popup_reach_of(popup));
        }
    }

    fn popup_reach_of(&self, popup: &Popup) -> Rect {
        self.popup_reach_of_kind(&popup.kind)
    }

    fn popup_reach_of_kind(&self, kind: &Kind2) -> Rect {
        let (x, y, w, h) = self.popup_rect_for(kind);
        // (At its biggest, for panels that change size.)
        let h = match kind {
            Kind2::Wifi(_) => h.max(WIFI_TALLEST),
            Kind2::Bluetooth(_) => h.max(bluetooth::TALLEST),
            _ => h,
        };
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
        } else if let Kind2::Wifi(panel) = &mut popup.kind
            && panel.asking()
            && let Some((network, password)) = &mut panel.selected
        {
            match key {
                crate::keyboard::BACKSPACE => {
                    password.pop();
                }
                b'\n' if password.len() >= 8 => {
                    let password = core::mem::take(password);
                    crate::wifi::request(crate::wifi::Request::Join(network.clone(), password));
                    panel.selected = None;
                    self.popup = Some(popup);
                    self.damage(before);
                    self.close_popup();
                    return true;
                }
                // WPA2's passwords are 8 to 63 characters.
                b' '..=b'~' if password.len() < 63 => password.push(key as char),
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
            Action::Copy(text) => {
                crate::clipboard::set(text.as_bytes());
                let notice = super::island::Notice::new(Badge::App(Icon::Calculator), format!("Copied {text}"), String::new());
                self.notify(notice, 2000);
            }
        }
        true
    }

    // Search.

    fn search_results(&self, search: &Search) -> Vec<Found> {
        let query = search.query.to_ascii_lowercase();
        let matches = |text: &str| text.to_ascii_lowercase().contains(&query);
        let mut found = Vec::new();
        // A sum: its answer first.
        if let Some(value) = genesis_calc::evaluate(&search.query) {
            let answer = genesis_calc::format(value);
            found.push(Found {
                icon: Icon::Calculator,
                title: format!("= {answer}"),
                detail: String::from("Enter copies the answer"),
                group: "Calculator",
                action: Action::Copy(answer),
            });
        }
        let apps = pinned().into_iter().chain(other_apps()).chain(self.console_programs.iter().map(|name| launcher(name, Icon::Letter(name.chars().next().unwrap_or('?').to_ascii_uppercase()), Launch::Console(name.clone()))));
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
            Kind2::Wifi(panel) => self.draw_wifi(panel, rect),
            Kind2::Bluetooth(panel) => {
                let hover = self.hover;
                panel.draw(&mut self.frame, rect, hover);
            }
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
        let network = net::with(|n| (n.link_up(), n.ip(), n.through_wifi()));
        let pings = net::with(|n| n.firewall.answer_pings).unwrap_or(false);
        let cable_in_use = matches!(network, Some((true, ip, false)) if ip != [0; 4]);
        // The network tile: Wi-Fi (opening its panel), or on a PC without
        // Wi-Fi, the cable.
        let wifi = crate::wifi::present();
        let network_tile = if wifi {
            let state = crate::wifi::state();
            let detail = match &state {
                crate::wifi::State::Off if cable_in_use => String::from("Off · Ethernet in use"),
                crate::wifi::State::Off => String::from("Off"),
                crate::wifi::State::Joined(name) => name.clone(),
                state => {
                    let text = crate::wifi::describe(state);
                    let mut chars = text.chars();
                    chars.next().map(|c| c.to_uppercase().chain(chars).collect()).unwrap_or_default()
                }
            };
            (Symbol::Wifi, "Wi-Fi", detail, wifi_on(&state))
        } else {
            match network {
                None => (Symbol::Network, "Network", String::from("No network card"), false),
                Some((_, ip, _)) if ip != [0; 4] => (Symbol::Network, "Ethernet", net::ip_text(&ip), true),
                Some((true, _, _)) => (Symbol::Network, "Ethernet", String::from("Connecting…"), false),
                Some((false, _, _)) => (Symbol::Network, "Ethernet", String::from("No cable"), false),
            }
        };
        let volume = self.settings.volume;
        let frame = &mut self.frame;
        for (i, &(tile, tile_rect @ (tx, ty, tw, th))) in layout.tiles.iter().enumerate() {
            let (symbol, title, detail, on) = match tile {
                Tile::Network => network_tile.clone(),
                Tile::Bluetooth => {
                    let (detail, on) = bluetooth::summary();
                    (Symbol::Bluetooth, "Bluetooth", detail, on)
                }
                Tile::Dark => (Symbol::Moon, "Dark mode", String::from(if p.dark { "On" } else { "Off" }), p.dark),
                Tile::Focus => (Symbol::Bell, "Focus", String::from(if self.do_not_disturb { "On · notices wait" } else { "Off" }), self.do_not_disturb),
                Tile::Firewall => (Symbol::Shield, "Firewall", String::from(if pings { "On · answers pings" } else { "On · stealth" }), true),
            };
            let hovered = hover == 4001 + i as u64 && (tile != Tile::Network || wifi);
            card(frame, tile_rect, hovered);
            let (cx, cy) = (tx + 12 + 17, ty + th / 2);
            let (on_fill, on_ink) = on_circle(&p);
            let circle = if on { on_fill } else if p.dark { Color(72, 72, 80) } else { Color(206, 206, 214) };
            frame.fill_circle(cx * shape::PX, cy * shape::PX, 17 * shape::PX, circle);
            let ink = if on { on_ink } else if p.dark { WHITE } else { p.text };
            icons::symbol(frame, symbol, cx - 9, cy - 9, 18, ink);
            frame.draw_text(tx + 56, ty + 13, &UI.ellipsize(title, (tw - 64) as usize), BODY_STRONG, p.text, None);
            frame.draw_text(tx + 56, ty + 35, &CAPTION.ellipsize(&detail, (tw - 64) as usize), CAPTION, p.text_secondary, None);
        }
        let brightness = backlight::level();
        let sliders = [
            (layout.brightness, "Display", Symbol::Sun, brightness, 4000 + BRIGHTNESS as u64),
            (layout.volume, "Sound", super::volume_symbol(volume), Some(volume), 4000 + VOLUME as u64),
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
        for (button, label, symbol, key) in [(layout.settings, "Settings", Symbol::Chevron, 4000 + SETTINGS as u64), (layout.lock, "Lock", Symbol::Lock, 4000 + LOCK as u64)] {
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

    fn draw_wifi(&mut self, panel: &WifiPanel, rect @ (x, y, w, _): Rect) {
        let p = palette();
        let hover = self.hover;
        let state = crate::wifi::state();
        let on = wifi_on(&state);
        let layout = wifi_layout(panel, rect);
        let frame = &mut self.frame;
        // The header: its name, and the switch.
        frame.draw_text(x + PAD + 2, UI.centered_top(layout.toggle.1, layout.toggle.3), "Wi-Fi", BODY_STRONG, p.text, None);
        let (sx, sy, sw, sh) = layout.toggle;
        let track = if on { p.accent } else if p.dark { Color(76, 76, 84) } else { Color(212, 212, 218) };
        frame.fill_round_rect(sx, sy, sw, sh, sh / 2, track);
        let knob = (if on { sx + sw - sh / 2 } else { sx + sh / 2 }, sy + sh / 2);
        frame.fill_circle(knob.0 * shape::PX, (knob.1 + 1) * shape::PX, (sh / 2 - 2) * shape::PX, BLACK.mix(track, 180));
        frame.fill_circle(knob.0 * shape::PX, knob.1 * shape::PX, (sh / 2 - 2) * shape::PX, self::knob());
        frame.round_rect(x + PAD, y + WIFI_HEADER - 10, w - 2 * PAD, 1, 0, p.text, 34, corners::ALL);

        // Sections, and Scan.
        for &(top, label) in &layout.sections {
            frame.draw_text(x + PAD + 2, top + 2, label, CAPTION, p.text_secondary, None);
        }
        if let Some((bx, by, bw, bh)) = layout.scan {
            if hover == 4002 {
                button_fill(frame, (bx, by, bw, bh), bh / 2, true);
            }
            let busy = matches!(state, crate::wifi::State::Starting | crate::wifi::State::Scanning);
            let label = if busy { "…" } else { "Scan" };
            frame.draw_text(bx + (bw - CAPTION.width(label) as i32) / 2, CAPTION.centered_top(by, bh), label, CAPTION, p.accent, None);
        }
        if let (Some(top), Some(failure)) = (layout.failure, crate::wifi::last_failure()) {
            frame.draw_text(x + PAD + 2, top, &CAPTION.ellipsize(&failure, (w - 2 * PAD - 4) as usize), CAPTION, p.close_red, None);
        }
        if let Some(top) = layout.note {
            let note = match &state {
                crate::wifi::State::Off => "Wi-Fi is off",
                crate::wifi::State::Failed(_) => "Wi-Fi stopped · turn it on to try again",
                crate::wifi::State::Starting | crate::wifi::State::Scanning => "Looking for networks…",
                _ => "No networks found",
            };
            frame.draw_text(x + PAD + 2, top + 6, note, UI, p.text_tertiary, None);
        }

        // The networks.
        for (i, ((rx, ry, rw, rh), found)) in layout.rows.iter().enumerate() {
            let network = &found.network;
            let opened = panel.selected.as_ref().is_some_and(|(n, _)| n.ssid == network.ssid);
            let joined = is_joined(network);
            if opened {
                card(frame, (*rx, *ry, *rw, *rh), false);
            } else if hover == 4003 + i as u64 {
                button_fill(frame, (*rx, *ry, *rw, *rh), 10, false);
            }
            // The badge: the signal's fan in a circle (the accent colour
            // for the network Wi-Fi is in).
            let (cx, cy) = (rx + 8 + 13, ry + WIFI_ROW / 2);
            let (on_fill, on_ink) = on_circle(&p);
            let badge = if joined { on_fill } else if p.dark { Color(70, 70, 78) } else { Color(224, 224, 230) };
            frame.fill_circle(cx * shape::PX, cy * shape::PX, 13 * shape::PX, badge);
            let ink = if joined { on_ink } else { p.text };
            icons::wifi_signal(frame, cx - 8, cy - 9, 16, strength(found.signal), ink);
            // Its name; opened, what it is (Windows' way).
            let name = network.name();
            let secured = network.security != crate::wifi::Security::Open;
            let room = (rw - 44 - 34) as usize;
            if opened {
                frame.draw_text(rx + 44, ry + 7, &UI.ellipsize(&name, room), BODY_STRONG, p.text, None);
                let detail = match &state {
                    crate::wifi::State::Joining(_) if joined => String::from("Connecting…"),
                    _ if joined => String::from("Connected"),
                    _ if crate::wifi::remembered(network) => String::from("Saved · joined by itself when it's here"),
                    _ if secured => format!("Secured ({})", network.security.name()),
                    _ => String::from("Open"),
                };
                frame.draw_text(rx + 44, ry + 25, &detail, CAPTION, p.text_secondary, None);
            } else {
                let font = if joined { BODY_STRONG } else { UI };
                let saved = !joined && crate::wifi::remembered(network);
                let room = if saved { room.saturating_sub(CAPTION.width("Saved") + 10) } else { room };
                frame.draw_text(rx + 44, font.centered_top(*ry, WIFI_ROW), &font.ellipsize(&name, room), font, p.text, None);
                if saved {
                    let at = rx + rw - 34 - CAPTION.width("Saved") as i32;
                    frame.draw_text(at, CAPTION.centered_top(*ry, WIFI_ROW), "Saved", CAPTION, p.text_secondary, None);
                }
            }
            if secured {
                icons::symbol(frame, Symbol::Lock, rx + rw - 26, ry + WIFI_ROW / 2 - 7, 14, p.text_secondary);
            }
        }

        // The opened network: its password, Connect (or Disconnect) and
        // Cancel.
        if let (Some(opened), Some((network, password))) = (&layout.opened, &panel.selected) {
            if let Some((fx, fy, fw, fh)) = opened.field {
                let (fill, amount) = if p.dark { (BLACK, 90) } else { (WHITE, 200) };
                frame.round_rect(fx, fy, fw, fh, 8, fill, amount, corners::ALL);
                frame.round_outline(fx, fy, fw, fh, 8, p.accent, 255);
                if password.is_empty() {
                    frame.draw_text(fx + 12, UI.centered_top(fy, fh), "Password", UI, p.text_tertiary, None);
                    frame.fill_rect(fx + 11, fy + 9, 2, fh - 18, p.accent);
                } else {
                    let dots: String = password.chars().map(|_| '•').collect();
                    let end = frame.draw_text(fx + 12, UI.centered_top(fy, fh), &dots, UI, p.text, None);
                    frame.fill_rect(end + 1, fy + 9, 2, fh - 18, p.accent);
                }
            }
            let joined = is_joined(network);
            let saved = crate::wifi::remembered(network);
            let ready = joined || saved || network.security == crate::wifi::Security::Open || password.len() >= 8;
            let label = if joined { "Disconnect" } else { "Connect" };
            let (bx, by, bw, bh) = opened.main;
            let fill = if hover == 4050 && ready { p.accent.mix(p.text, 40) } else { p.accent };
            frame.round_rect(bx, by, bw, bh, 8, fill, if ready { 255 } else { 110 }, corners::ALL);
            frame.draw_text(bx + (bw - UI.width(label) as i32) / 2, UI.centered_top(by, bh), label, UI, WHITE, None);
            let (cx, cy, cw, ch) = opened.cancel;
            button_fill(frame, (cx, cy, cw, ch), 8, hover == 4051);
            let second = if saved { "Forget" } else { "Cancel" };
            frame.draw_text(cx + (cw - UI.width(second) as i32) / 2, UI.centered_top(cy, ch), second, UI, p.text, None);
        }
    }

    fn draw_layouts(&mut self, rect: Rect) {
        let p = palette();
        let hover = self.hover;
        let frame = &mut self.frame;
        for (index, ((zx, zy, zw, zh), _)) in layout_zones(rect).into_iter().enumerate() {
            let hovered = hover == 4001 + index as u64;
            let (fill, amount) = match (hovered, p.dark) {
                (true, _) => (p.accent, 255),
                (false, true) => (Color(72, 72, 82), 230),
                (false, false) => (p.hover, 40),
            };
            frame.round_rect(zx, zy, zw, zh, 4, fill, amount, corners::ALL);
        }
    }
}

// Layouts of the popups' parts.

fn control_layout((x, y, w, _): Rect) -> ControlLayout {
    let tile_w = (w - 3 * PAD) / 2;
    let tile = |column: i32, row: i32| (x + PAD + column * (tile_w + PAD), y + PAD + row * 74, tile_w, 64);
    let card_w = w - 2 * PAD;
    let mut tiles = alloc::vec![(Tile::Network, tile(0, 0)), (Tile::Dark, tile(1, 0)), (Tile::Focus, tile(0, 1)), (Tile::Firewall, tile(1, 1))];
    let mut below = y + PAD + 148;
    // On a PC with Bluetooth, that's next to the network, and the firewall
    // has a row to itself.
    if crate::bluetooth::present() {
        let (fx, fy, _, fh) = tile(0, 2);
        tiles = alloc::vec![
            (Tile::Network, tile(0, 0)),
            (Tile::Bluetooth, tile(1, 0)),
            (Tile::Dark, tile(0, 1)),
            (Tile::Focus, tile(1, 1)),
            (Tile::Firewall, (fx, fy, card_w, fh)),
        ];
        below += 74;
    }
    ControlLayout {
        tiles,
        brightness: (x + PAD, below, card_w, 64),
        volume: (x + PAD, below + 74, card_w, 64),
        settings: (x + PAD, below + 148, tile_w, 36),
        lock: (x + 2 * PAD + tile_w, below + 148, tile_w, 36),
        height: below + 148 + 36 + PAD - y,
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
pub(super) fn card(frame: &mut Surface, rect @ (x, y, w, h): Rect, hovered: bool) {
    let p = palette();
    if p.dark {
        // Dark grey, solid enough that a bright wallpaper behind the glass
        // doesn't turn it pale; a little lighter under the pointer.
        button_fill(frame, rect, 12, hovered);
    } else {
        frame.round_rect(x, y, w, h, 12, WHITE, if hovered { 180 } else { 120 }, corners::ALL);
        frame.round_outline(x, y, w, h, 12, BLACK, 18);
    }
}

/// A slider's track, filled to `level` (0 to 100), with its knob.
/// A button's face (or a row under the pointer): dark grey in the dark
/// look, a whisper of black in the light one.
pub(super) fn button_fill(frame: &mut Surface, (x, y, w, h): Rect, radius: i32, hovered: bool) {
    if palette().dark {
        let fill = if hovered { Color(64, 64, 74) } else { Color(46, 46, 54) };
        frame.round_rect(x, y, w, h, radius, fill, 225, corners::ALL);
        frame.round_outline(x, y, w, h, radius, WHITE, 14);
    } else {
        frame.round_rect(x, y, w, h, radius, BLACK, if hovered { 40 } else { 22 }, corners::ALL);
    }
}

/// A knob (on a slider or a switch): white in the light look, a soft
/// light grey in the dark one.
pub(super) fn knob() -> Color {
    if palette().dark { Color(218, 218, 226) } else { WHITE }
}

fn slider(frame: &mut Surface, (x, y, w, h): Rect, level: u8) {
    let p = palette();
    let filled = w * level.min(100) as i32 / 100;
    frame.round_rect(x, y, w, h, h / 2, p.text, if p.dark { 50 } else { 40 }, corners::ALL);
    frame.fill_round_rect(x, y, filled.max(h), h, h / 2, p.accent);
    let (kx, ky) = ((x + filled) * shape::PX, (y + h / 2) * shape::PX);
    frame.fill_circle(kx, ky, 10 * shape::PX, knob());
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

