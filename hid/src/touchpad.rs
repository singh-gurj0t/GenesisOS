//! Touchpads.
//!
//! A laptop touchpad can report two ways. In "mouse mode", which it starts
//! in, it acts like a mouse: movement and buttons, with whatever taps and
//! scrolling its own firmware does. A Windows "precision touchpad" can be
//! switched (with the Input Mode feature report) to report every finger's
//! position instead, and leave the gestures to the computer, which is what
//! [`Gestures`] does: one finger moves the pointer, two scroll, a quick tap
//! clicks (two fingers for a right click), and pressing the pad down clicks
//! (on the right with two fingers, or in the bottom right corner).

use alloc::vec::Vec;

use crate::report::*;

/// What the pointer should do: move, scroll (positive is down, as for a
/// PS/2 wheel), and which buttons are held (bit 0 left, 1 right, 2 middle).
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct Event {
    pub dx: i32,
    pub dy: i32,
    pub wheel: i32,
    pub buttons: u8,
}

pub const LEFT: u8 = 1;
pub const RIGHT: u8 = 2;
pub const MIDDLE: u8 = 4;

/// A touchpad (or any HID mouse) in mouse mode.
pub struct Mouse {
    pub report_id: u8,
    x: Field,
    y: Field,
    wheel: Option<Field>,
    /// Each button's bit in [`Event::buttons`], and its field.
    buttons: Vec<(u8, Field)>,
}

impl Mouse {
    pub fn find(descriptor: &Descriptor) -> Option<Mouse> {
        let x = descriptor.find(Kind::Input, MOUSE, X)?.clone();
        let y = descriptor.find(Kind::Input, MOUSE, Y)?.clone();
        let same_report = |f: &&Field| f.report_id == x.report_id;
        let wheel = descriptor.find(Kind::Input, MOUSE, WHEEL).filter(same_report).cloned();
        let buttons = (0..3u8)
            .filter_map(|i| descriptor.find(Kind::Input, MOUSE, BUTTON << 16 | (i as u32 + 1)).filter(same_report).map(|f| (1 << i, f.clone())))
            .collect();
        Some(Mouse { report_id: x.report_id, x, y, wheel, buttons })
    }

    pub fn decode(&self, report: &[u8]) -> Event {
        let buttons = self.buttons.iter().filter(|(_, f)| f.read(report).unwrap_or(0) != 0).fold(0, |all, (bit, _)| all | bit);
        // HID wheels count up for scrolling away from you.
        let wheel = self.wheel.as_ref().and_then(|f| f.read(report)).unwrap_or(0);
        Event { dx: self.x.read(report).unwrap_or(0), dy: self.y.read(report).unwrap_or(0), wheel: -wheel, buttons }
    }
}

/// The Input Mode feature report, which switches a precision touchpad
/// from mouse mode to reporting fingers.
pub struct InputMode {
    pub report_id: u8,
    field: Field,
    length: usize,
}

impl InputMode {
    /// The value that asks for fingers.
    pub const FINGERS: i32 = 3;

    pub fn find(descriptor: &Descriptor) -> Option<InputMode> {
        let field = descriptor.find(Kind::Feature, DEVICE_CONFIGURATION, INPUT_MODE)?.clone();
        let length = descriptor.length(Kind::Feature, field.report_id);
        Some(InputMode { report_id: field.report_id, field, length })
    }

    /// The report (without its ID byte) that sets the mode to `mode`.
    pub fn report(&self, mode: i32) -> Vec<u8> {
        let mut report = alloc::vec![0; self.length];
        self.field.write(&mut report, mode);
        report
    }
}

/// One finger on the pad.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Contact {
    pub id: u32,
    /// Where, in micrometres from the top left corner.
    pub x: i32,
    pub y: i32,
    /// Still touching (it's reported once more as it lifts).
    pub touching: bool,
    /// Whether the pad thinks it's a finger, not a palm.
    pub confident: bool,
}

