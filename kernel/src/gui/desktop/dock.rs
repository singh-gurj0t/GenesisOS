//! The shelf: a capsule of frosted glass floating at the bottom of the
//! screen, with the Genesis mark raised in its middle, which opens the
//! launcher. Apps that are resting sit to the left of the mark, and the ones
//! running to its right: opening an app slides its icon across, and closing
//! it slides it back. A bar under each running app shows it's open, a
//! longer one in the accent colour for the app in front. Icons swell
//! smoothly as the pointer passes over them, and pointing at one shows its
//! name.

use alloc::string::String;
use alloc::vec::Vec;

use super::{DOCK_GAP, DOCK_HEIGHT, DOCK_ICON, DOCK_MARGIN, DOCK_PAD, DOCK_SWELL, Desktop, Launch, Rect, grow, inside, overlap, pinned, union};
use crate::gui::anim::{self, Spring};
use crate::gui::apps::Kind;
use crate::gui::icons::{self, Icon};
use crate::gui::surface::{BLACK, Color, Surface, UI, WHITE, corners};
use crate::gui::theme::{Palette, palette};

/// The Genesis mark: a disc this wide, raised this far above the shelf's
/// middle, with this much room either side of it.
const MARK: i32 = 58;
const MARK_RAISE: i32 = 9;
const MARK_ROOM: i32 = 14;
/// The mark's picture on the disc.
const MARK_LOGO: i32 = 30;
/// How far from an icon's centre the pointer makes it swell.
const REACH: i32 = 150;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Key {
    /// The Genesis mark: the launcher.
    Start,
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
    /// Where its place on the shelf starts, in pixels across the screen.
    x: Spring,
    /// Its size in pixels (icons of new windows grow in).
    size: Spring,
    /// How far it has hopped up (negative) as its app starts, in pixels.
    hop: Spring,
}

pub struct Dock {
    motions: Vec<Motion>,
    /// Which apps were open, and which in front, when it was last drawn.
    states: Vec<State>,
    /// The glass under the icons as last drawn, to use again (see
    /// `Backing`).
    backing: Option<Backing>,
}

/// The shelf's glass (its shadow, the frosted pane, its edges, and the
/// mark's disc) as drawn last time, over `area`. Blurring is the costly
/// part of drawing the shelf, and the glass looks the same from frame to
/// frame while the pointer rests on it: so while only the wallpaper is
/// behind it, the pane and the mark haven't moved, and the wallpaper and
/// colours haven't changed, this is copied back instead.
struct Backing {
    plate: Rect,
    mark: Rect,
    scenery: u64,
    area: Rect,
    picture: Surface,
}

impl Dock {
    pub fn new() -> Dock {
        Dock { motions: Vec::new(), states: Vec::new(), backing: None }
    }

    fn motion(&self, key: Key) -> Option<&Motion> {
        self.motions.iter().find(|m| m.key == key)
    }
}

/// Something on the shelf, and where it's drawn.
struct Slot {
    key: Key,
    rect: Rect,
    icon: Icon,
    label: String,
    state: State,
}

/// The shelf's glass: the pane, with its soft shadow and edges, and the
/// mark's disc raised on it.
fn draw_glass(frame: &mut Surface, plate @ (x, y, w, h): Rect, mark @ (mx, my, size, _): Rect, p: &Palette) {
    let radius = h / 2;
    frame.drop_shadow((x, y + 10, w, h), radius, 30, if p.dark { 130 } else { 64 }, (x, y, w, h - radius));
    frame.frost(plate, radius, p.glass, p.glass_amount);
    frame.round_outline(x - 1, y - 1, w + 2, h + 2, radius + 1, BLACK, if p.dark { 110 } else { 26 });
    frame.round_outline(x, y, w, h, radius, p.rim, p.rim_amount);
    if size > 0 {
        let r = size / 2;
        frame.drop_shadow((mx, my + 6, size, size), r, 16, if p.dark { 130 } else { 56 }, (mx, my, size, size - r));
        frame.frost(mark, r, p.glass, p.glass_amount);
        frame.round_outline(mx - 1, my - 1, size + 2, size + 2, r + 1, BLACK, if p.dark { 120 } else { 30 });
        frame.round_outline(mx, my, size, size, r, p.rim, p.rim_amount);
    }
}

