//! The Dynamic Island: a black pill at the top in the middle, between the
//! capsules, showing the time, that grows on a spring into whatever it has
//! to say:
//! - pointed at (or clicked), a glance at the time, the date, the battery
//!   (or, on a PC without one, Focus), the volume and the open windows;
//! - while something happens, a notice: an app opening (with a spinner
//!   until its window appears), a drive plugged in, the volume changing;
//! - while the computer restarts or shuts down, what it's waiting for, with
//!   buttons to cancel or go ahead anyway;
//! - and the launcher (see `start`), which it grows into and draws itself.

use alloc::format;
use alloc::string::String;

use super::{CAPSULE_HEIGHT, CAPSULE_TOP, Desktop, Power, Rect, grow, inside, union, volume_symbol};
use crate::gui::anim::{self, Spring};
use crate::gui::icons::{self, Icon, Symbol};
use crate::gui::surface::{BLACK, CAPTION, Color, Surface, TITLE, UI, WHITE, corners, shape};
use crate::{interrupts, mouse};

/// Its size at rest, and how far down from the top of the screen it is:
/// level with the capsules either side.
const IDLE: (i32, i32) = (120, CAPSULE_HEIGHT);
const TOP: i32 = CAPSULE_TOP;
const GLANCE: (i32, i32) = (420, 136);
const NOTICE_HEIGHT: i32 = 38;
const POWER_HEIGHT: i32 = 48;
/// How long the pointer rests on it before it opens, in milliseconds.
const HOVER_DELAY: u64 = 140;
/// Grey text on the island, which is black in light mode too.
const DIM: Color = Color(164, 164, 176);

/// The picture at the start of a notice.
#[derive(Clone, Copy)]
pub enum Badge {
    App(Icon),
    Symbol(Symbol),
}

pub struct Notice {
    pub badge: Badge,
    pub text: String,
    pub detail: String,
    /// A level to show as a bar (0 to 100), for the volume.
    meter: Option<u8>,
    /// Waiting for this app's window to open: a spinner turns until it does.
    waiting_for: Option<Icon>,
}

impl Notice {
    pub fn new(badge: Badge, text: String, detail: String) -> Notice {
        Notice { badge, text, detail, meter: None, waiting_for: None }
    }

    /// An app is opening.
    pub fn opening(icon: Icon, text: String) -> Notice {
        Notice { badge: Badge::App(icon), text, detail: String::new(), meter: None, waiting_for: Some(icon) }
    }