struct FingerFields {
    tip: Field,
    confidence: Option<Field>,
    id: Option<Field>,
    x: Field,
    y: Field,
}

/// A precision touchpad's finger reports.
pub struct Precision {
    pub report_id: u8,
    fingers: Vec<FingerFields>,
    contact_count: Option<Field>,
    button: Option<Field>,
    /// The pad's size in micrometres (guessed if it doesn't say).
    pub width: i32,
    pub height: i32,
}

impl Precision {
    pub fn find(descriptor: &Descriptor) -> Option<Precision> {
        let input = |f: &&Field| f.kind == Kind::Input && f.application == TOUCH_PAD && !f.constant();
        // Each finger is a logical collection with a tip switch in it.
        let mut fingers = Vec::new();
        for tip in descriptor.fields.iter().filter(input).filter(|f| f.usage == TIP_SWITCH && f.logical != 0) {
            let part = |usage| descriptor.fields.iter().filter(input).find(|f| f.logical == tip.logical && f.usage == usage).cloned();
            if let (Some(x), Some(y)) = (part(X), part(Y)) {
                fingers.push(FingerFields { tip: tip.clone(), confidence: part(CONFIDENCE), id: part(CONTACT_ID), x, y });
            }
        }
        let report_id = fingers.first()?.x.report_id;
        fingers.retain(|f| f.x.report_id == report_id);
        let in_report = |usage| descriptor.fields.iter().filter(input).find(|f| f.usage == usage && f.report_id == report_id).cloned();
        let (x, y) = (&fingers[0].x, &fingers[0].y);
        let plausible = |um: i64| (20_000..=300_000).contains(&um);
        let span = |f: &Field| (f.logical_max as i64 - f.logical_min as i64).max(1);
        let width = x.length_um().filter(|&um| plausible(um)).unwrap_or(100_000);
        let height = y.length_um().filter(|&um| plausible(um)).unwrap_or(width * span(y) / span(x));
        Some(Precision {
            report_id,
            contact_count: in_report(CONTACT_COUNT),
            button: in_report(BUTTON << 16 | 1),
            fingers,
            width: width as i32,
            height: height.clamp(10_000, 300_000) as i32,
        })
    }

    /// How many fingers one report can carry.
    pub fn slots(&self) -> usize {
        self.fingers.len()
    }

    /// Decodes a report (after its ID byte): the contacts in it, how many
    /// contacts the frame has (0 in the later reports of a frame spread
    /// over several), and whether the pad is pressed down.
    pub fn decode(&self, report: &[u8]) -> (Vec<Contact>, usize, bool) {
        let count = match &self.contact_count {
            Some(field) => field.read(report).unwrap_or(0).max(0) as usize,
            None => self.fingers.len(),
        };
        let to_um = |field: &Field, length: i32, value: i32| {
            let span = (field.logical_max as i64 - field.logical_min as i64).max(1);
            ((value as i64 - field.logical_min as i64).clamp(0, span) * length as i64 / span) as i32
        };
        let contacts = self
            .fingers
            .iter()
            .enumerate()
            .take(if count == 0 { self.fingers.len() } else { count.min(self.fingers.len()) })
            .map(|(slot, finger)| Contact {
                id: finger.id.as_ref().and_then(|f| f.read(report)).map_or(slot as u32, |id| id as u32),
                x: to_um(&finger.x, self.width, finger.x.read(report).unwrap_or(0)),
                y: to_um(&finger.y, self.height, finger.y.read(report).unwrap_or(0)),
                touching: finger.tip.read(report).unwrap_or(0) != 0,
                confident: finger.confidence.as_ref().is_none_or(|f| f.read(report).unwrap_or(1) != 0),
            })
            .collect();
        let button = self.button.as_ref().and_then(|f| f.read(report)).unwrap_or(0) != 0;
        (contacts, count, button)
    }
}

