//! The dock: a pane of frosted glass floating at the bottom of the screen.
//! Start comes first, then the pinned apps, then any other open windows.
//! Icons swell smoothly as the pointer passes over them, and hop when an
//! app starts; a pill under each shows the app is open, a longer one in the
//! accent colour for the app in front. Pointing at one shows its name.

use alloc::string::String;
use alloc::vec::Vec;

use super::{DOCK_GAP, DOCK_HEIGHT, DOCK_ICON, DOCK_MARGIN, DOCK_PAD, DOCK_SWELL, Desktop, Launch, Rect, grow, inside, pinned, union};
use crate::gui::anim::{self, Spring};
use crate::gui::apps::Kind;
use crate::gui::icons::{self, Icon};
use crate::gui::surface::{BLACK, Color, UI, corners};
use crate::gui::theme::palette;

/// The extra room on each side of the dividers (after Start, and before
/// windows that aren't pinned).
const DIVIDER: i32 = 10;
const RADIUS: i32 = 20;
/// How far from an icon's centre the pointer makes it swell.
const REACH: i32 = 150;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Key {
    Start,
    /// Task View: every window side by side.
    TaskView,
    /// A pinned app, by its place in `pinned()`.
    Pinned(usize),
    /// A window of an app that isn't pinned, by its id.
    Window(usize),
}

/// Whether an app has windows, and if the one in front is one of them.
#[derive(Clone, Copy, PartialEq, Eq)]
enum State {
    Closed,
    Open,
    Minimized,
    Front,
}

/// How one icon is moving.
struct Motion {
    key: Key,
    /// Its size in pixels.
    size: Spring,
    /// How far it has hopped up (negative), in pixels.
    hop: Spring,
}

pub struct Dock {
    motions: Vec<Motion>,
    /// Which apps were open, and which in front, when it was last drawn.
    states: Vec<State>,
}

impl Dock {
    pub fn new() -> Dock {
        Dock { motions: Vec::new(), states: Vec::new() }
    }

    fn motion(&self, key: Key) -> Option<&Motion> {
        self.motions.iter().find(|m| m.key == key)
    }
}

/// An icon in the dock, where it's drawn.
struct Slot {
    key: Key,
    rect: Rect,
    icon: Icon,
    label: String,
    state: State,
}

/// The pinned apps in the dock: all but About, which is in Start.
fn in_dock(index: usize, launch: &Launch) -> bool {
    let _ = index;
    *launch != Launch::App(Kind::About)
}

impl Desktop {
    /// What's in the dock, left to right.
    fn dock_items(&self) -> Vec<(Key, Icon, String, State)> {
        let focused = self.focused();
        let state_of = |windows: &[usize]| match () {
            _ if windows.iter().any(|&w| Some(w) == focused) => State::Front,
            _ if windows.iter().any(|&w| !self.windows[w].minimized) => State::Open,
            _ if !windows.is_empty() => State::Minimized,
            _ => State::Closed,
        };
        let mut items = alloc::vec![
            (Key::Start, Icon::Logo, String::from("Start"), State::Closed),
            (Key::TaskView, Icon::Logo, String::from("Task View"), State::Closed),
        ];
        let pinned = pinned();
        let mut pinned_icons = Vec::new();
        for (index, launcher) in pinned.iter().enumerate().filter(|(i, l)| in_dock(*i, &l.launch)) {
            let windows: Vec<usize> = (0..self.windows.len()).filter(|&w| self.windows[w].icon == launcher.icon).collect();
            items.push((Key::Pinned(index), launcher.icon, launcher.name.clone(), state_of(&windows)));
            pinned_icons.push(launcher.icon);
        }
        let mut others: Vec<usize> = (0..self.windows.len()).filter(|&w| !pinned_icons.contains(&self.windows[w].icon)).collect();
        others.sort_by_key(|&w| self.windows[w].id);
        for w in others {
            let window = &self.windows[w];
            items.push((Key::Window(window.id), window.icon, window.title.clone(), state_of(&[w])));
        }
        items
    }

