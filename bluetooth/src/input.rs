//! What a keyboard's or mouse's reports mean: read with their report
//! descriptor (by the `hid` crate), as a USB keyboard's boot report and as
//! movements.

use alloc::vec::Vec;

use genesis_hid::report::{BUTTON, Descriptor, Field, Kind, MOUSE, WHEEL, X, Y};

/// The usage page of keys, the first modifier key's usage in it, and what
/// a keyboard sends when more keys are down than it can say (up to 3).
const KEYS: u32 = 0x07;
const FIRST_MODIFIER: u32 = 0xE0;
const TOO_MANY: u32 = 3;
const POINTER: u32 = 0x0001_0001;

/// The furthest a report can move the pointer.
const FURTHEST: i32 = 2047;

/// A movement: `dy` positive downward, `wheel` positive away from the user;
/// buttons left, right and middle in bits 0 to 2.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct Movement {
    pub dx: i32,
    pub dy: i32,
    pub wheel: i32,
    pub buttons: u8,
}

/// What a report changed.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct Changed {
    /// The keys down now, as a boot keyboard says them: the modifiers'
    /// bits, a 0, up to six keys.
    pub keys: Option<[u8; 8]>,
    pub movement: Option<Movement>,
}

pub struct Decoder {
    /// The fields that matter: keys', and a mouse's.
    fields: Vec<Field>,
    pub numbered: bool,
    /// The keys down in each report that has keys.
    down: Vec<(u8, Vec<u8>)>,
    keys: [u8; 8],
    buttons: u8,
}

fn is_key(field: &Field) -> bool {
    field.usage >> 16 == KEYS
}

fn points(field: &Field) -> bool {
    matches!(field.application, MOUSE | POINTER) && (matches!(field.usage, X | Y | WHEEL) && field.relative() || field.usage >> 16 == BUTTON)
}

impl Decoder {
    pub fn new(descriptor: &[u8]) -> Decoder {
        let Descriptor { mut fields, numbered } = Descriptor::parse(descriptor);
        fields.retain(|field| field.kind == Kind::Input && !field.constant() && (is_key(field) || points(field)));
        Decoder { fields, numbered, down: Vec::new(), keys: [0; 8], buttons: 0 }
    }

    /// Whether it has keys, and whether it moves the pointer.
    pub fn has(&self) -> (bool, bool) {
        (self.fields.iter().any(is_key), self.fields.iter().any(|field| matches!(field.usage, X | Y)))
    }

    /// Reads report `id` (0 where they aren't numbered; its bytes start
    /// after the number).
    pub fn read(&mut self, id: u8, report: &[u8]) -> Changed {
        let mut changed = Changed::default();
        let mut movement = Movement::default();
        let (mut has_keys, mut has_movement, mut buttons) = (false, false, None);
        let mut down: Vec<u8> = Vec::new();
        for field in self.fields.iter().filter(|field| field.report_id == id) {
            let Some(value) = field.read(report) else { continue };
            if is_key(field) {
                has_keys = true;
                // A key of its own, or a slot with the number of one.
                let key = if field.flags & 2 != 0 {
                    if value == 0 { continue } else { field.usage & 0xFFFF }
                } else {
                    if value < field.logical_min || value > field.logical_max {
                        continue;
                    }
                    let key = (field.usage & 0xFFFF).saturating_add(value.saturating_sub(field.logical_min) as u32);
                    if (1..=TOO_MANY).contains(&key) {
                        // It can't say: what was down is taken to be still.
                        return Changed::default();
                    }
                    key
                };
                if key > TOO_MANY && key <= 0xFF && down.len() < 64 && !down.contains(&(key as u8)) {
                    down.push(key as u8);
                }
                continue;
            }
            has_movement = true;
            let value = value.clamp(-FURTHEST, FURTHEST);
            match field.usage {
                X => movement.dx = value,
                Y => movement.dy = value,
                WHEEL => movement.wheel = value,
                usage => {
                    let button = usage & 0xFFFF;
                    let bit = if (1..=3).contains(&button) && value != 0 { 1 << (button - 1) } else { 0 };
                    buttons = Some(buttons.unwrap_or(0) | bit);
                }
            }
        }
        if has_keys {
            match self.down.iter_mut().find(|(of, _)| *of == id) {
                Some((_, was)) => *was = down,
                None => self.down.push((id, down)),
            }
            let keys = self.held();
            if keys != self.keys {
                self.keys = keys;
                changed.keys = Some(keys);
            }
        }
        if has_movement {
            let was = self.buttons;
            self.buttons = buttons.unwrap_or(was);
            movement.buttons = self.buttons;
            if movement != (Movement { buttons: was, ..Movement::default() }) {
                changed.movement = Some(movement);
            }
        }
        changed
    }