/// The pinned apps on the shelf: all but About, which is in the launcher.
fn on_shelf(launch: &Launch) -> bool {
    *launch != Launch::App(Kind::About)
}

/// How much room something takes across the shelf.
fn room(key: Key) -> i32 {
    if key == Key::Start { MARK + 2 * MARK_ROOM } else { DOCK_ICON }
}

impl Desktop {
    /// What's on the shelf, left to right: the resting apps, the mark, then
    /// the running apps (pinned ones first, in their order, then other
    /// windows, oldest first).
    fn dock_items(&self) -> Vec<(Key, Icon, String, State)> {
        let focused = self.focused();
        let state_of = |windows: &[usize]| match () {
            _ if windows.iter().any(|&w| Some(w) == focused) => State::Front,
            _ if windows.iter().any(|&w| !self.windows[w].minimized) => State::Open,
            _ if !windows.is_empty() => State::Minimized,
            _ => State::Closed,
        };
        let (mut resting, mut running) = (Vec::new(), Vec::new());
        let mut pinned_icons = Vec::new();
        for (index, launcher) in pinned().iter().enumerate().filter(|(_, l)| on_shelf(&l.launch)) {
            let windows: Vec<usize> = (0..self.windows.len()).filter(|&w| self.windows[w].icon == launcher.icon).collect();
            let state = state_of(&windows);
            let item = (Key::Pinned(index), launcher.icon, launcher.name.clone(), state);
            if state == State::Closed { resting.push(item) } else { running.push(item) }
            pinned_icons.push(launcher.icon);
        }
        let mut others: Vec<usize> = (0..self.windows.len()).filter(|&w| !pinned_icons.contains(&self.windows[w].icon)).collect();
        others.sort_by_key(|&w| self.windows[w].id);
        for w in others {
            let window = &self.windows[w];
            running.push((Key::Window(window.id), window.icon, window.title.clone(), state_of(&[w])));
        }
        resting.push((Key::Start, Icon::Logo, String::from("Apps"), State::Closed));
        resting.append(&mut running);
        resting
    }

    /// Where everything on the shelf goes once it has stopped moving, each
    /// icon `size(i)` big: the glass, centred, and where each thing's place
    /// starts.
    fn dock_rest(&self, items: &[(Key, Icon, String, State)], size: &dyn Fn(usize) -> i32) -> (Rect, Vec<i32>) {
        let keys: Vec<Key> = items.iter().map(|item| item.0).collect();
        // A gap between icons, but not beside the mark, which has room of
        // its own.
        let gap = |i: usize| if i > 0 && keys[i] != Key::Start && keys[i - 1] != Key::Start { DOCK_GAP } else { 0 };
        let room = |i: usize| if keys[i] == Key::Start { room(Key::Start) } else { size(i) };
        let inner: i32 = (0..keys.len()).map(|i| gap(i) + room(i)).sum();
        let width = inner + 2 * DOCK_PAD;
        let plate = ((self.width - width) / 2, self.height - DOCK_MARGIN - DOCK_HEIGHT, width, DOCK_HEIGHT);
        let mut x = plate.0 + DOCK_PAD;
        let mut places = Vec::with_capacity(keys.len());
        for i in 0..keys.len() {
            x += gap(i);
            places.push(x);
            x += room(i);
        }
        (plate, places)
    }