/// Every finger at one moment, and whether the pad is pressed down.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct Frame {
    pub contacts: Vec<Contact>,
    pub button: bool,
}

/// Puts frames together: with more fingers down than a report has slots
/// for, a pad sends the rest in more reports.
#[derive(Default)]
pub struct Frames {
    pending: Frame,
    expected: usize,
}

impl Frames {
    pub fn add(&mut self, contacts: Vec<Contact>, count: usize, button: bool) -> Option<Frame> {
        let continuing = count == 0 && self.pending.contacts.len() < self.expected;
        if !continuing {
            self.pending = Frame { contacts: Vec::new(), button };
            self.expected = count;
        }
        let room = self.expected.saturating_sub(self.pending.contacts.len());
        self.pending.contacts.extend(contacts.into_iter().take(room));
        (self.pending.contacts.len() >= self.expected).then(|| core::mem::take(&mut self.pending))
    }
}

/// A tap is shorter than this, in milliseconds...
const TAP_TIME: u64 = 200;
/// ...and no finger moves further than this, in micrometres.
const TAP_DISTANCE: i32 = 2_500;
/// Two fingers moving this far scroll one row.
const SCROLL_STEP: i32 = 1_300;
/// After a flick, scrolling carries on, slowing: by about 63% every this
/// many milliseconds...
const COAST_MS: i64 = 325;
/// ...until it's slower than this, in micrometres a second; and a flick
/// slower than that doesn't carry on at all.
const COAST_SLOWEST: i64 = 20_000;
/// Scrolling speed is averaged over about this many milliseconds...
const VELOCITY_MS: i64 = 30;
/// ...and only carries on if the fingers were still moving this recently
/// when they lifted.
const COAST_IF_MOVED_MS: u64 = 50;

/// From fingers landing to the last one lifting.
struct Touch {
    start: u64,
    /// The most fingers down at once.
    most: usize,
    /// Where each finger started.
    starts: Vec<(u32, i32, i32)>,
    /// The furthest any finger has moved from its start.
    moved: i32,
    pressed: bool,
    scrolled: bool,
}

/// Turns frames from a precision touchpad into pointer events.
pub struct Gestures {
    width: i32,
    height: i32,
    /// The fingers touching in the last frame: id, x, y.
    last: Vec<(u32, i32, i32)>,
    touch: Option<Touch>,
    /// The button pressing the pad holds down.
    held: u8,
    /// Movement and scrolling not yet big enough for a whole pixel or step.
    remainder: (i64, i64),
    scroll: i32,
    /// How fast two fingers are scrolling, in micrometres a second
    /// (smoothed), and when the last frame came.
    velocity: i64,
    last_frame: u64,
    last_moved: u64,
    /// Scrolling carrying on after the fingers lifted: its speed, and
    /// when it last moved.
    coasting: Option<(i64, u64)>,
}

impl Gestures {
    /// For a pad `width` by `height` micrometres.
    pub fn new(width: i32, height: i32) -> Gestures {
        Gestures { width, height, last: Vec::new(), touch: None, held: 0, remainder: (0, 0), scroll: 0, velocity: 0, last_frame: 0, last_moved: 0, coasting: None }
    }