    /// Lays out the dock with each icon at `size(key)`: the glass pane, and
    /// where each icon is.
    fn dock_layout_with(&self, size: impl Fn(Key) -> i32) -> (Rect, Vec<Slot>) {
        let items = self.dock_items();
        let sizes: Vec<i32> = items.iter().map(|item| size(item.0)).collect();
        let dividers = 1 + items.iter().any(|item| matches!(item.0, Key::Window(_))) as i32;
        let gaps = DOCK_GAP * (items.len() as i32 - 1).max(0) + dividers * 2 * DIVIDER;
        let width = sizes.iter().sum::<i32>() + gaps + 2 * DOCK_PAD;
        let plate = ((self.width - width) / 2, self.height - DOCK_MARGIN - DOCK_HEIGHT, width, DOCK_HEIGHT);
        let bottom = plate.1 + DOCK_PAD + DOCK_ICON;
        let mut x = plate.0 + DOCK_PAD;
        let mut slots = Vec::with_capacity(items.len());
        for (i, ((key, icon, label, state), size)) in items.into_iter().zip(sizes).enumerate() {
            if i > 0 && (i == 2 || matches!(key, Key::Window(_)) && !matches!(slots.last(), Some(Slot { key: Key::Window(_), .. }))) {
                x += 2 * DIVIDER;
            }
            let hop = self.dock.motion(key).map_or(0, |m| m.hop.get());
            slots.push(Slot { key, rect: (x, bottom - size + hop, size, size), icon, label, state });
            x += size + DOCK_GAP;
        }
        (plate, slots)
    }

    fn dock_layout(&self) -> (Rect, Vec<Slot>) {
        self.dock_layout_with(|key| self.dock.motion(key).map_or(DOCK_ICON, |m| m.size.get().max(0)))
    }

    /// The glass pane, where it is now.
    pub(super) fn dock_plate(&self) -> Rect {
        self.dock_layout().0
    }

    /// Everything drawing the dock touches: the pane and its shadow, icons
    /// swollen or hopping above it, and names shown over them.
    pub(super) fn dock_reach(&self) -> Rect {
        let (x, y, w, h) = self.dock_plate();
        let above = DOCK_SWELL + 30 + 44;
        (x - 40, y - above, w + 80, h + above + 40)
    }

    /// Where window `index`'s icon is in the dock, for it to fly into.
    pub(super) fn dock_icon_for(&self, index: usize) -> Option<Rect> {
        let window = &self.windows[index];
        let pinned = pinned();
        self.dock_layout().1.into_iter().find_map(|slot| match slot.key {
            Key::Pinned(i) if pinned[i].icon == window.icon => Some(slot.rect),
            Key::Window(id) if id == window.id => Some(slot.rect),
            _ => None,
        })
    }

    /// Makes the icon for `launch`, if it's in the dock, hop.
    pub(super) fn dock_hop(&mut self, launch: &Launch) {
        let Some(index) = pinned().iter().position(|l| l.launch == *launch) else { return };
        if let Some(motion) = self.dock.motions.iter_mut().find(|m| m.key == Key::Pinned(index)) {
            motion.hop.kick(-460);
        }
    }

    /// Keeps up with the windows and the pointer, and moves the icons on a
    /// step. Returns what to draw again.
    pub(super) fn animate_dock(&mut self) -> Option<Rect> {
        let before = self.dock_reach();
        let items = self.dock_items();
        // Icons for new windows grow in from nothing.
        let mut old = core::mem::take(&mut self.dock.motions);
        let states: Vec<State> = items.iter().map(|item| item.3).collect();
        let changed = old.len() != items.len() || old.iter().zip(&items).any(|(m, item)| m.key != item.0) || states != self.dock.states;
        self.dock.states = states;
        for (key, ..) in &items {
            let motion = match old.iter().position(|m| m.key == *key) {
                Some(found) => old.swap_remove(found),
                None => {
                    let start = if matches!(key, Key::Window(_)) { 0 } else { DOCK_ICON };
                    Motion { key: *key, size: Spring::new(start, anim::SNAPPY), hop: Spring::new(0, anim::BOUNCY) }
                }
            };
            self.dock.motions.push(motion);
        }
        // Icons near the pointer swell, measured from where they'd be at
        // rest so they don't run away from it.
        let (cx, cy) = self.cursor;
        let (rest, rest_slots) = self.dock_layout_with(|_| DOCK_ICON);
        let near = !self.start.open
            && self.lock.is_none()
            && self.dragging.is_none()
            && cy >= rest.1 - DOCK_SWELL
            && (rest.0 - 40..rest.0 + rest.2 + 40).contains(&cx);
        for (motion, slot) in self.dock.motions.iter_mut().zip(&rest_slots) {
            let distance = (cx - (slot.rect.0 + slot.rect.2 / 2)).abs();
            let swell = if near && distance < REACH { DOCK_SWELL * (1024 + super::cos(180 * distance / REACH)) / 2048 } else { 0 };
            // Even sizes only, so there are fewer sizes of each icon to draw.
            motion.size.set((DOCK_ICON + swell) & !1);
        }
        let mut moved = false;
        for motion in &mut self.dock.motions {
            moved |= motion.size.step();
            moved |= motion.hop.step();
        }
        (moved || changed).then(|| union(before, self.dock_reach()))
    }