    /// The keys down in all reports, as a boot keyboard's.
    fn held(&self) -> [u8; 8] {
        let mut keys = [0u8; 8];
        let mut slots = keys.iter_mut();
        let modifiers = slots.next();
        let mut slots = slots.skip(1);
        let mut bits = 0;
        for &key in self.down.iter().flat_map(|(_, down)| down) {
            if key as u32 >= FIRST_MODIFIER {
                bits |= if key as u32 - FIRST_MODIFIER < 8 { 1 << (key as u32 - FIRST_MODIFIER) } else { 0 };
            } else if let Some(slot) = slots.next() {
                *slot = key;
            }
        }
        if let Some(modifiers) = modifiers {
            *modifiers = bits;
        }
        keys
    }

    /// It's gone: what was down is let go.
    pub fn let_go(&mut self) -> Changed {
        let changed = Changed {
            keys: (self.keys != [0; 8]).then_some([0; 8]),
            movement: (self.buttons != 0).then_some(Movement::default()),
        };
        self.down.clear();
        (self.keys, self.buttons) = ([0; 8], 0);
        changed
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The HID specification's example keyboard and mouse (Device Class
    /// Definition 1.11, appendices B.1 and E.10, the mouse with a wheel),
    /// numbered 1 and 2; and all keys as bits, numbered 3.
    const BOTH: &[u8] = &[
        0x05, 0x01, 0x09, 0x06, 0xA1, 0x01, 0x85, 0x01, 0x05, 0x07, 0x19, 0xE0, 0x29, 0xE7, 0x15, 0x00, 0x25, 0x01, 0x75, 0x01, 0x95, 0x08, 0x81, 0x02, 0x95,
        0x01, 0x75, 0x08, 0x81, 0x01, 0x95, 0x06, 0x75, 0x08, 0x15, 0x00, 0x25, 0x65, 0x05, 0x07, 0x19, 0x00, 0x29, 0x65, 0x81, 0x00, 0xC0, 0x05, 0x01, 0x09,
        0x02, 0xA1, 0x01, 0x85, 0x02, 0x09, 0x01, 0xA1, 0x00, 0x05, 0x09, 0x19, 0x01, 0x29, 0x03, 0x15, 0x00, 0x25, 0x01, 0x95, 0x03, 0x75, 0x01, 0x81, 0x02,
        0x95, 0x01, 0x75, 0x05, 0x81, 0x01, 0x05, 0x01, 0x09, 0x30, 0x09, 0x31, 0x09, 0x38, 0x15, 0x81, 0x25, 0x7F, 0x75, 0x08, 0x95, 0x03, 0x81, 0x06, 0xC0,
        0xC0, 0x05, 0x01, 0x09, 0x06, 0xA1, 0x01, 0x85, 0x03, 0x05, 0x07, 0x19, 0x04, 0x29, 0x73, 0x15, 0x00, 0x25, 0x01, 0x75, 0x01, 0x95, 0x70, 0x81, 0x02,
        0xC0,
    ];

    fn keys(decoder: &mut Decoder, id: u8, report: &[u8]) -> Option<[u8; 8]> {
        decoder.read(id, report).keys
    }

    #[test]
    fn keys_of_both_kinds() {
        let mut decoder = Decoder::new(BOTH);
        assert!(decoder.numbered);
        assert_eq!(decoder.has(), (true, true));
        // Shift and A; the same again says nothing new; then B as well.
        assert_eq!(keys(&mut decoder, 1, &[0x02, 0, 4, 0, 0, 0, 0, 0]), Some([0x02, 0, 4, 0, 0, 0, 0, 0]));
        assert_eq!(keys(&mut decoder, 1, &[0x02, 0, 4, 0, 0, 0, 0, 0]), None);
        assert_eq!(keys(&mut decoder, 1, &[0x02, 0, 4, 5, 0, 0, 0, 0]), Some([0x02, 0, 4, 5, 0, 0, 0, 0]));
        // Too many: nothing changes.
        assert_eq!(keys(&mut decoder, 1, &[0x02, 0, 1, 1, 1, 1, 1, 1]), None);
        // C, in the other report; what's down in the first stays down.
        let mut bits = [0u8; 14];
        bits[0] = 1 << 2;
        assert_eq!(keys(&mut decoder, 3, &bits), Some([0x02, 0, 4, 5, 6, 0, 0, 0]));
        assert_eq!(keys(&mut decoder, 1, &[0; 8]), Some([0, 0, 6, 0, 0, 0, 0, 0]));
        // Every key at once: the first six.
        assert_eq!(keys(&mut decoder, 3, &[0xFF; 14]), Some([0, 0, 4, 5, 6, 7, 8, 9]));
        assert_eq!(decoder.let_go(), Changed { keys: Some([0; 8]), movement: None });
        assert_eq!(decoder.let_go(), Changed::default());
        // Cut short, unknown, empty.
        for (id, report) in [(1, &[][..]), (9, &[1, 2, 3]), (0, &[0xFF; 20])] {
            assert_eq!(decoder.read(id, report), Changed::default());
        }
    }

    #[test]
    fn movements() {
        let mut decoder = Decoder::new(BOTH);
        let moved = |decoder: &mut Decoder, report: &[u8]| decoder.read(2, report).movement;
        assert_eq!(moved(&mut decoder, &[0, 5, 0xFB, 1]), Some(Movement { dx: 5, dy: -5, wheel: 1, buttons: 0 }));
        assert_eq!(moved(&mut decoder, &[0, 0, 0, 0]), None);
        assert_eq!(moved(&mut decoder, &[0xF9, 0, 0, 0]), Some(Movement { buttons: 1, ..Movement::default() }));
        assert_eq!(moved(&mut decoder, &[0x01, 0, 0, 0]), None);
        assert_eq!(decoder.let_go().movement, Some(Movement::default()));
    }

    #[test]
    fn descriptors_that_ask_too_much() {
        // 1024 32-bit fields, over and over: no more are made than there's
        // use for.
        let mut greedy = alloc::vec![0x05, 0x07, 0x19, 0x00, 0x29, 0xFF, 0x75, 0x20, 0x96, 0x00, 0x04];
        greedy.extend((0..2000).flat_map(|_| [0x81, 0x02]));
        assert!(Decoder::new(&greedy).fields.len() <= genesis_hid::report::MOST_FIELDS);
        // Bits past the end, a range the wrong way round, values at the ends.
        let mut odd = Decoder::new(&[0x05, 0x07, 0x1A, 0xFF, 0xFF, 0x2A, 0xFF, 0xFF, 0x17, 0, 0, 0, 0x80, 0x27, 0xFF, 0xFF, 0xFF, 0x7F, 0x75, 0x20, 0x95, 0x02, 0x81, 0x00]);
        for report in [&[0xFF; 8][..], &[0xFF, 0xFF, 0xFF, 0x7F, 0, 0, 0, 0x80], &[0; 3]] {
            odd.read(0, report);
        }
    }
}