    /// What the pointer should do after `frame`, which came at `now`
    /// milliseconds.
    pub fn frame(&mut self, frame: &Frame, now: u64) -> Vec<Event> {
        let touching: Vec<(u32, i32, i32)> = frame.contacts.iter().filter(|c| c.touching && c.confident).map(|c| (c.id, c.x, c.y)).collect();
        let mut events = Vec::new();
        // A finger landing stops scrolling that's carrying on.
        if !touching.is_empty() {
            self.coasting = None;
        }
        let elapsed = now.saturating_sub(self.last_frame).max(1) as i64;
        self.last_frame = now;

        // Pressing the pad clicks: on the right with two fingers on it or
        // in the bottom right corner. It stays that button until let go.
        let held = match (frame.button, self.held) {
            (false, _) => 0,
            (true, 0) if touching.len() >= 2 || touching.iter().any(|&(_, x, y)| x > self.width * 3 / 5 && y > self.height * 4 / 5) => RIGHT,
            (true, 0) => LEFT,
            (true, held) => held,
        };
        if held != self.held {
            events.push(Event { buttons: held, ..Event::default() });
        }

        if !touching.is_empty() {
            let touch = self.touch.get_or_insert_with(|| Touch { start: now, most: 0, starts: Vec::new(), moved: 0, pressed: false, scrolled: false });
            touch.most = touch.most.max(touching.len());
            touch.pressed |= frame.button;
            for &(id, x, y) in &touching {
                match touch.starts.iter().find(|s| s.0 == id) {
                    Some(&(_, sx, sy)) => touch.moved = touch.moved.max(distance(x - sx, y - sy)),
                    None => touch.starts.push((id, x, y)),
                }
            }
        }

        // How far each finger moved since the last frame, if every one was
        // there then too (a finger landing or lifting moves nothing).
        let deltas: Vec<(i32, i32)> = touching.iter().filter_map(|&(id, x, y)| self.last.iter().find(|l| l.0 == id).map(|l| (x - l.1, y - l.2))).collect();
        if !touching.is_empty() && deltas.len() == touching.len() {
            if touching.len() == 1 || held != 0 {
                // One finger moves the pointer; with the pad pressed down,
                // the finger that moves most drags.
                let (dx, dy) = deltas.iter().copied().max_by_key(|(dx, dy)| dx.abs() + dy.abs()).unwrap_or((0, 0));
                let (px, py) = self.pointer(dx, dy);
                if px != 0 || py != 0 {
                    events.push(Event { dx: px, dy: py, wheel: 0, buttons: held });
                }
            } else if touching.len() == 2 {
                // Two fingers scroll, the content following them.
                let moved = (deltas[0].1 + deltas[1].1) / 2;
                let instant = moved as i64 * 1000 / elapsed;
                self.velocity += (instant - self.velocity) * elapsed.min(VELOCITY_MS) / VELOCITY_MS;
                if moved != 0 {
                    self.last_moved = now;
                }
                self.scroll += moved;
                let steps = self.scroll / SCROLL_STEP;
                self.scroll -= steps * SCROLL_STEP;
                if steps != 0 {
                    if let Some(touch) = &mut self.touch {
                        touch.scrolled = true;
                    }
                    events.push(Event { dx: 0, dy: 0, wheel: -steps, buttons: held });
                }
            }
        } else {
            self.scroll = 0;
        }

        // Lifting the last finger ends the touch: if it was short and
        // nothing moved, it was a tap; if it was a flick of two fingers,
        // the scrolling carries on, slowing (see `tick`).
        if touching.is_empty()
            && let Some(touch) = self.touch.take()
        {
            self.remainder = (0, 0);
            if touch.scrolled && self.velocity.abs() > COAST_SLOWEST && now.saturating_sub(self.last_moved) < COAST_IF_MOVED_MS {
                self.coasting = Some((self.velocity, now));
            }
            self.velocity = 0;
            if !touch.pressed && !touch.scrolled && now.saturating_sub(touch.start) <= TAP_TIME && touch.moved <= TAP_DISTANCE {
                let button = match touch.most {
                    1 => LEFT,
                    2 => RIGHT,
                    _ => MIDDLE,
                };
                events.push(Event { buttons: held | button, ..Event::default() });
                events.push(Event { buttons: held, ..Event::default() });
            }
        }
        self.last = touching;
        self.held = held;
        events
    }