    /// What's in the dock under (x, y), if anything.
    pub(super) fn dock_slot_at(&self, x: i32, y: i32) -> Option<Key> {
        let index = self.dock_hover_key(x, y)?.checked_sub(2001)?;
        self.dock_layout().1.get(index as usize).map(|slot| slot.key)
    }

    /// The menu for an icon in the dock: the app's windows, then what can
    /// be done with it.
    pub(super) fn dock_menu(&self, key: Key) -> Vec<super::MenuItem> {
        use super::popup::{Action, Item};
        let item = |label: String, action: Option<Action>| Item { label, action, divider: false };
        let mut items = Vec::new();
        let (name, launch, windows): (String, Option<Launch>, Vec<usize>) = match key {
            Key::Start => {
                items.push(item(String::from("Files"), Some(Action::Launch(Launch::App(Kind::Files)))));
                items.push(item(String::from("Terminal"), Some(Action::Launch(Launch::App(Kind::Terminal)))));
                items.push(item(String::from("Settings"), Some(Action::Launch(Launch::Window("settings")))));
                return items;
            }
            Key::TaskView => return items,
            Key::Pinned(index) => {
                let launcher = &pinned()[index];
                let windows = self.windows.iter().filter(|w| w.icon == launcher.icon).map(|w| w.id).collect();
                (launcher.name.clone(), Some(launcher.launch.clone()), windows)
            }
            Key::Window(id) => {
                let title = self.windows.iter().find(|w| w.id == id).map_or(String::new(), |w| w.title.clone());
                (title, None, alloc::vec![id])
            }
        };
        let mut heading = item(name, None);
        heading.divider = true;
        items.push(heading);
        for &id in windows.iter().take(6) {
            if let Some(window) = self.windows.iter().find(|w| w.id == id) {
                items.push(item(UI.ellipsize(&window.title, 260), Some(Action::Focus(id))));
            }
        }
        if !windows.is_empty()
            && let Some(last) = items.last_mut()
        {
            last.divider = true;
        }
        if let Some(launch) = launch {
            let single = launch == Launch::App(Kind::Terminal);
            if windows.is_empty() || !single {
                items.push(item(String::from(if windows.is_empty() { "Open" } else { "New window" }), Some(Action::Launch(launch))));
            }
        }
        if let Some(&front) = windows.last() {
            items.push(item(String::from("Minimize"), Some(Action::Minimize(front))));
            items.push(item(String::from(if windows.len() > 1 { "Close the front one" } else { "Close" }), Some(Action::Close(front))));
        }
        items
    }
    /// The dock's icons are 2001 on. Anywhere on the dock counts as the
    /// nearest icon, so its name doesn't blink off in the gaps between
    /// them.
    pub(super) fn dock_hover_key(&self, x: i32, y: i32) -> Option<u64> {
        let (plate, slots) = self.dock_layout();
        if let Some(i) = slots.iter().position(|s| inside(s.rect, x, y)) {
            return Some(2001 + i as u64);
        }
        if !inside(plate, x, y) {
            return None;
        }
        let distance = |s: &Slot| (x - (s.rect.0 + s.rect.2 / 2)).abs();
        let nearest = (0..slots.len()).min_by_key(|&i| distance(&slots[i]))?;
        Some(2001 + nearest as u64)
    }

    /// A click on the dock. Returns whether it was on it.
    pub(super) fn dock_click(&mut self, x: i32, y: i32) -> bool {
        let Some(key) = self.dock_hover_key(x, y) else { return false };
        let Some(slot) = key.checked_sub(2001).and_then(|i| self.dock_layout().1.into_iter().nth(i as usize)) else { return true };
        match slot.key {
            Key::Start => self.open_start(!self.start.open),
            Key::TaskView => self.toggle_overview(),
            Key::Pinned(index) => {
                let launcher = &pinned()[index];
                let windows: Vec<usize> = (0..self.windows.len()).filter(|&w| self.windows[w].icon == launcher.icon).collect();
                match (windows.last(), self.focused()) {
                    (None, _) => {
                        let launch = launcher.launch.clone();
                        self.launch(&launch);
                    }
                    (Some(_), Some(front)) if windows.contains(&front) => self.minimize(front),
                    (Some(&last), _) => self.unminimize(last),
                }
            }
            Key::Window(id) => {
                if let Some(index) = self.windows.iter().position(|w| w.id == id) {
                    self.window_clicked(index);
                }
            }
        }
        true
    }

