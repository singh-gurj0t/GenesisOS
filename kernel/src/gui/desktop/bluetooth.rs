//! The Bluetooth panel (Control Center's Bluetooth tile): on or off, your
//! devices, the keyboards and mice around, and pairing one, which shows the
//! number to type on it or to compare. Pairing needs you to look at it, so
//! it ends if the panel's closed halfway.

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use genesis_bluetooth::Address;
use genesis_bluetooth::devices::{Found, Kind, Transport};
use genesis_bluetooth::host::{Pairing, Step};

use super::popup::{PAD, WIFI_HEADER as HEADER, WIFI_ROW as ROW, WIFI_ROWS as ROWS, WIFI_SECTION as SECTION, button_fill, card, knob, on_circle};
use super::{Rect, inside};
use crate::bluetooth::{self, Paired, Request, State, View};
use crate::gui::icons::{self, Symbol};
use crate::gui::surface::{BLACK, BODY_STRONG, CAPTION, Color, Font, Surface, TITLE, UI, WHITE, corners, shape};
use crate::gui::theme::palette;
use crate::interrupts;

/// The panel at its tallest (for redrawing as it changes size).
pub(super) const TALLEST: i32 = HEADER + 220 + 2 * SECTION + 2 * ROWS as i32 * (ROW + 2) + 100;

/// Hover keys: the switch, Find, a card's buttons; the rows are from
/// `ROW_KEYS` on.
const SWITCH: usize = 1;
const FIND: usize = 2;
const ROW_KEYS: usize = 3;
const MAIN: usize = 50;
const SECOND: usize = 51;
const FORGET: usize = 52;
const CLOSE: usize = 53;

pub(super) struct BluetoothPanel {
    /// One of your devices, opened (to forget it).
    opened: Option<(Address, Transport)>,
    /// A device picked here is being paired.
    pairing: bool,
    /// It's looked for devices since it was opened, or turned on.
    pub looked: bool,
    /// What the card asked last, and since when (in ticks).
    asked: Option<(Step, u64)>,
}

/// A line of the panel's lists.
enum Row {
    Yours(Paired),
    Around(Found),
}

