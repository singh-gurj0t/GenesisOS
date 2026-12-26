//! HID report descriptors.
//!
//! A HID device describes its reports in a little bytecode of "items":
//! global ones (usage page, value range, field size, report ID...), local
//! ones (which usage the next field is) and main ones, which declare input,
//! output or feature fields and open and close collections. Reading it gives
//! a list of fields: which report each is in, where, how big, and what it
//! means.

use alloc::vec::Vec;

/// A usage: the usage page in the top 16 bits, the usage in the bottom 16.
pub type Usage = u32;

pub const GENERIC_DESKTOP: u32 = 0x01;
pub const BUTTON: u32 = 0x09;
pub const DIGITIZER: u32 = 0x0D;

pub const MOUSE: Usage = 0x0001_0002;
pub const X: Usage = 0x0001_0030;
pub const Y: Usage = 0x0001_0031;
pub const WHEEL: Usage = 0x0001_0038;
pub const TOUCH_PAD: Usage = 0x000D_0005;
pub const DEVICE_CONFIGURATION: Usage = 0x000D_000E;
pub const FINGER: Usage = 0x000D_0022;
pub const TIP_SWITCH: Usage = 0x000D_0042;
pub const CONFIDENCE: Usage = 0x000D_0047;
pub const CONTACT_ID: Usage = 0x000D_0051;
pub const INPUT_MODE: Usage = 0x000D_0052;
pub const CONTACT_COUNT: Usage = 0x000D_0054;
pub const SCAN_TIME: Usage = 0x000D_0056;

/// The most fields read from a descriptor (a keyboard with a bit for every
/// key has a few hundred): a device can ask for a thousand in four bytes.
pub const MOST_FIELDS: usize = 4096;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind {
    Input,
    Output,
    Feature,
}

/// One field of a report.
#[derive(Clone, Debug)]
pub struct Field {
    pub kind: Kind,
    /// 0 if the device doesn't number its reports.
    pub report_id: u8,
    /// Where it starts, in bits from the start of the report (after the
    /// report ID byte), and how many bits it takes.
    pub offset: u32,
    pub size: u32,
    pub usage: Usage,
    pub logical_min: i32,
    pub logical_max: i32,
    pub physical_min: i32,
    pub physical_max: i32,
    pub unit: u32,
    pub unit_exponent: i32,
    /// The main item's flags: bit 0 constant, 1 variable, 2 relative.
    pub flags: u32,
    /// The usage of the application collection it's in (such as
    /// [`TOUCH_PAD`]).
    pub application: Usage,
    /// A number for the innermost logical collection it's in (each finger
    /// of a touchpad has one), unique within the descriptor; 0 if none.
    pub logical: u32,
}

impl Field {
    pub fn constant(&self) -> bool {
        self.flags & 1 != 0
    }

    pub fn relative(&self) -> bool {
        self.flags & 4 != 0
    }

    /// The field's value in `report` (which starts after the report ID).
    pub fn read(&self, report: &[u8]) -> Option<i32> {
        if self.size == 0 || self.size > 32 || (self.offset + self.size).div_ceil(8) as usize > report.len() {
            return None;
        }
        let mut value: u64 = 0;
        for bit in 0..self.size {
            let at = (self.offset + bit) as usize;
            if report[at / 8] >> (at % 8) & 1 != 0 {
                value |= 1 << bit;
            }
        }
        if self.logical_min < 0 && self.size < 32 && value >> (self.size - 1) & 1 != 0 {
            return Some((value as i64 - (1i64 << self.size)) as i32);
        }
        Some(value as u32 as i32)
    }

    /// Puts `value` into the field in `report`.
    pub fn write(&self, report: &mut [u8], value: i32) {
        for bit in 0..self.size.min(32) {
            let at = (self.offset + bit) as usize;
            if let Some(byte) = report.get_mut(at / 8) {
                let mask = 1 << (at % 8);
                if (value as u32) >> bit & 1 != 0 {
                    *byte |= mask;
                } else {
                    *byte &= !mask;
                }
            }
        }
    }

    /// How long the field's whole logical range is, in micrometres, if it
    /// says (a length in centimetres or inches).
    pub fn length_um(&self) -> Option<i64> {
        let range = (self.physical_max as i64) - (self.physical_min as i64);
        let per_unit = match self.unit {
            0x11 => 10_000, // centimetres
            0x13 => 25_400, // inches
            _ => return None,
        };
        if range <= 0 {
            return None;
        }
        let mut length = range * per_unit;
        let mut exponent = self.unit_exponent;
        while exponent > 0 {
            length *= 10;
            exponent -= 1;
        }
        while exponent < 0 {
            length /= 10;
            exponent += 1;
        }
        Some(length)
    }
}

/// A parsed report descriptor.
pub struct Descriptor {
    pub fields: Vec<Field>,
    /// Whether reports start with a report ID byte.
    pub numbered: bool,
}

#[derive(Clone, Copy, Default)]
struct Globals {
    usage_page: u32,
    logical_min: i32,
    logical_max: (i32, u32),
    physical_min: i32,
    physical_max: (i32, u32),
    unit_exponent: i32,
    unit: u32,
    report_size: u32,
    report_id: u8,
    report_count: u32,
}

/// A value whose top bit set means negative only if the range starts below
/// zero (devices write 255 for "0 to 255" in one byte).
fn maximum(min: i32, (signed, unsigned): (i32, u32)) -> i32 {
    if min >= 0 && signed < 0 { unsigned as i32 } else { signed }
}