    /// Scrolling that carries on after a flick, `now` milliseconds: call it
    /// every few milliseconds while there are no frames (no finger on the
    /// pad).
    pub fn tick(&mut self, now: u64) -> Vec<Event> {
        let Some((speed, last)) = self.coasting else { return Vec::new() };
        let elapsed = now.saturating_sub(last).min(50) as i64;
        if elapsed == 0 {
            return Vec::new();
        }
        self.scroll += (speed * elapsed / 1000) as i32;
        let steps = self.scroll / SCROLL_STEP;
        self.scroll -= steps * SCROLL_STEP;
        let slower = speed - speed * elapsed / COAST_MS;
        self.coasting = (slower.abs() > COAST_SLOWEST).then_some((slower, now));
        if self.coasting.is_none() {
            self.scroll = 0;
        }
        if steps == 0 { Vec::new() } else { alloc::vec![Event { dx: 0, dy: 0, wheel: -steps, buttons: self.held }] }
    }

    /// Pixels for a finger movement in micrometres. Moving faster goes
    /// further per millimetre: 6 pixels when slow, up to 22 when fast.
    fn pointer(&mut self, dx: i32, dy: i32) -> (i32, i32) {
        let speed = distance(dx, dy) as i64;
        // Pixels per millimetre, in thousandths.
        let gain = 6_000 + (speed.clamp(200, 2_000) - 200) * 16_000 / 1_800;
        self.remainder.0 += dx as i64 * gain;
        self.remainder.1 += dy as i64 * gain;
        let px = self.remainder.0 / 1_000_000;
        let py = self.remainder.1 / 1_000_000;
        self.remainder.0 -= px * 1_000_000;
        self.remainder.1 -= py * 1_000_000;
        (px as i32, py as i32)
    }
}