/// The card for the device being paired: what it says, and its buttons.
struct Card {
    rect: Rect,
    title: String,
    kind: Kind,
    says: &'static str,
    /// Small print under the title.
    lines: Vec<String>,
    /// The number, and how many of its digits have been typed.
    number: Option<(u32, u8)>,
    main: Option<(&'static str, Rect)>,
    second: (&'static str, Rect),
}

struct Layout {
    toggle: Rect,
    find: Option<Rect>,
    sections: Vec<(i32, &'static str)>,
    rows: Vec<(Rect, Row)>,
    /// The buttons of the device of yours that's opened: Forget and Close.
    buttons: Option<(Rect, Rect)>,
    card: Option<Card>,
    /// Text where there's nothing to list, and small print under it.
    note: Option<(i32, &'static str)>,
    hint: Option<(i32, String)>,
    bottom: i32,
}

/// The Control Center tile's second line, and whether it's lit.
pub(super) fn summary() -> (String, bool) {
    let view = bluetooth::view();
    let mut connected = view.paired.iter().filter(|device| device.connected);
    let text = match (&view.state, connected.next(), connected.count()) {
        (State::Off, ..) => String::from("Off"),
        (State::Failed(_), ..) => String::from("Stopped"),
        (State::Starting, ..) => String::from("Turning on…"),
        (State::Stopping, ..) => String::from("Turning off…"),
        (State::On, None, _) => String::from("On"),
        (State::On, Some(device), 0) => device.name.clone(),
        (State::On, Some(_), more) => format!("{} connected", more + 1),
    };
    (text, matches!(view.state, State::Starting | State::On))
}

/// `text` in lines no wider than `width`, two at most.
fn wrapped(font: Font, text: &str, width: usize) -> Vec<String> {
    let mut lines: Vec<String> = Vec::new();
    for word in text.split_whitespace() {
        let last = lines.len() == 2;
        match lines.last_mut() {
            Some(line) if last || font.width(line) + font.width(" ") + font.width(word) <= width => {
                line.push(' ');
                line.push_str(word);
            }
            _ => lines.push(String::from(word)),
        }
    }
    lines.iter().map(|line| font.ellipsize(line, width)).collect()
}

/// What it's drawn as.
fn symbol(kind: Kind) -> Symbol {
    match kind {
        Kind::Keyboard | Kind::KeyboardAndMouse => Symbol::Keyboard,
        Kind::Mouse => Symbol::Mouse,
        _ => Symbol::Bluetooth,
    }
}

impl BluetoothPanel {
    pub fn new() -> BluetoothPanel {
        BluetoothPanel { opened: None, pairing: false, looked: false, asked: None }
    }

    /// Looks for devices once it's open and Bluetooth is on.
    pub fn look(&mut self) {
        let view = bluetooth::view();
        let step = view.pairing.as_ref().map(|pairing| pairing.step.clone());
        if self.asked.as_ref().map(|(step, _)| step) != step.as_ref() {
            self.asked = step.map(|step| (step, interrupts::ticks()));
        }
        if view.state != State::On {
            self.looked = false;
        } else if !self.looked && !view.pairing.is_some_and(|pairing| !pairing.step.over()) {
            self.looked = true;
            bluetooth::request(Request::Find);
        }
    }

    pub fn height(&self, at: Rect) -> i32 {
        self.layout(&bluetooth::view(), at).bottom - at.1
    }

    fn card(pairing: &Pairing, (x, y, w, _): Rect) -> Option<Card> {
        let (says, number, main, second) = match &pairing.step {
            Step::Connecting => ("Connecting…", None, None, "Cancel"),
            Step::Type { number, typed } => ("Type this number on it, then Enter", Some((*number, *typed)), None, "Cancel"),
            Step::Compare { number } => ("Does it show the same number?", Some((*number, 0)), Some("Yes, pair"), "No"),
            Step::Unchecked => ("It can't be checked", None, Some("Pair anyway"), "Cancel"),
            Step::Finishing => ("Finishing…", None, None, "Cancel"),
            Step::Failed(_) => ("Couldn't pair", None, Some("Try again"), "Close"),
            // (It's with your devices.)
            Step::Done => return None,
        };
        let text = match &pairing.step {
            Step::Unchecked => "It has no way to show or take a number, so it may not be the one you think, and it could type anything.",
            Step::Failed(why) => why,
            _ => "",
        };
        let mut lines = wrapped(CAPTION, text, (w - 12 - 24) as usize);
        // (It's part of a sentence in the log.)
        if let Some(first) = lines.first_mut()
            && let Some(letter) = first.chars().next()
        {
            first.replace_range(..letter.len_utf8(), &format!("{}", letter.to_uppercase()));
        }
        let middle = if number.is_some() { 48 } else { 0 } + if lines.is_empty() { 0 } else { lines.len() as i32 * 18 + 4 };
        let rect @ (rx, ry, rw, rh) = (x + 6, y, w - 12, ROW + 6 + middle + 50);
        let main_rect = (rx + rw - 12 - 100, ry + rh - 12 - 30, 100, 30);
        // (On its own, the second one is where the first would be.)
        let second_rect = if main.is_some() { (main_rect.0 - 8 - 84, main_rect.1, 84, 30) } else { (rx + rw - 12 - 84, main_rect.1, 84, 30) };
        Some(Card {
            rect,
            title: bluetooth::title(pairing),
            kind: pairing.kind,
            says,
            lines,
            number,
            main: main.map(|label| (label, main_rect)),
            second: (second, second_rect),
        })
    }

    fn layout(&self, view: &View, (x, y, w, _): Rect) -> Layout {
        let toggle = (x + w - PAD - 40, y + PAD + 1, 40, 22);
        let mut layout = Layout { toggle, find: None, sections: Vec::new(), rows: Vec::new(), buttons: None, card: None, note: None, hint: None, bottom: 0 };
        let mut top = y + HEADER;
        let small = |text: &str| CAPTION.ellipsize(text, (w - 2 * PAD - 4) as usize);
        if view.state != State::On {
            let (note, hint) = match &view.state {
                State::Off => ("Bluetooth is off", String::from("For keyboards and mice. Nobody can find this PC.")),
                State::Failed(why) => ("Bluetooth stopped", why.clone()),
                State::Stopping => ("Turning off…", String::from("Once it has finished starting")),
                _ => ("Turning on…", String::from("The first time, this takes up to half a minute")),
            };
            layout.note = Some((top, note));
            layout.hint = Some((top + 28, small(&hint)));
            layout.bottom = top + 58;
            return layout;
        }
        if let Some(card) = view.pairing.as_ref().and_then(|pairing| BluetoothPanel::card(pairing, (x, top, w, 0))) {
            top += card.rect.3 + 10;
            layout.card = Some(card);
        }
        if !view.paired.is_empty() {
            layout.sections.push((top, "Your devices"));
            top += SECTION;
            for device in view.paired.iter().take(ROWS) {
                let opened = self.opened == Some((device.address, device.transport));
                let row @ (rx, ry, rw, rh) = (x + 6, top, w - 12, if opened { ROW + 50 } else { ROW });
                if opened {
                    let main = (rx + rw - 12 - 100, ry + rh - 12 - 30, 100, 30);
                    layout.buttons = Some((main, (main.0 - 8 - 84, main.1, 84, 30)));
                }
                layout.rows.push((row, Row::Yours(device.clone())));
                top += rh + 2;
            }
            top += 6;
        }
        layout.sections.push((top, "Around you"));
        layout.find = Some((x + w - PAD - 52, top, 52, 22));
        top += SECTION;
        // The ones Genesis can use (without the one the card's about); the
        // rest are only counted.
        let in_card = |found: &Found| layout.card.is_some() && view.pairing.as_ref().is_some_and(|p| (p.address, p.transport) == (found.address, found.transport));
        let (usable, others): (Vec<&Found>, Vec<&Found>) = view.around.iter().filter(|found| !in_card(found)).partition(|found| found.kind.is_input());
        if usable.is_empty() {
            layout.note = Some((top, if view.finding { "Looking for keyboards and mice…" } else { "No keyboards or mice found" }));
            top += 32;
        }
        for found in usable.into_iter().take(ROWS) {
            layout.rows.push(((x + 6, top, w - 12, ROW), Row::Around(found.clone())));
            top += ROW + 2;
        }
        let hint = match others.len() {
            _ if view.finding => String::new(),
            0 => String::from("Not here? Hold its Bluetooth button to pair it"),
            1 => String::from("And 1 device Genesis can't use yet"),
            count => format!("And {count} devices Genesis can't use yet"),
        };
        if !hint.is_empty() {
            layout.hint = Some((top + 4, small(&hint)));
            top += 24;
        }
        layout.bottom = top + 10;
        layout
    }

    /// What's at (x, y), as a hover key (0 for nothing).
    pub fn part_at(&self, rect: Rect, x: i32, y: i32) -> usize {
        self.part(&self.layout(&bluetooth::view(), rect), x, y)
    }

    fn part(&self, layout: &Layout, x: i32, y: i32) -> usize {
        let at = |rect: Rect| inside(rect, x, y);
        let card = layout.card.as_ref();
        if at(layout.toggle) {
            SWITCH
        } else if layout.find.is_some_and(at) {
            FIND
        } else if card.and_then(|card| card.main).is_some_and(|(_, rect)| at(rect)) {
            MAIN
        } else if card.is_some_and(|card| at(card.second.1)) {
            SECOND
        } else if layout.buttons.is_some_and(|(forget, _)| at(forget)) {
            FORGET
        } else if layout.buttons.is_some_and(|(_, close)| at(close)) {
            CLOSE
        } else {
            layout.rows.iter().position(|(rect, _)| at(*rect)).map_or(0, |i| i + ROW_KEYS)
        }
    }

    pub fn click(&mut self, rect: Rect, x: i32, y: i32) {
        let view = bluetooth::view();
        let layout = self.layout(&view, rect);
        let part = self.part(&layout, x, y);
        match part {
            SWITCH => {
                // (Remembered: on, it comes on at sign-in; off, it doesn't.)
                if matches!(view.state, State::Starting | State::On) {
                    bluetooth::turn_off();
                    let _ = crate::gui::settings::change("bluetooth=off");
                } else {
                    bluetooth::turn_on();
                    let _ = crate::gui::settings::change("bluetooth=on");
                }
                (self.opened, self.pairing, self.looked) = (None, false, false);
            }
            FIND => bluetooth::request(Request::Find),
            MAIN | SECOND => {
                let Some(pairing) = &view.pairing else { return };
                // (Not a click that was meant for what was there before: a
                // device picked with a double click, say.)
                let settled = self.asked.as_ref().is_some_and(|(step, since)| *step == pairing.step && interrupts::ticks() >= since + interrupts::TIMER_HZ / 2);
                if part == MAIN && !settled {
                    return;
                }
                match (&pairing.step, part) {
                    (Step::Compare { .. } | Step::Unchecked, _) => bluetooth::request(Request::Confirm(part == MAIN)),
                    (Step::Failed(_), MAIN) => self.pair(pairing.address, pairing.transport),
                    _ => bluetooth::request(Request::StopPairing),
                }
            }
            FORGET => {
                if let Some((address, transport)) = self.opened.take() {
                    bluetooth::request(Request::Forget(address, transport));
                }
            }
            CLOSE => self.opened = None,
            0 => {}
            _ => {
                let Some((_, row)) = layout.rows.get(part - ROW_KEYS) else { return };
                match row {
                    Row::Yours(device) => self.opened = Some((device.address, device.transport)),
                    // (One at a time.)
                    Row::Around(found) => {
                        if !view.pairing.as_ref().is_some_and(|pairing| !pairing.step.over()) {
                            self.opened = None;
                            self.pair(found.address, found.transport);
                        }
                    }
                }
            }
        }
    }

    fn pair(&mut self, address: Address, transport: Transport) {
        self.pairing = true;
        bluetooth::request(Request::StopPairing);
        bluetooth::request(Request::Pair(address, transport));
    }

    pub fn draw(&self, frame: &mut Surface, rect @ (x, y, w, _): Rect, hover: u64) {
        let p = palette();
        let view = bluetooth::view();
        let layout = self.layout(&view, rect);
        let hovered = |part: usize| hover == 4000 + part as u64;
        // The header: its name, and the switch.
        frame.draw_text(x + PAD + 2, UI.centered_top(layout.toggle.1, layout.toggle.3), "Bluetooth", BODY_STRONG, p.text, None);
        let on = matches!(view.state, State::Starting | State::On);
        let (sx, sy, sw, sh) = layout.toggle;
        let track = if on { p.accent } else if p.dark { Color(76, 76, 84) } else { Color(212, 212, 218) };
        frame.fill_round_rect(sx, sy, sw, sh, sh / 2, track);
        let (kx, ky) = (if on { sx + sw - sh / 2 } else { sx + sh / 2 }, sy + sh / 2);
        frame.fill_circle(kx * shape::PX, (ky + 1) * shape::PX, (sh / 2 - 2) * shape::PX, BLACK.mix(track, 180));
        frame.fill_circle(kx * shape::PX, ky * shape::PX, (sh / 2 - 2) * shape::PX, knob());
        frame.round_rect(x + PAD, y + HEADER - 10, w - 2 * PAD, 1, 0, p.text, 34, corners::ALL);

        for &(top, label) in &layout.sections {
            frame.draw_text(x + PAD + 2, top + 2, label, CAPTION, p.text_secondary, None);
        }
        if let Some((bx, by, bw, bh)) = layout.find {
            if hovered(FIND) {
                button_fill(frame, (bx, by, bw, bh), bh / 2, true);
            }
            let label = if view.finding { "…" } else { "Find" };
            frame.draw_text(bx + (bw - CAPTION.width(label) as i32) / 2, CAPTION.centered_top(by, bh), label, CAPTION, p.accent, None);
        }
        if let Some((top, note)) = layout.note {
            frame.draw_text(x + PAD + 2, top + 4, note, UI, p.text_tertiary, None);
        }
        if let Some((top, hint)) = &layout.hint {
            frame.draw_text(x + PAD + 2, *top, hint, CAPTION, p.text_tertiary, None);
        }

        let badge = |frame: &mut Surface, (rx, ry): (i32, i32), kind: Kind, lit: bool| {
            let (cx, cy) = (rx + 8 + 13, ry + ROW / 2);
            let (on_fill, on_ink) = on_circle(&p);
            let fill = if lit { on_fill } else if p.dark { Color(70, 70, 78) } else { Color(224, 224, 230) };
            frame.fill_circle(cx * shape::PX, cy * shape::PX, 13 * shape::PX, fill);
            icons::symbol(frame, symbol(kind), cx - 8, cy - 8, 16, if lit { on_ink } else { p.text });
        };
        let main_button = |frame: &mut Surface, (bx, by, bw, bh): Rect, label: &str, hovered: bool| {
            let fill = if hovered { p.accent.mix(p.text, 40) } else { p.accent };
            frame.round_rect(bx, by, bw, bh, 8, fill, 255, corners::ALL);
            frame.draw_text(bx + (bw - UI.width(label) as i32) / 2, UI.centered_top(by, bh), label, UI, WHITE, None);
        };
        let plain_button = |frame: &mut Surface, (bx, by, bw, bh): Rect, label: &str, hovered: bool| {
            button_fill(frame, (bx, by, bw, bh), 8, hovered);
            frame.draw_text(bx + (bw - UI.width(label) as i32) / 2, UI.centered_top(by, bh), label, UI, p.text, None);
        };

        // The device being paired.
        if let Some(being) = &layout.card {
            let (rx, ry, rw, _) = being.rect;
            card(frame, being.rect, false);
            badge(frame, (rx, ry + 2), being.kind, false);
            let room = (rw - 44 - 14) as usize;
            frame.draw_text(rx + 44, ry + 8, &BODY_STRONG.ellipsize(&being.title, room), BODY_STRONG, p.text, None);
            let failed = being.says == "Couldn't pair";
            frame.draw_text(rx + 44, ry + 26, being.says, CAPTION, if failed { p.close_red } else { p.text_secondary }, None);
            let mut top = ry + ROW + 10;
            if let Some((number, typed)) = being.number {
                // In two groups of three; the digits typed so far are in
                // the accent colour.
                let digits = format!("{:03} {:03}", number / 1000 % 1000, number % 1000);
                let mut at = rx + (rw - TITLE.width(&digits) as i32) / 2;
                let mut done = 0;
                for digit in digits.chars() {
                    let color = if digit != ' ' && done < typed { p.accent } else { p.text };
                    done += (digit != ' ') as u8;
                    let mut text = [0; 4];
                    at = frame.draw_text(at, TITLE.centered_top(top, 40), digit.encode_utf8(&mut text), TITLE, color, None);
                }
                top += 48;
            }
            for line in &being.lines {
                frame.draw_text(rx + 14, top, line, CAPTION, p.text_secondary, None);
                top += 18;
            }
            if let Some((label, rect)) = being.main {
                main_button(frame, rect, label, hovered(MAIN));
            }
            plain_button(frame, being.second.1, being.second.0, hovered(SECOND));
        }

        for (i, (row @ (rx, ry, rw, _), what)) in layout.rows.iter().enumerate() {
            let (kind, title, lit, right) = match what {
                Row::Yours(device) => (device.kind, device.name.clone(), device.connected, if device.connected { "Connected" } else { "" }),
                Row::Around(found) => (found.kind, found.title(), false, ""),
            };
            let opened = matches!(what, Row::Yours(device) if self.opened == Some((device.address, device.transport)));
            if opened {
                card(frame, *row, false);
            } else if hovered(i + ROW_KEYS) {
                button_fill(frame, *row, 10, false);
            }
            badge(frame, (*rx, *ry), kind, lit);
            if opened {
                frame.draw_text(rx + 44, ry + 7, &BODY_STRONG.ellipsize(&title, (rw - 58) as usize), BODY_STRONG, p.text, None);
                let detail = if lit { "Connected" } else { "Comes back by itself when it's on" };
                frame.draw_text(rx + 44, ry + 25, detail, CAPTION, p.text_secondary, None);
            } else {
                let font = if lit { BODY_STRONG } else { UI };
                let width = CAPTION.width(right) as i32;
                frame.draw_text(rx + 44, font.centered_top(*ry, ROW), &font.ellipsize(&title, (rw - 44 - 24 - width) as usize), font, p.text, None);
                frame.draw_text(rx + rw - 14 - width, CAPTION.centered_top(*ry, ROW), right, CAPTION, p.text_secondary, None);
            }
        }
        if let Some((forget, close)) = layout.buttons {
            main_button(frame, forget, "Forget", hovered(FORGET));
            plain_button(frame, close, "Close", hovered(CLOSE));
        }
    }
}

impl Drop for BluetoothPanel {
    fn drop(&mut self) {
        // A pairing that's halfway ends; how the last one went is put away.
        if self.pairing {
            bluetooth::request(Request::StopPairing);
        }
    }
}