impl Descriptor {
    pub fn parse(bytes: &[u8]) -> Descriptor {
        let mut fields = Vec::new();
        let mut globals = Globals::default();
        let mut saved: Vec<Globals> = Vec::new();
        let mut usages: Vec<Usage> = Vec::new();
        let (mut usage_min, mut usage_max) = (None, None);
        // The next free bit in each report.
        let mut offsets: Vec<(Kind, u8, u32)> = Vec::new();
        // Open collections: usage, type (1 application, 2 logical), number.
        let mut collections: Vec<(Usage, u32, u32)> = Vec::new();
        let mut numbered = false;
        let mut next_number = 1;
        let mut at = 0;
        while at < bytes.len() {
            let prefix = bytes[at];
            if prefix == 0xFE {
                // A long item: its size is in the next byte. Nothing uses them.
                at += 3 + *bytes.get(at + 1).unwrap_or(&0) as usize;
                continue;
            }
            let size = [0, 1, 2, 4][(prefix & 3) as usize];
            let Some(data) = bytes.get(at + 1..at + 1 + size) else { break };
            at += 1 + size;
            let unsigned = data.iter().rev().fold(0u32, |value, &byte| value << 8 | byte as u32);
            let signed = match size {
                1 => data[0] as i8 as i32,
                2 => i16::from_le_bytes([data[0], data[1]]) as i32,
                4 => unsigned as i32,
                _ => 0,
            };
            let usage = |value: u32| if size == 4 { value } else { globals.usage_page << 16 | value };
            match ((prefix >> 2) & 3, prefix >> 4) {
                // Main items: Input, Output, Feature.
                (0, tag @ (8 | 9 | 0xB)) => {
                    let kind = match tag {
                        8 => Kind::Input,
                        9 => Kind::Output,
                        _ => Kind::Feature,
                    };
                    let count = globals.report_count.min(1024);
                    let list: Vec<Usage> = match (usage_min, usage_max) {
                        _ if !usages.is_empty() => usages.clone(),
                        (Some(min), Some(max)) if max >= min => (min..=max).take(count as usize).collect(),
                        _ => Vec::new(),
                    };
                    let slot = match offsets.iter().position(|&(k, id, _)| k == kind && id == globals.report_id) {
                        Some(slot) => slot,
                        None => {
                            offsets.push((kind, globals.report_id, 0));
                            offsets.len() - 1
                        }
                    };
                    let application = collections.iter().rev().find(|c| c.1 == 1).map_or(0, |c| c.0);
                    let logical = collections.iter().rev().find(|c| c.1 == 2).map_or(0, |c| c.2);
                    let variable = unsigned & 2 != 0;
                    for i in 0..count.min((MOST_FIELDS - fields.len()) as u32) {
                        // A variable field each, with its own usage (the last
                        // repeats); an array's slots all get the first.
                        let usage = if variable { list.get(i as usize).or(list.last()) } else { list.first() };
                        fields.push(Field {
                            kind,
                            report_id: globals.report_id,
                            offset: offsets[slot].2 + i * globals.report_size,
                            size: globals.report_size,
                            usage: usage.copied().unwrap_or(0),
                            logical_min: globals.logical_min,
                            logical_max: maximum(globals.logical_min, globals.logical_max),
                            physical_min: globals.physical_min,
                            physical_max: maximum(globals.physical_min, globals.physical_max),
                            unit: globals.unit,
                            unit_exponent: globals.unit_exponent,
                            flags: unsigned,
                            application,
                            logical,
                        });
                    }
                    offsets[slot].2 += count * globals.report_size;
                }
                // Collection, End Collection.
                (0, 0xA) => {
                    let usage = usages.first().copied().or(usage_min).unwrap_or(0);
                    collections.push((usage, unsigned, next_number));
                    next_number += 1;
                }
                (0, 0xC) => {
                    collections.pop();
                }
                (1, 0) => globals.usage_page = unsigned,
                (1, 1) => globals.logical_min = signed,
                (1, 2) => globals.logical_max = (signed, unsigned),
                (1, 3) => globals.physical_min = signed,
                (1, 4) => globals.physical_max = (signed, unsigned),
                // Unit exponents are 4-bit signed numbers.
                (1, 5) => globals.unit_exponent = if unsigned & 0xF > 7 { (unsigned & 0xF) as i32 - 16 } else { (unsigned & 0xF) as i32 },
                (1, 6) => globals.unit = unsigned,
                (1, 7) => globals.report_size = unsigned.min(32),
                (1, 8) => {
                    globals.report_id = unsigned as u8;
                    numbered = true;
                }
                (1, 9) => globals.report_count = unsigned,
                (1, 0xA) => saved.push(globals),
                (1, 0xB) => globals = saved.pop().unwrap_or(globals),
                (2, 0) => usages.push(usage(unsigned)),
                (2, 1) => usage_min = Some(usage(unsigned)),
                (2, 2) => usage_max = Some(usage(unsigned)),
                _ => {}
            }
            // Local items only last until the next main item.
            if (prefix >> 2) & 3 == 0 {
                usages.clear();
                usage_min = None;
                usage_max = None;
            }
        }
        Descriptor { fields, numbered }
    }

    /// The first field of `kind` with `usage` in an application collection
    /// with usage `application`.
    pub fn find(&self, kind: Kind, application: Usage, usage: Usage) -> Option<&Field> {
        self.fields.iter().find(|f| f.kind == kind && f.application == application && f.usage == usage && !f.constant())
    }

    /// How long report `id` of `kind` is, in bytes, after the ID byte.
    pub fn length(&self, kind: Kind, id: u8) -> usize {
        let bits = self.fields.iter().filter(|f| f.kind == kind && f.report_id == id).map(|f| f.offset + f.size).max().unwrap_or(0);
        bits.div_ceil(8) as usize
    }
}