    pub fn with_meter(mut self, level: u8) -> Notice {
        self.meter = Some(level.min(100));
        self
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Mode {
    Idle,
    Glance,
    Notice,
    Power,
}

pub struct Island {
    width: Spring,
    height: Spring,
    notice: Option<Notice>,
    /// When the notice goes, in timer ticks.
    until: u64,
    /// When the pointer came to rest on it.
    hover_since: Option<u64>,
    /// Showing the glance until then, after a click on the menu bar.
    glance_until: u64,
    /// What it showed last frame.
    shown: Mode,
    /// The spinner's step last drawn.
    spin: u64,
    /// The volume changed here: when to save it (in timer ticks), once
    /// it's stopped changing.
    volume_save: Option<u64>,
    /// The volume before it was muted here, to go back to.
    unmuted: Option<u8>,
}

impl Island {
    pub fn new() -> Island {
        Island {
            width: Spring::new(IDLE.0, anim::BOUNCY),
            height: Spring::new(IDLE.1, anim::BOUNCY),
            notice: None,
            until: 0,
            hover_since: None,
            glance_until: 0,
            shown: Mode::Idle,
            spin: 0,
            volume_save: None,
            unmuted: None,
        }
    }

    /// A window opened: if the island was saying that app was opening,
    /// it's done.
    pub fn window_opened(&mut self, icon: Icon) {
        if self.notice.as_ref().is_some_and(|n| n.waiting_for == Some(icon)) {
            self.until = 0;
        }
    }

    /// Opens the glance for a few seconds.
    pub fn show_glance(&mut self) {
        self.glance_until = interrupts::ticks() + 4 * interrupts::TIMER_HZ;
    }
}

/// Where the restart or shutdown notice's parts are.
struct PowerLayout {
    text: String,
    text_x: i32,
    cancel: Rect,
    now: Rect,
    now_label: &'static str,
}

impl Desktop {
    /// Shows `notice` for `ms` milliseconds (or until its app opens).
    /// News (not "opening" or the volume, which answer what you just did)
    /// is kept for the notification center; with Do Not Disturb on, that's
    /// all that happens to it.
    pub(super) fn notify(&mut self, notice: Notice, ms: u64) {
        let news = notice.waiting_for.is_none() && notice.meter.is_none();
        if news {
            self.past.insert(0, super::popup::Past { badge: notice.badge, text: notice.text.clone(), detail: notice.detail.clone(), time: self.clock.clone() });
            self.past.truncate(30);
            if self.do_not_disturb {
                return;
            }
        }
        self.island.notice = Some(notice);
        self.island.until = interrupts::ticks() + ms * interrupts::TIMER_HZ / 1000;
    }

    fn island_mode(&self) -> Mode {
        let now = interrupts::ticks();
        if self.powering.is_some() {
            return Mode::Power;
        }
        let hovered = self.island.hover_since.is_some_and(|since| now >= since + HOVER_DELAY * interrupts::TIMER_HZ / 1000);
        if (hovered || now < self.island.glance_until) && !self.start.open {
            return Mode::Glance;
        }
        if self.island.notice.is_some() && now < self.island.until {
            return Mode::Notice;
        }
        Mode::Idle
    }

    /// The size the island grows to for `mode`.
    fn island_size(&self, mode: Mode) -> (i32, i32) {
        match mode {
            Mode::Idle => IDLE,
            Mode::Glance => GLANCE,
            Mode::Notice => {
                let Some(notice) = &self.island.notice else { return IDLE };
                let mut width = 14 + 20 + 10 + UI.width(&notice.text) as i32 + 18;
                if !notice.detail.is_empty() {
                    width += 8 + UI.width(&notice.detail) as i32;
                }
                if notice.meter.is_some() {
                    width += 14 + 84;
                }
                if notice.waiting_for.is_some() {
                    width += 12 + 18;
                }
                (width.max(200), NOTICE_HEIGHT)
            }
            Mode::Power => {
                let layout = self.island_power_layout((0, TOP, 0, POWER_HEIGHT));
                (layout.now.0 + layout.now.2 + 9, POWER_HEIGHT)
            }
        }
    }

    /// Where the island is at rest.
    pub(super) fn island_idle_rect(&self) -> Rect {
        ((self.width - IDLE.0) / 2, TOP, IDLE.0, IDLE.1)
    }

    /// Where the island is now.
    pub(super) fn island_rect(&self) -> Rect {
        let (w, h) = (self.island.width.get().max(24), self.island.height.get().max(16));
        ((self.width - w) / 2, TOP, w, h)
    }

    /// Everything drawing the island touches, now and where it's heading:
    /// with its shadow once it has grown, 30 px round it and 40 below (see
    /// `draw_island`), which must be drawn again as it shrinks, or what it
    /// leaves behind stays on the wallpaper.
    pub(super) fn island_reach(&self) -> Rect {
        let (tw, th) = (self.island.width.target(), self.island.height.target());
        let (x, y, w, h) = union(self.island_rect(), ((self.width - tw) / 2, TOP, tw, th));
        (x - 30, y - 30, w + 60, h + 70)
    }

    /// Follows the pointer and the news, and moves the island on a step.
    /// Returns what to draw again.
    pub(super) fn animate_island(&mut self) -> Option<Rect> {
        let now = interrupts::ticks();
        // (Dragging the volume slider keeps it open, wherever the pointer goes.)
        let dragging_volume = matches!(self.dragging, Some(super::Drag::Volume));
        let over = dragging_volume
            || self.lock.is_none() && self.dragging.is_none() && inside(self.island_rect(), self.cursor.0, self.cursor.1);
        match (over, self.island.hover_since) {
            (true, None) => self.island.hover_since = Some(now),
            (false, Some(_)) => self.island.hover_since = None,
            _ => {}
        }
        if self.island.notice.is_some() && now >= self.island.until {
            self.island.notice = None;
        }
        let before = self.island_reach();
        let mode = self.island_mode();
        let (width, height) = self.island_size(mode);
        self.island.width.set(width);
        self.island.height.set(height);
        let moved = self.island.width.step() | self.island.height.step();
        let changed = mode != self.island.shown;
        self.island.shown = mode;
        // The spinner turns about twelve times a second.
        let spinning = mode == Mode::Notice && self.island.notice.as_ref().is_some_and(|n| n.waiting_for.is_some());
        let spin = now * 12 / interrupts::TIMER_HZ;
        let turned = spinning && spin != self.island.spin;
        self.island.spin = spin;
        (moved || changed || turned).then(|| union(before, self.island_reach()))
    }

    pub(super) fn island_hover_key(&self, x: i32, y: i32) -> Option<u64> {
        let rect = self.island_rect();
        if !inside(rect, x, y) {
            return None;
        }
        if self.island.shown == Mode::Power {
            let layout = self.island_power_layout(rect);
            if inside(layout.cancel, x, y) {
                return Some(901);
            }
            if inside(layout.now, x, y) {
                return Some(902);
            }
        }
        Some(900)
    }

    /// A click on the island. Returns whether it was on it.
    pub(super) fn island_click(&mut self, x: i32, y: i32) -> bool {
        let rect = self.island_rect();
        if !inside(rect, x, y) {
            return false;
        }
        if self.island.shown == Mode::Power {
            let layout = self.island_power_layout(rect);
            if inside(layout.cancel, x, y) {
                self.powering = None;
                self.damage(self.island_reach());
            } else if inside(layout.now, x, y)
                && let Some((power, _)) = self.powering
            {
                self.power_now(power);
            }
        }
        // A click on the resting island opens its glance for a while.
        if matches!(self.island.shown, Mode::Idle | Mode::Notice) {
            self.island.show_glance();
        }
        if self.island.shown == Mode::Glance {
            let (speaker, slider) = self.island_volume_parts(rect);
            if inside(speaker, x, y) {
                // The speaker mutes, and unmutes back to where it was.
                let volume = if self.settings.volume > 0 {
                    self.island.unmuted = Some(self.settings.volume);
                    0
                } else {
                    self.island.unmuted.take().unwrap_or(50).max(5)
                };
                self.set_volume(volume, false);
            } else if inside(grow(slider, 10), x, y) {
                self.dragging = Some(super::Drag::Volume);
                self.volume_drag(x);
            } else if self.battery.is_none() && inside(self.island_first_row(rect), x, y) {
                self.do_not_disturb = !self.do_not_disturb;
                self.damage(self.island_reach());
            }
        }
        true
    }

    /// The glance's first row: the battery, its level and how long it
    /// lasts (or that it's charging), on a PC with one; else Focus, which a
    /// click turns on and off.
    fn glance_first_row(&self) -> (Symbol, &'static str, String, Color) {
        let Some(battery) = self.battery else {
            let (value, tint) = if self.do_not_disturb { ("On · notices wait", Color(94, 92, 230)) } else { ("Off", DIM) };
            return (Symbol::Bell, "Focus", String::from(value), tint);
        };
        let percent = battery.percent;
        let time = battery.minutes.filter(|&m| m > 0 && m < 24 * 60).map(super::duration);
        // The longest that fits beside the symbol (the row has no label).
        let room = (GLANCE.0 - 214 - 36 - 20) as usize;
        // How fast it drains, on battery, when the firmware says.
        let watts = battery.milliwatts.filter(|&mw| mw > 0 && !battery.plugged_in).map(|mw| format!("{}.{} W", mw / 1000, mw % 1000 / 100));
        let choices: [Option<String>; 4] = match (battery.charging, battery.plugged_in, time) {
            (true, _, Some(time)) => [Some(format!("{percent}% · full in {time}")), Some(format!("{percent}% · charging")), None, None],
            (true, _, None) => [Some(format!("{percent}% · charging")), None, None, None],
            (false, true, _) => [Some(format!("{percent}% · plugged in")), None, None, None],
            (false, false, Some(time)) => [
                watts.as_ref().map(|w| format!("{percent}% · {time} left · {w}")),
                watts.as_ref().map(|w| format!("{percent}% · {time} · {w}")),
                Some(format!("{percent}% · {time} left")),
                Some(format!("{percent}% · {time}")),
            ],
            (false, false, None) => [watts.as_ref().map(|w| format!("{percent}% · {w}")), None, None, None],
        };
        let value = choices.into_iter().flatten().find(|text| UI.width(text) <= room).unwrap_or_else(|| format!("{percent}%"));
        let tint = match () {
            _ if battery.charging || battery.plugged_in => Color(52, 199, 89),
            _ if percent <= 10 => Color(255, 69, 58),
            _ if percent <= 20 => Color(255, 159, 10),
            _ => Color(52, 199, 89),
        };
        (Symbol::Battery { percent, charging: battery.charging }, "", value, tint)
    }

    /// In the glance: the first row (Focus, which a click turns on and off,
    /// when there's no battery).
    fn island_first_row(&self, (x, y, _, _): Rect) -> Rect {
        (x + 214, y + 20 + 2, GLANCE.0 - 214 - 20, 26)
    }

    /// In the glance: the speaker (which mutes) and the volume slider.
    fn island_volume_parts(&self, (x, y, _, _): Rect) -> (Rect, Rect) {
        let (column, row_y) = (x + 214, y + 20 + 2 + 32);
        ((column, row_y, 26, 26), (column + 40, row_y + 9, 116, 8))
    }

    /// Sets the volume from where the pointer is along the slider.
    pub(super) fn volume_drag(&mut self, x: i32) {
        let (_, (sx, _, sw, _)) = self.island_volume_parts(self.island_rect());
        let volume = ((x - sx) * 100 / sw.max(1)).clamp(0, 100) as u8;
        self.set_volume(volume, false);
    }

    /// Changes the volume at once (and saves it a moment later, once it's
    /// stopped changing). With `notify`, the island says so.
    pub(super) fn set_volume(&mut self, volume: u8, notify: bool) {
        let volume = volume.min(100);
        if volume == self.settings.volume {
            return;
        }
        self.settings.volume = volume;
        crate::audio::set_volume(volume);
        self.island.volume_save = Some(interrupts::ticks() + interrupts::TIMER_HZ * 3 / 4);
        if notify {
            let notice = Notice::new(Badge::Symbol(volume_symbol(volume)), String::from("Volume"), format!("{volume}%"));
            self.notify(notice.with_meter(volume), 1600);
        }
        self.damage(self.island_reach());
        self.damage(self.bar_reach());
    }

    /// The volume keys: 5% a press, and mute (which unmutes back to where
    /// it was). The island shows the level, even when it doesn't change.
    pub(super) fn volume_key(&mut self, key: u8) {
        let volume = self.settings.volume;
        let new = match key {
            crate::keyboard::MUTE if volume > 0 => {
                self.island.unmuted = Some(volume);
                0
            }
            crate::keyboard::MUTE => self.island.unmuted.take().unwrap_or(50).max(5),
            crate::keyboard::VOLUME_UP => volume.saturating_add(5).min(100),
            _ => volume.saturating_sub(5),
        };
        if new == volume {
            let notice = Notice::new(Badge::Symbol(volume_symbol(volume)), String::from("Volume"), format!("{volume}%"));
            self.notify(notice.with_meter(volume), 1600);
        } else {
            self.set_volume(new, true);
        }
    }

    /// The brightness keys: a tenth at a time (never quite off), shown in
    /// the island.
    pub(super) fn brightness_key(&mut self, up: bool) {
        let Some(level) = crate::backlight::level() else { return };
        let step = (level + 5) / 10 * 10;
        let new = if up { step.saturating_add(10).min(100) } else { step.saturating_sub(10) };
        crate::backlight::set(new);
        let level = crate::backlight::level().unwrap_or(new);
        let notice = Notice::new(Badge::Symbol(Symbol::Sun), String::from("Display"), format!("{level}%"));
        self.notify(notice.with_meter(level), 1600);
        if self.popup.as_ref().is_some_and(|p| matches!(p.kind, super::popup::Kind2::Control)) {
            self.damage(self.popup_reach());
        }
    }

    /// The mouse wheel over the island or the menu bar's speaker turns the
    /// volume up or down. Returns whether it did.
    pub(super) fn wheel_volume(&mut self, x: i32, y: i32, wheel: i32) -> bool {
        if !inside(self.island_rect(), x, y) && !inside(self.bar_volume_rect(), x, y) {
            return false;
        }
        // 5% a notch of a mouse's wheel (which scrolls three rows).
        let volume = (self.settings.volume as i32 - wheel * 5 / mouse::NOTCH_ROWS).clamp(0, 100) as u8;
        // The glance shows the slider moving; otherwise, say so.
        let notify = self.island.shown != Mode::Glance;
        self.set_volume(volume, notify);
        true
    }

    /// Saves a volume changed here, once it's stopped changing.
    pub(super) fn save_volume(&mut self) {
        if self.island.volume_save.is_some_and(|at| interrupts::ticks() >= at) && !matches!(self.dragging, Some(super::Drag::Volume)) {
            self.island.volume_save = None;
            let _ = crate::gui::settings::change(&format!("volume={}", self.settings.volume));
        }
    }

    /// Lays out the restart or shutdown notice in an island at `rect`.
    fn island_power_layout(&self, (x, y, _, h): Rect) -> PowerLayout {
        let (power, apps) = match self.powering {
            Some((power, _)) => (power, self.windows.len()),
            None => (Power::ShutDown, 0),
        };
        let text = match apps {
            0 => format!("{}…", power.progress()),
            1 => format!("{} · waiting for 1 app", power.progress()),
            apps => format!("{} · waiting for {apps} apps", power.progress()),
        };
        let now_label = match power {
            Power::Restart => "Restart now",
            Power::ShutDown => "Shut down now",
        };
        let text_x = x + 20;
        let (button_h, button_y) = (30, y + (h - 30) / 2);
        let cancel_x = text_x + UI.width(&text) as i32 + 16;
        let cancel = (cancel_x, button_y, UI.width("Cancel") as i32 + 28, button_h);
        let now = (cancel.0 + cancel.2 + 8, button_y, UI.width(now_label) as i32 + 28, button_h);
        PowerLayout { text, text_x, cancel, now, now_label }
    }

    pub(super) fn draw_island(&mut self) {
        // Grown into the launcher, which draws it.
        if self.start.visible() {
            return;
        }
        let rect @ (x, y, w, h) = self.island_rect();
        let radius = (h / 2).min(30);
        let mode = self.island.shown;
        let (target_w, target_h) = self.island_size(mode);
        // The more it has grown, the more it floats.
        let lift = ((h - IDLE.1).clamp(0, 60) * 2) as u32;
        let frame = &mut self.frame;
        if lift > 0 {
            frame.drop_shadow((x, y + 10, w, h), radius, 30, (lift.min(120)) as u8, (x, y, w, h - radius));
        }
        frame.round_rect(x, y, w, h, radius, BLACK, 255, corners::ALL);
        frame.round_outline(x, y, w, h, radius, WHITE, 26);

        // What it shows fades in as it reaches its size, and out as it
        // leaves it.
        let off = ((w - target_w).abs() * 1000 / target_w.max(1)).max((h - target_h).abs() * 1000 / target_h.max(1));
        let alpha = (255 - off * 255 / 140).clamp(0, 255) as u8;
        if alpha == 0 {
            return;
        }
        let clip = self.frame.clip_area();
        let inner = grow(rect, -2);
        let saved = (alpha < 255).then(|| self.frame.copy_part(inner));
        let (cl, ct, cw, ch) = clip;
        let (left, top) = (inner.0.max(cl), inner.1.max(ct));
        let (right, bottom) = ((inner.0 + inner.2).min(cl + cw), (inner.1 + inner.3).min(ct + ch));
        self.frame.set_clip(left, top, right - left, bottom - top);
        match mode {
            Mode::Idle => self.draw_island_idle(rect),
            Mode::Glance => self.draw_island_glance(rect),
            Mode::Notice => self.draw_island_notice(rect),
            Mode::Power => self.draw_island_power(rect),
        }
        self.frame.set_clip(cl, ct, cw, ch);
        if let Some(saved) = saved {
            self.frame.fade_toward(&saved, (inner.0, inner.1), 255 - alpha);
        }
    }

    /// At rest: the time.
    fn draw_island_idle(&mut self, (x, y, w, h): Rect) {
        let text = &self.clock;
        let tx = x + (w - UI.width(text) as i32) / 2;
        self.frame.draw_text(tx, UI.centered_top(y, h), text, UI, WHITE, None);
    }

    /// The time and date, and how the network, volume and windows are.
    fn draw_island_glance(&mut self, (x, y, _, _): Rect) {
        let (left, top) = (x + 24, y + 20);
        let frame = &mut self.frame;
        frame.draw_text(left, top, &self.clock, TITLE, WHITE, None);
        frame.draw_text(left, top + 42, &self.long_date, UI, DIM, None);
        let apps = self.windows.len();
        let who = if self.user.is_empty() { String::from(crate::OS_NAME) } else { format!("Signed in as {}", self.user) };
        frame.draw_text(left, top + 72, &who, CAPTION, DIM, None);

        let column = x + 214;
        let (_, slider) = self.island_volume_parts((x, y, 0, 0));
        let (first_symbol, first_label, first_value, first_tint) = self.glance_first_row();
        let volume = self.settings.volume;
        let rows: [(Symbol, &str, String); 3] = [
            (first_symbol, first_label, first_value),
            (volume_symbol(volume), "", format!("{volume}%")),
            (Symbol::Windows, "Apps", format!("{apps} open")),
        ];
        for (i, (symbol, label, value)) in rows.iter().enumerate() {
            let row_y = top + 2 + i as i32 * 32;
            let frame = &mut self.frame;
            frame.fill_round_rect(column, row_y, 26, 26, 13, Color(44, 44, 50));
            let tint = match i {
                0 => first_tint,
                1 => Color(255, 159, 10),
                2 => Color(10, 132, 255),
                _ => DIM,
            };
            icons::symbol(frame, *symbol, column + 6, row_y + 6, 14, tint);
            if i == 1 {
                // The volume: a slider to drag (or click), and its level.
                let (sx, sy, sw, sh) = slider;
                let filled = sw * volume.min(100) as i32 / 100;
                frame.fill_round_rect(sx, sy, sw, sh, sh / 2, Color(64, 64, 72));
                frame.fill_round_rect(sx, sy, filled.max(sh), sh, sh / 2, WHITE);
                let knob = (sx + filled) * shape::PX;
                frame.fill_circle(knob, (sy + sh / 2) * shape::PX, 9 * shape::PX, WHITE);
                frame.faint_circle(knob, (sy + sh / 2) * shape::PX, 9 * shape::PX, shape::PX, BLACK, 60);
                frame.draw_text(sx + sw + 16, UI.centered_top(row_y, 26), value, UI, WHITE, None);
                continue;
            }
            frame.draw_text(column + 36, CAPTION.centered_top(row_y, 26), label, CAPTION, DIM, None);
            let value_x = column + 36 + CAPTION.width(label) as i32 + 8;
            frame.draw_text(value_x, UI.centered_top(row_y, 26), value, UI, WHITE, None);
        }
    }

    /// Something happening: its badge and words, and a bar or a spinner.
    fn draw_island_notice(&mut self, (x, y, w, h): Rect) {
        let Some(notice) = &self.island.notice else { return };
        let frame = &mut self.frame;
        let badge_y = y + (h - 20) / 2;
        match notice.badge {
            Badge::App(icon) => icons::draw(frame, icon, x + 14, badge_y, 20),
            Badge::Symbol(symbol) => icons::symbol(frame, symbol, x + 15, badge_y + 1, 18, WHITE),
        }
        let mut end = frame.draw_text(x + 44, UI.centered_top(y, h), &notice.text, UI, WHITE, None);
        if !notice.detail.is_empty() {
            end = frame.draw_text(end + 8, UI.centered_top(y, h), &notice.detail, UI, DIM, None);
        }
        if let Some(level) = notice.meter {
            let bar_x = end + 14;
            frame.fill_round_rect(bar_x, y + h / 2 - 3, 84, 6, 3, Color(64, 64, 72));
            frame.fill_round_rect(bar_x, y + h / 2 - 3, (84 * level as i32 / 100).max(6), 6, 3, WHITE);
        }
        if notice.waiting_for.is_some() {
            spinner(frame, x + w - 26, y + h / 2, self.island.spin);
        }
    }

    /// Restarting or shutting down: what it's waiting for, Cancel, and a
    /// button to go ahead anyway.
    fn draw_island_power(&mut self, rect @ (_, y, _, h): Rect) {
        let layout = self.island_power_layout(rect);
        let cursor = self.cursor;
        let frame = &mut self.frame;
        frame.draw_text(layout.text_x, UI.centered_top(y, h), &layout.text, UI, WHITE, None);
        for (button, label, strong) in [(layout.cancel, "Cancel", false), (layout.now, layout.now_label, true)] {
            let (bx, by, bw, bh) = button;
            let hovered = inside(button, cursor.0, cursor.1);
            let fill = match (strong, hovered) {
                (true, true) => Color(255, 105, 97),
                (true, false) => Color(235, 72, 66),
                (false, true) => Color(74, 74, 82),
                (false, false) => Color(52, 52, 58),
            };
            frame.fill_round_rect(bx, by, bw, bh, bh / 2, fill);
            frame.draw_text(bx + 14, UI.centered_top(by, bh), label, UI, WHITE, None);
        }
    }
}

/// Eight dots round a circle at (cx, cy), the brightest going round.
fn spinner(frame: &mut Surface, cx: i32, cy: i32, step: u64) {
    for i in 0..8 {
        let angle = i * 45 - 90;
        let (dx, dy) = (super::cos(angle) * 7 / 1024, super::sin(angle) * 7 / 1024);
        let age = (step as i32 - i).rem_euclid(8);
        let color = WHITE.mix(BLACK, (age * 26).min(200) as u8);
        frame.fill_circle((cx + dx) * shape::PX, (cy + dy) * shape::PX, shape::PX * 9 / 8, color);
    }
}