    /// The shelf as it is now, things part way to where they're going: the
    /// glass (which spans them), and where each is.
    fn dock_layout(&self) -> (Rect, Vec<Slot>) {
        let items = self.dock_items();
        let (rest, places) = self.dock_rest(&items, &|_| DOCK_ICON);
        let y = rest.1;
        let bottom = y + DOCK_PAD + DOCK_ICON;
        let (mut left, mut right) = (i32::MAX, i32::MIN);
        let mut slots = Vec::with_capacity(items.len());
        for ((key, icon, label, state), place) in items.into_iter().zip(places) {
            let motion = self.dock.motion(key);
            let x = motion.map_or(place, |m| m.x.get());
            let hop = motion.map_or(0, |m| m.hop.get());
            // Icons swell upward from the shelf's floor, and take up as
            // much room across as they're big.
            let size = motion.map_or(DOCK_ICON, |m| m.size.get().clamp(0, DOCK_ICON + DOCK_SWELL));
            left = left.min(x);
            right = right.max(x + if key == Key::Start { room(key) } else { size });
            let rect = if key == Key::Start {
                (x + MARK_ROOM, y + DOCK_HEIGHT / 2 - MARK_RAISE - MARK / 2 + hop, MARK, MARK)
            } else {
                (x, bottom - size + hop, size, size)
            };
            slots.push(Slot { key, rect, icon, label, state });
        }
        let plate = (left - DOCK_PAD, y, right - left + 2 * DOCK_PAD, DOCK_HEIGHT);
        (plate, slots)
    }

    /// The glass, where it is now.
    pub(super) fn dock_plate(&self) -> Rect {
        self.dock_layout().0
    }

    /// Everything drawing the shelf touches: the glass and its shadow, the
    /// raised mark, icons swollen above it, and names shown over them.
    pub(super) fn dock_reach(&self) -> Rect {
        let (x, y, w, h) = self.dock_plate();
        let above = DOCK_SWELL + 30 + 44;
        (x - 40, y - above, w + 80, h + above + 40)
    }

    /// Where window `index`'s icon is on the shelf, for it to fly into.
    pub(super) fn dock_icon_for(&self, index: usize) -> Option<Rect> {
        let window = &self.windows[index];
        let pinned = pinned();
        self.dock_layout().1.into_iter().find_map(|slot| match slot.key {
            Key::Pinned(i) if pinned[i].icon == window.icon => Some(slot.rect),
            Key::Window(id) if id == window.id => Some(slot.rect),
            _ => None,
        })
    }

    /// Makes the icon for `launch`, if it's on the shelf, hop.
    pub(super) fn dock_hop(&mut self, launch: &Launch) {
        let Some(index) = pinned().iter().position(|l| l.launch == *launch) else { return };
        if let Some(motion) = self.dock.motions.iter_mut().find(|m| m.key == Key::Pinned(index)) {
            motion.hop.kick(-460);
        }
    }

    /// Keeps up with the windows and the pointer, and moves things on a
    /// step. Returns what to draw again.
    pub(super) fn animate_dock(&mut self) -> Option<Rect> {
        let before = self.dock_reach();
        let items = self.dock_items();
        let states: Vec<State> = items.iter().map(|item| item.3).collect();
        let mut old = core::mem::take(&mut self.dock.motions);
        let changed = old.len() != items.len() || old.iter().zip(&items).any(|(m, item)| m.key != item.0) || states != self.dock.states;
        self.dock.states = states;
        // Icons near the pointer swell, measured from where they'd be at
        // rest so they don't run away from it; the shelf widens to fit.
        let (rest, rest_places) = self.dock_rest(&items, &|_| DOCK_ICON);
        let (cx, cy) = self.cursor;
        let quiet = self.dragging.is_some() || self.start.open || self.lock.is_some() || self.popup_open() || self.overview_open();
        let near = !quiet && cy >= rest.1 - DOCK_SWELL && (rest.0 - 40..rest.0 + rest.2 + 40).contains(&cx);
        let sizes: Vec<i32> = items
            .iter()
            .zip(&rest_places)
            .map(|((key, ..), &place)| {
                let distance = (cx - (place + DOCK_ICON / 2)).abs();
                let swell = if near && *key != Key::Start && distance < REACH { DOCK_SWELL * (1024 + super::cos(180 * distance / REACH)) / 2048 } else { 0 };
                // Even sizes only, so there are fewer sizes of each icon to draw.
                (DOCK_ICON + swell) & !1
            })
            .collect();
        let (_, places) = self.dock_rest(&items, &|i| sizes[i]);
        for (i, ((key, ..), place)) in items.iter().zip(places).enumerate() {
            let mut motion = match old.iter().position(|m| m.key == *key) {
                Some(found) => old.swap_remove(found),
                None => {
                    // Icons of new windows grow in where they go.
                    let size = if matches!(key, Key::Window(_)) { 0 } else { DOCK_ICON };
                    Motion { key: *key, x: Spring::new(place, anim::SNAPPY), size: Spring::new(size, anim::SNAPPY), hop: Spring::new(0, anim::BOUNCY) }
                }
            };
            motion.x.set(place);
            motion.size.set(sizes[i]);
            motion.hop.set(0);
            self.dock.motions.push(motion);
        }
        let mut moved = false;
        for motion in &mut self.dock.motions {
            moved |= motion.x.step();
            moved |= motion.size.step();
            moved |= motion.hop.step();
        }
        (moved || changed).then(|| union(before, self.dock_reach()))
    }