    pub(super) fn draw_dock(&mut self) {
        let p = palette();
        let (plate @ (x, y, w, h), slots) = self.dock_layout();
        let hovered = self.hover.checked_sub(2001).map(|i| i as usize);
        let (start_open, quiet) = (self.start.open, self.dragging.is_some() || self.start.open || self.popup_open() || self.overview_open());
        let frame = &mut self.frame;
        frame.drop_shadow((x, y + 10, w, h), RADIUS, 30, if p.dark { 130 } else { 70 }, (x, y, w, h - RADIUS));
        frame.frost(plate, RADIUS, p.glass, p.glass_amount);
        if p.dark {
            frame.round_outline(x - 1, y - 1, w + 2, h + 2, RADIUS + 1, BLACK, 110);
        } else {
            frame.round_outline(x - 1, y - 1, w + 2, h + 2, RADIUS + 1, BLACK, 26);
        }
        frame.round_outline(x, y, w, h, RADIUS, p.rim, p.rim_amount);

        let divider = |frame: &mut crate::gui::surface::Surface, at: i32| {
            frame.blend_rect(at, y + 14, 1, h - 28, p.text, 60);
        };
        for (i, slot) in slots.iter().enumerate() {
            let (sx, sy, size, _) = slot.rect;
            if i == 2 || (matches!(slot.key, Key::Window(_)) && !matches!(slots[i - 1].key, Key::Window(_))) {
                divider(frame, sx - DIVIDER - DOCK_GAP / 2);
            }
            if slot.key == Key::Start && start_open {
                frame.round_rect(sx - 3, sy - 3, size + 6, size + 6, 12, p.hover, if p.dark { 40 } else { 26 }, corners::ALL);
            }
            if slot.key == Key::TaskView {
                // Four panes in a glass tile.
                let overview = self.overview.as_ref().is_some();
                frame.round_rect(sx + size / 12, sy + size / 12, size * 10 / 12, size * 10 / 12, size / 4, p.hover, if overview { 60 } else if p.dark { 22 } else { 30 }, corners::ALL);
                icons::symbol(frame, crate::gui::icons::Symbol::Grid, sx + size * 3 / 10, sy + size * 3 / 10, size * 2 / 5, p.text);
            } else if slot.key == Key::Start && icons::painted(Icon::Start) {
                icons::draw(frame, Icon::Start, sx, sy, size);
            } else if slot.key == Key::Start {
                // The mark sits in a glass tile of its own.
                frame.round_rect(sx + size / 12, sy + size / 12, size * 10 / 12, size * 10 / 12, size / 4, p.hover, if p.dark { 22 } else { 30 }, corners::ALL);
                icons::draw(frame, slot.icon, sx + size / 5, sy + size / 5, size * 3 / 5);
            } else {
                icons::draw(frame, slot.icon, sx, sy, size);
            }
            // Open apps: a dot, or a longer pill for the one in front.
            let dot_y = y + h - 6;
            let (dot_w, color) = match slot.state {
                State::Closed => continue,
                State::Front => (16, p.accent),
                State::Open => (6, p.text_secondary),
                State::Minimized => (6, p.text_tertiary),
            };
            frame.fill_round_rect(sx + (size - dot_w) / 2, dot_y, dot_w, 4, 2, color);
        }

        // The name of the app pointed at, above it.
        if let Some(slot) = hovered.and_then(|i| slots.get(i)).filter(|_| !quiet) {
            let (sx, sy, size, _) = slot.rect;
            let label = UI.ellipsize(&slot.label, 240);
            let (tw, th) = (UI.width(&label) as i32 + 22, 26);
            let tip = (sx + (size - tw) / 2, sy - th - 10, tw, th);
            let (bubble, text) = if p.dark { (Color(38, 38, 44), p.text) } else { (Color(250, 250, 252), p.text) };
            frame.drop_shadow((tip.0, tip.1 + 3, tip.2, tip.3), 8, 10, if p.dark { 110 } else { 50 }, grow(tip, 0));
            frame.round_rect(tip.0, tip.1, tip.2, tip.3, 8, bubble, 240, corners::ALL);
            frame.round_outline(tip.0, tip.1, tip.2, tip.3, 8, if p.dark { BLACK } else { p.stroke_strong }, 120);
            frame.draw_text(tip.0 + 11, UI.centered_top(tip.1, th), &label, UI, text, None);
        }
    }
}