/// The length of (x, y), to the nearest whole number below.
fn distance(x: i32, y: i32) -> i32 {
    let square = (x as i64) * (x as i64) + (y as i64) * (y as i64);
    if square == 0 {
        return 0;
    }
    // Newton's method, from above.
    let mut root = square;
    let mut next = (root + 1) / 2;
    while next < root {
        root = next;
        next = (root + square / root) / 2;
    }
    root as i32
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A precision touchpad's report descriptor, much like the one in
    /// Microsoft's guide: report 1 has two fingers, scan time, contact count
    /// and the button; report 3 is the input mode; report 4 is the mouse.
    pub fn precision_descriptor() -> Vec<u8> {
        let finger: &[u8] = &[
            0x09, 0x22, 0xA1, 0x02, // Finger, logical collection
            0x15, 0x00, 0x25, 0x01, 0x75, 0x01, 0x95, 0x01, // 0..1, 1 bit
            0x09, 0x47, 0x81, 0x02, // Confidence
            0x09, 0x42, 0x81, 0x02, // Tip switch
            0x95, 0x06, 0x81, 0x03, // 6 bits of padding
            0x75, 0x08, 0x95, 0x01, 0x25, 0x0F, 0x09, 0x51, 0x81, 0x02, // Contact ID, a byte
            0x05, 0x01, // Generic desktop
            0x75, 0x10, 0x55, 0x0E, 0x65, 0x11, 0x35, 0x00, // 16 bits, 10^-2 cm
            0x26, 0xB0, 0x04, 0x46, 0xE8, 0x03, 0x09, 0x30, 0x81, 0x02, // X: 0..1200 is 10 cm
            0x26, 0xBC, 0x02, 0x46, 0x58, 0x02, 0x09, 0x31, 0x81, 0x02, // Y: 0..700 is 6 cm
            0x05, 0x0D, 0xC0, // back to digitizers; end
        ];
        let mut d = alloc::vec![0x05, 0x0D, 0x09, 0x05, 0xA1, 0x01, 0x85, 0x01]; // Touch pad, report 1
        d.extend_from_slice(finger);
        d.extend_from_slice(finger);
        d.extend_from_slice(&[
            0x55, 0x00, 0x65, 0x00, 0x46, 0x00, 0x00, // no units
            0x27, 0xFF, 0xFF, 0x00, 0x00, 0x75, 0x10, 0x95, 0x01, 0x09, 0x56, 0x81, 0x02, // Scan time
            0x25, 0x7F, 0x75, 0x08, 0x09, 0x54, 0x81, 0x02, // Contact count
            0x05, 0x09, 0x09, 0x01, 0x25, 0x01, 0x75, 0x01, 0x81, 0x02, 0x95, 0x07, 0x81, 0x03, // Button 1, padding
            0x05, 0x0D, 0x85, 0x02, 0x09, 0x55, 0x95, 0x01, 0x75, 0x08, 0x25, 0x05, 0xB1, 0x02, // Contact count maximum
            0xC0,
            0x05, 0x0D, 0x09, 0x0E, 0xA1, 0x01, 0x85, 0x03, // Device configuration, report 3
            0x09, 0x22, 0xA1, 0x02, 0x09, 0x52, 0x15, 0x00, 0x25, 0x0A, 0x75, 0x08, 0x95, 0x01, 0xB1, 0x02, 0xC0, // Input mode
            0xC0,
            0x05, 0x01, 0x09, 0x02, 0xA1, 0x01, 0x85, 0x04, 0x09, 0x01, 0xA1, 0x00, // Mouse, report 4, pointer
            0x05, 0x09, 0x19, 0x01, 0x29, 0x02, 0x15, 0x00, 0x25, 0x01, 0x75, 0x01, 0x95, 0x02, 0x81, 0x02, // Buttons 1-2
            0x95, 0x06, 0x81, 0x03, // padding
            0x05, 0x01, 0x09, 0x30, 0x09, 0x31, 0x15, 0x81, 0x25, 0x7F, 0x75, 0x08, 0x95, 0x02, 0x81, 0x06, // X, Y relative
            0xC0, 0xC0,
        ]);
        d
    }

    /// Report 1 (without its ID): fingers as (id, x, y, touching), then the
    /// contact count and button.
    fn finger_report(fingers: &[(u8, u16, u16, bool)], count: u8, button: bool) -> Vec<u8> {
        let mut report = Vec::new();
        for slot in 0..2 {
            let (id, x, y, touching) = fingers.get(slot).copied().unwrap_or((0, 0, 0, false));
            report.push(1 | (touching as u8) << 1); // confident
            report.push(id);
            report.extend_from_slice(&x.to_le_bytes());
            report.extend_from_slice(&y.to_le_bytes());
        }
        report.extend_from_slice(&[0x34, 0x12, count, button as u8]);
        report
    }

    #[test]
    fn reads_a_precision_touchpad_descriptor() {
        let descriptor = Descriptor::parse(&precision_descriptor());
        assert!(descriptor.numbered);
        let pad = Precision::find(&descriptor).expect("a precision touchpad");
        assert_eq!(pad.report_id, 1);
        assert_eq!(pad.slots(), 2);
        assert_eq!((pad.width, pad.height), (100_000, 60_000));
        assert_eq!(descriptor.length(Kind::Input, 1), 16);

        let mode = InputMode::find(&descriptor).expect("an input mode report");
        assert_eq!(mode.report_id, 3);
        assert_eq!(mode.report(InputMode::FINGERS), [3]);

        let mouse = Mouse::find(&descriptor).expect("a mouse");
        assert_eq!(mouse.report_id, 4);
        assert_eq!(mouse.decode(&[0b01, 0xFB, 3]), Event { dx: -5, dy: 3, wheel: 0, buttons: LEFT });
    }

    #[test]
    fn decodes_fingers() {
        let descriptor = Descriptor::parse(&precision_descriptor());
        let pad = Precision::find(&descriptor).unwrap();
        let (contacts, count, button) = pad.decode(&finger_report(&[(7, 600, 350, true), (9, 1200, 0, true)], 2, true));
        assert_eq!(count, 2);
        assert!(button);
        assert_eq!(contacts[0], Contact { id: 7, x: 50_000, y: 30_000, touching: true, confident: true });
        assert_eq!((contacts[1].id, contacts[1].x, contacts[1].y), (9, 100_000, 0));
    }

    #[test]
    fn puts_frames_together() {
        let finger = |id| Contact { id, x: 0, y: 0, touching: true, confident: true };
        let mut frames = Frames::default();
        // Three fingers, two slots: the third comes in a second report.
        assert_eq!(frames.add(alloc::vec![finger(1), finger(2)], 3, false), None);
        let frame = frames.add(alloc::vec![finger(3), finger(0)], 0, false).unwrap();
        assert_eq!(frame.contacts.iter().map(|c| c.id).collect::<Vec<_>>(), [1, 2, 3]);
        // One finger: one report.
        assert_eq!(frames.add(alloc::vec![finger(5)], 1, false).unwrap().contacts.len(), 1);
    }

    fn frame(fingers: &[(u32, i32, i32)], button: bool) -> Frame {
        Frame { contacts: fingers.iter().map(|&(id, x, y)| Contact { id, x, y, touching: true, confident: true }).collect(), button }
    }

    #[test]
    fn one_finger_moves_the_pointer() {
        let mut gestures = Gestures::new(100_000, 60_000);
        assert_eq!(gestures.frame(&frame(&[(1, 50_000, 30_000)], false), 0), []);
        // 1 mm right, slowly at first: 6 pixels a millimetre.
        let events = gestures.frame(&frame(&[(1, 50_100, 30_000)], false), 8);
        assert!(events.is_empty()); // 0.6 pixels so far
        let mut moved = 0;
        for i in 2..=10 {
            moved += gestures.frame(&frame(&[(1, 50_000 + i * 100, 30_000)], false), i as u64 * 8).iter().map(|e| e.dx).sum::<i32>();
        }
        assert_eq!(moved, 6);
        // A fast flick goes further per millimetre.
        let fast: i32 = gestures.frame(&frame(&[(1, 53_000, 30_000)], false), 100).iter().map(|e| e.dx).sum();
        assert!(fast > 2 * 6 * 2, "2 mm fast moved {fast} pixels");
        // Lifting after all that movement isn't a tap.
        assert_eq!(gestures.frame(&frame(&[], false), 120), []);
    }

    #[test]
    fn taps_click() {
        let mut gestures = Gestures::new(100_000, 60_000);
        gestures.frame(&frame(&[(1, 50_000, 30_000)], false), 0);
        gestures.frame(&frame(&[(1, 50_300, 30_000)], false), 50);
        let click = [Event { buttons: LEFT, ..Event::default() }, Event::default()];
        assert_eq!(gestures.frame(&frame(&[], false), 100), click);

        // Two fingers: a right click, even landing a little apart.
        gestures.frame(&frame(&[(2, 40_000, 30_000)], false), 1000);
        gestures.frame(&frame(&[(2, 40_000, 30_000), (3, 60_000, 30_000)], false), 1030);
        let right = [Event { buttons: RIGHT, ..Event::default() }, Event::default()];
        assert_eq!(gestures.frame(&frame(&[], false), 1100), right);

        // Too long a touch isn't a tap.
        gestures.frame(&frame(&[(4, 50_000, 30_000)], false), 2000);
        assert_eq!(gestures.frame(&frame(&[], false), 2500), []);
    }

    #[test]
    fn two_fingers_scroll() {
        let mut gestures = Gestures::new(100_000, 60_000);
        gestures.frame(&frame(&[(1, 40_000, 30_000), (2, 60_000, 30_000)], false), 0);
        // Fingers 9 mm up: the content follows them, so it scrolls down six
        // rows (one for every 1.3 mm).
        let events = gestures.frame(&frame(&[(1, 40_000, 21_000), (2, 60_000, 21_000)], false), 8);
        assert_eq!(events, [Event { wheel: 6, ..Event::default() }]);
        // And that's not a tap when they lift (and they'd stopped: it doesn't
        // carry on).
        gestures.frame(&frame(&[(1, 40_000, 21_000), (2, 60_000, 21_000)], false), 40);
        gestures.frame(&frame(&[(1, 40_000, 21_000), (2, 60_000, 21_000)], false), 48);
        assert_eq!(gestures.frame(&frame(&[], false), 56), []);
        assert_eq!(gestures.tick(80), []);
    }

    #[test]
    fn a_flick_carries_on() {
        let mut gestures = Gestures::new(100_000, 60_000);
        gestures.frame(&frame(&[(1, 40_000, 40_000), (2, 60_000, 40_000)], false), 0);
        // Fingers moving up fast: 3 mm every 8 ms.
        let mut y = 40_000;
        for i in 1..=4 {
            y -= 3_000;
            gestures.frame(&frame(&[(1, 40_000, y), (2, 60_000, y)], false), i * 8);
        }
        assert!(gestures.frame(&frame(&[], false), 40).is_empty());
        // It carries on, a row at a time, slowing until it stops.
        let mut rows = Vec::new();
        for now in (48..2000).step_by(8) {
            let moved: i32 = gestures.tick(now).iter().map(|e| e.wheel).sum();
            rows.push(moved);
        }
        let total: i32 = rows.iter().sum();
        assert!(total > 20, "coasted {total} rows");
        assert!(rows.iter().all(|&r| r >= 0), "always the same way");
        let (early, late): (i32, i32) = (rows[..10].iter().sum(), rows[30..40].iter().sum());
        assert!(early > late, "slowing: {early} then {late}");
        assert_eq!(*rows.last().unwrap(), 0, "stopped");
        // A finger landing stops it at once.
        let mut gestures2 = Gestures::new(100_000, 60_000);
        gestures2.frame(&frame(&[(1, 40_000, 40_000), (2, 60_000, 40_000)], false), 0);
        gestures2.frame(&frame(&[(1, 40_000, 37_000), (2, 60_000, 37_000)], false), 8);
        gestures2.frame(&frame(&[], false), 16);
        gestures2.frame(&frame(&[(3, 50_000, 30_000)], false), 24);
        assert_eq!(gestures2.tick(32), []);
    }

    #[test]
    fn pressing_the_pad_clicks() {
        let mut gestures = Gestures::new(100_000, 60_000);
        let down = gestures.frame(&frame(&[(1, 30_000, 20_000)], true), 0);
        assert_eq!(down, [Event { buttons: LEFT, ..Event::default() }]);
        // Dragging with it held.
        let drag = gestures.frame(&frame(&[(1, 33_000, 20_000)], true), 8);
        assert!(drag.iter().all(|e| e.buttons == LEFT) && drag.iter().any(|e| e.dx > 0));
        assert_eq!(gestures.frame(&frame(&[(1, 33_000, 20_000)], false), 16), [Event::default()]);
        assert_eq!(gestures.frame(&frame(&[], false), 30), []); // not also a tap

        // Two fingers, or the bottom right corner: the right button.
        let two = gestures.frame(&frame(&[(2, 30_000, 20_000), (3, 50_000, 20_000)], true), 100);
        assert_eq!(two[0].buttons, RIGHT);
        gestures.frame(&frame(&[], false), 200);
        let corner = gestures.frame(&frame(&[(4, 90_000, 55_000)], true), 300);
        assert_eq!(corner[0].buttons, RIGHT);
    }

    #[test]
    fn palms_are_ignored() {
        let mut gestures = Gestures::new(100_000, 60_000);
        let palm = |x| Frame { contacts: alloc::vec![Contact { id: 1, x, y: 30_000, touching: true, confident: false }], button: false };
        gestures.frame(&palm(10_000), 0);
        assert_eq!(gestures.frame(&palm(30_000), 8), []);
        assert_eq!(gestures.frame(&frame(&[], false), 50), []);
    }
}