    /// What's on the shelf under (x, y), if anything.
    pub(super) fn dock_slot_at(&self, x: i32, y: i32) -> Option<Key> {
        let index = self.dock_hover_key(x, y)?.checked_sub(2001)?;
        self.dock_layout().1.get(index as usize).map(|slot| slot.key)
    }

    /// The menu for something on the shelf: the app's windows, then what
    /// can be done with it.
    pub(super) fn dock_menu(&self, key: Key) -> Vec<super::MenuItem> {
        use super::popup::{Action, Item};
        let item = |label: String, action: Option<Action>| Item { label, action, divider: false };
        let mut items = Vec::new();
        let (name, launch, windows): (String, Option<Launch>, Vec<usize>) = match key {
            Key::Start => {
                let mut task_view = item(String::from("Task View"), Some(Action::TaskView));
                task_view.divider = true;
                items.push(task_view);
                items.push(item(String::from("Files"), Some(Action::Launch(Launch::App(Kind::Files)))));
                items.push(item(String::from("Terminal"), Some(Action::Launch(Launch::App(Kind::Terminal)))));
                items.push(item(String::from("Settings"), Some(Action::Launch(Launch::Window("settings")))));
                return items;
            }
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

    /// The shelf's icons are 2001 on. Anywhere on the glass counts as the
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

    /// A click on the shelf. Returns whether it was on it.
    pub(super) fn dock_click(&mut self, x: i32, y: i32) -> bool {
        let Some(key) = self.dock_hover_key(x, y) else { return false };
        let Some(slot) = key.checked_sub(2001).and_then(|i| self.dock_layout().1.into_iter().nth(i as usize)) else { return true };
        match slot.key {
            Key::Start => self.open_start(!self.start.open),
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

    /// Whether nothing but the wallpaper is under `area`: no window (or
    /// its shadow), nothing moving or fading, no desktop icons.
    fn dock_clear_behind(&self, area: Rect) -> bool {
        self.fade.is_none()
            && self.overview.is_none()
            && self.ghosts.is_empty()
            && self.snap_preview.is_none()
            && !matches!(self.dragging, Some(super::Drag::Resize { .. }))
            && !overlap(self.shelf_reach(), area)
            && !self.windows.iter().any(|w| !w.minimized && overlap(w.reach(), area))
    }

    pub(super) fn draw_dock(&mut self) {
        let p = palette();
        let (plate @ (_, y, _, h), slots) = self.dock_layout();
        let hovered = self.hover.checked_sub(2001).map(|i| i as usize);
        let (start_open, quiet) = (self.start.open, self.dragging.is_some() || self.start.open || self.popup_open() || self.overview_open());
        let mark = slots.iter().position(|s| s.key == Key::Start).map(|i| (i, slots[i].rect));
        let mark_rect = mark.map_or((0, 0, 0, 0), |(_, rect)| rect);

        // The glass: copied from last time if it can be, else drawn (and
        // kept, if all of it was drawn and only the wallpaper is behind).
        let area = {
            let (ax, ay, aw, ah) = grow(plate, 40);
            let (left, top) = (ax.max(0), ay.max(0));
            (left, top, (ax + aw).min(self.width) - left, (ay + ah).min(self.height) - top)
        };
        let clear = self.dock_clear_behind(area);
        let scenery = self.scenery_changes;
        let same = |b: &Backing| b.plate == plate && b.mark == mark_rect && b.scenery == scenery;
        if clear && let Some(backing) = self.dock.backing.as_ref().filter(|b| same(b)) {
            self.frame.blit(&backing.picture, backing.area.0, backing.area.1);
        } else {
            draw_glass(&mut self.frame, plate, mark_rect, &p);
            let (cl, ct, cw, ch) = self.frame.clip_area();
            let whole = cl <= area.0 && ct <= area.1 && cl + cw >= area.0 + area.2 && ct + ch >= area.1 + area.3;
            if clear && whole {
                let picture = self.frame.copy_part(area);
                self.dock.backing = Some(Backing { plate, mark: mark_rect, scenery, area, picture });
            }
        }
        let frame = &mut self.frame;

        // The apps, over the glass (one sliding across passes under the
        // mark's picture).
        for slot in slots.iter() {
            let (sx, _, size, _) = slot.rect;
            if slot.key == Key::Start {
                continue;
            }
            if size > 0 {
                icons::draw(frame, slot.icon, slot.rect.0, slot.rect.1, size);
            }
            // Running apps: a bar under each, longer and in the accent
            // colour for the one in front.
            let (bar_w, color) = match slot.state {
                State::Closed => continue,
                State::Front => (18, p.accent),
                State::Open => (8, p.text_secondary),
                State::Minimized => (8, p.text_tertiary),
            };
            frame.fill_round_rect(sx + (size - bar_w) / 2, y + h - 7, bar_w, 3, 1, color);
        }

        // The mark, on its disc of glass (drawn with the shelf's), a shade
        // lighter, and lighter still under the pointer: a ring of the
        // accent colour round it while the launcher is open.
        if let Some((i, (mx, my, size, _))) = mark {
            let r = size / 2;
            let lit = hovered == Some(i) || start_open;
            let (sheen, amount) = if p.dark { (WHITE, if lit { 34 } else { 16 }) } else { (WHITE, if lit { 200 } else { 140 }) };
            frame.round_rect(mx + 1, my + 1, size - 2, size - 2, r - 1, sheen, amount, corners::ALL);
            if start_open {
                frame.round_outline(mx - 3, my - 3, size + 6, size + 6, r + 3, p.accent, 255);
                frame.round_outline(mx - 2, my - 2, size + 4, size + 4, r + 2, p.accent, 255);
            }
            icons::draw(frame, Icon::Logo, mx + (size - MARK_LOGO) / 2, my + (size - MARK_LOGO) / 2, MARK_LOGO);
        }

        // The name of what's pointed at, above it.
        if let Some(slot) = hovered.and_then(|i| slots.get(i)).filter(|_| !quiet) {
            let (sx, sy, size, _) = slot.rect;
            let label = UI.ellipsize(&slot.label, 240);
            let (tw, th) = (UI.width(&label) as i32 + 22, 26);
            let tip = (sx + (size - tw) / 2, sy - th - 10, tw, th);
            let (bubble, text) = if p.dark { (Color(38, 38, 44), p.text) } else { (Color(250, 250, 252), p.text) };
            frame.drop_shadow((tip.0, tip.1 + 3, tip.2, tip.3), 8, 10, if p.dark { 110 } else { 50 }, grow(tip, 0));
            frame.round_rect(tip.0, tip.1, tip.2, tip.3, th / 2, bubble, 240, corners::ALL);
            frame.round_outline(tip.0, tip.1, tip.2, tip.3, th / 2, if p.dark { BLACK } else { p.stroke_strong }, 120);
            frame.draw_text(tip.0 + 11, UI.centered_top(tip.1, th), &label, UI, text, None);
        }
    }
}
