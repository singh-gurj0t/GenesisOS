//! What devices say about themselves before they're connected: the data
//! records in Low Energy advertisements and classic extended inquiry
//! responses (Core Specification Supplement, part A), classic devices'
//! class, and Low Energy ones' appearance (Assigned Numbers); and the list
//! of what's around made from them.
//!
//! All of it is only a claim: it says how a device is shown, never what
//! it's allowed to do.

use alloc::string::String;
use alloc::vec::Vec;

use crate::bytes::{Address, Reader, clean_name};
use crate::hci::{Advertisement, InquiryResult};

/// How many devices around are kept: the weakest go first.
pub const MOST: usize = 48;

/// The two kinds of Bluetooth radio link: classic (BR/EDR) and Low Energy.
#[derive(Clone, Copy, PartialEq, Eq, Debug, PartialOrd, Ord)]
pub enum Transport {
    Classic,
    LowEnergy,
}

/// What a device says it is.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum Kind {
    Keyboard,
    Mouse,
    /// A keyboard with a mouse or touchpad in it.
    KeyboardAndMouse,
    /// Another input device: a gamepad, a remote, a drawing tablet.
    OtherInput,
    Headphones,
    Phone,
    Computer,
    Watch,
    #[default]
    Other,
}

impl Kind {
    pub fn name(self) -> &'static str {
        match self {
            Kind::Keyboard => "Keyboard",
            Kind::Mouse => "Mouse",
            Kind::KeyboardAndMouse => "Keyboard and mouse",
            Kind::OtherInput => "Input device",
            Kind::Headphones => "Headphones or speaker",
            Kind::Phone => "Phone",
            Kind::Computer => "Computer",
            Kind::Watch => "Watch",
            Kind::Other => "Device",
        }
    }

    /// Whether it's a keyboard, a mouse or the like: what Genesis can use.
    pub fn is_input(self) -> bool {
        matches!(self, Kind::Keyboard | Kind::Mouse | Kind::KeyboardAndMouse | Kind::OtherInput)
    }

    /// Whether it says it types.
    pub fn types(self) -> bool {
        matches!(self, Kind::Keyboard | Kind::KeyboardAndMouse)
    }

    /// From a classic device's class: its major class in bits 8 to 12, and
    /// for "peripherals", keyboard and pointer flags in bits 6 and 7.
    pub fn from_class(class: u32) -> Kind {
        match (class >> 8) & 0x1F {
            1 => Kind::Computer,
            2 => Kind::Phone,
            4 => Kind::Headphones,
            5 => match (class >> 6) & 3 {
                1 => Kind::Keyboard,
                2 => Kind::Mouse,
                3 => Kind::KeyboardAndMouse,
                _ => Kind::OtherInput,
            },
            7 => Kind::Watch,
            _ => Kind::Other,
        }
    }

    /// From a Low Energy device's appearance: a category in the top 10
    /// bits, and which of its kind in the bottom 6.
    pub fn from_appearance(appearance: u16) -> Kind {
        match (appearance >> 6, appearance & 0x3F) {
            (0x001, _) => Kind::Phone,
            (0x002, _) => Kind::Computer,
            (0x003, _) => Kind::Watch,
            (0x00F, 1) => Kind::Keyboard,
            (0x00F, 2) => Kind::Mouse,
            (0x00F, 9) => Kind::Mouse, // a touchpad
            (0x00F, _) => Kind::OtherInput,
            (0x021 | 0x025, _) => Kind::Headphones,
            _ => Kind::Other,
        }
    }
}

/// The HID service, classic (its service class) and Low Energy.
pub const HID_CLASSIC: u16 = 0x1124;
pub const HID_LOW_ENERGY: u16 = 0x1812;

/// What a device's data records said.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Records {
    pub name: String,
    pub appearance: Option<u16>,
    pub class: Option<u32>,
    /// It said it has the HID service.
    pub hid: bool,
}

/// Reads data records: a length (of what follows it), a type, the value;
/// a length of 0 ends them, and so does one longer than what's left.
pub fn records(data: &[u8]) -> Records {
    let mut found = Records::default();
    let mut whole_name = false;
    let mut r = Reader::new(data);
    while let Some(length) = r.u8().filter(|&length| length != 0) {
        let Some((&kind, value)) = r.take(length as usize).and_then(|record| record.split_first()) else { break };
        let mut v = Reader::new(value);
        match kind {
            // 16-bit service UUIDs, some or all.
            0x02 | 0x03 => {
                while let Some(service) = v.u16() {
                    found.hid |= service == HID_CLASSIC || service == HID_LOW_ENERGY;
                }
            }
            // Its name, shortened or whole (the whole one wins).
            0x08 if !whole_name => found.name = clean_name(value),
            0x09 => {
                found.name = clean_name(value);
                whole_name = !found.name.is_empty();
            }
            0x0D => found.class = v.u24(),
            0x19 => found.appearance = v.u16(),
            _ => {}
        }
    }
    found
}

/// A device around.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Found {
    pub address: Address,
    pub transport: Transport,
    /// Its address is a random one (Low Energy only).
    pub random: bool,
    /// Empty until it's known.
    pub name: String,
    pub kind: Kind,
    /// Its signal in dBm.
    pub signal: Option<i8>,
    /// It takes connections (as far as it says).
    pub connectable: bool,
    /// When it was last heard, in milliseconds.
    pub seen: u64,
    /// For connecting to a classic one quicker (see [`InquiryResult`]).
    pub repetition: u8,
    pub clock_offset: u16,
}

impl Found {
    /// What it's shown as: its name, or its address if it gave none.
    pub fn title(&self) -> String {
        if self.name.is_empty() { alloc::format!("{}", self.address) } else { self.name.clone() }
    }

    /// How much it matters when there's no room for every device: ones
    /// Genesis can use, then ones with a name, then the strongest.
    fn weight(&self) -> (bool, bool, i8) {
        (self.kind.is_input(), !self.name.is_empty(), self.signal.unwrap_or(i8::MIN))
    }
}

/// The devices around, as they're heard.
#[derive(Default)]
pub struct Around {
    list: Vec<Found>,
}

impl Around {
    pub const fn new() -> Around {
        Around { list: Vec::new() }
    }

    pub fn clear(&mut self) {
        self.list.clear();
    }

    /// Drops the devices last heard before `time`.
    pub fn forget_before(&mut self, time: u64) {
        self.list.retain(|f| f.seen >= time);
    }

    pub fn find(&self, address: Address, transport: Transport) -> Option<&Found> {
        self.list.iter().find(|f| f.address == address && f.transport == transport)
    }

    pub fn all(&self) -> &[Found] {
        &self.list
    }

    /// The list to show: what Genesis can use first, then by signal. A
    /// device heard both ways is there once: as Low Energy if it's an input
    /// device that way, else classic.
    pub fn sorted(&self) -> Vec<Found> {
        let mut list: Vec<Found> = Vec::new();
        for found in &self.list {
            let twin = self.list.iter().find(|f| f.address == found.address && f.transport != found.transport && !f.random && !found.random);
            if let Some(twin) = twin {
                let low_energy = if found.transport == Transport::LowEnergy { found } else { twin };
                let wins = if low_energy.kind.is_input() { Transport::LowEnergy } else { Transport::Classic };
                if found.transport != wins {
                    continue;
                }
            }
            list.push(found.clone());
        }
        list.sort_by_key(|f| (!f.kind.is_input(), f.name.is_empty(), -(f.signal.unwrap_or(i8::MIN) as i32), f.address));
        list
    }

    /// An inquiry found a classic device.
    pub fn inquired(&mut self, result: &InquiryResult, now: u64) {
        let said = records(&result.data);
        let mut kind = Kind::from_class(said.class.unwrap_or(result.class));
        if kind == Kind::Other && said.hid {
            kind = Kind::OtherInput;
        }
        let Some(found) = self.entry(result.address, Transport::Classic, result.signal, kind) else { return };
        if !said.name.is_empty() {
            found.name = said.name;
        }
        found.kind = kind;
        found.signal = result.signal.or(found.signal);
        found.connectable = true;
        found.repetition = result.repetition.min(2);
        found.clock_offset = result.clock_offset;
        found.seen = now;
    }

    /// A Low Energy device was heard. Its name often comes apart from the
    /// rest, in its answer to our scan.
    pub fn advertised(&mut self, advertisement: &Advertisement, now: u64) {
        let said = records(&advertisement.data);
        let mut kind = said.appearance.map_or(Kind::Other, Kind::from_appearance);
        if said.hid && !kind.is_input() {
            kind = Kind::OtherInput;
        }
        let Some(found) = self.entry(advertisement.address, Transport::LowEnergy, advertisement.signal, kind) else { return };
        if !said.name.is_empty() {
            found.name = said.name;
        }
        if kind != Kind::Other && !(found.kind.is_input() && kind == Kind::OtherInput) {
            found.kind = kind;
        }
        found.random = advertisement.random;
        found.signal = advertisement.signal.or(found.signal);
        match advertisement.kind {
            0 | 1 => found.connectable = true,
            2 | 3 => found.connectable = false,
            _ => {}
        }
        found.seen = now;
    }

    /// A classic device's name came.
    pub fn named(&mut self, address: Address, name: &[u8]) {
        let name = clean_name(name);
        if let Some(found) = self.list.iter_mut().find(|f| f.address == address && f.transport == Transport::Classic)
            && !name.is_empty()
        {
            found.name = name;
        }
    }

    /// Its entry, made if it's new. When the list is full, a new device
    /// takes the place of the one that matters least, if it matters more.
    fn entry(&mut self, address: Address, transport: Transport, signal: Option<i8>, kind: Kind) -> Option<&mut Found> {
        if let Some(at) = self.list.iter().position(|f| f.address == address && f.transport == transport) {
            return self.list.get_mut(at);
        }
        let new = Found {
            address,
            transport,
            random: false,
            name: String::new(),
            kind,
            signal,
            connectable: false,
            seen: 0,
            repetition: 1,
            clock_offset: 0,
        };
        if self.list.len() >= MOST {
            let (at, least) = self.list.iter().enumerate().min_by_key(|(_, f)| f.weight())?;
            if least.weight() >= new.weight() {
                return None;
            }
            self.list.remove(at);
        }
        self.list.push(new);
        self.list.last_mut()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn address(last: u8) -> Address {
        Address([last, 0x55, 0x44, 0x33, 0x22, 0x02])
    }

    fn heard(last: u8, kind: u8, data: &[u8], signal: i8) -> Advertisement {
        Advertisement { kind, random: true, address: address(last), data: data.to_vec(), signal: Some(signal) }
    }

    #[test]
    fn classes_and_appearances() {
        // Assigned Numbers: a keyboard is 0x002540, a mouse 0x002580, a
        // phone 0x5A020C, a headset 0x240404, a laptop 0x00010C.
        for (class, kind) in [
            (0x002540, Kind::Keyboard),
            (0x002580, Kind::Mouse),
            (0x0025C0, Kind::KeyboardAndMouse),
            (0x002508, Kind::OtherInput),
            (0x5A020C, Kind::Phone),
            (0x240404, Kind::Headphones),
            (0x00010C, Kind::Computer),
            (0x000000, Kind::Other),
        ] {
            assert_eq!(Kind::from_class(class), kind, "{class:06x}");
        }
        for (appearance, kind) in [(0x03C1, Kind::Keyboard), (0x03C2, Kind::Mouse), (0x03C0, Kind::OtherInput), (0x0040, Kind::Phone), (0x0941, Kind::Headphones), (0x00C1, Kind::Watch), (0, Kind::Other)] {
            assert_eq!(Kind::from_appearance(appearance), kind, "{appearance:04x}");
        }
    }

    #[test]
    fn reads_records() {
        let data = [2, 0x01, 0x06, 3, 0x03, 0x12, 0x18, 3, 0x19, 0xC2, 0x03, 4, 0x08, b'T', b'r', b'a', 0, 9, 9];
        assert_eq!(records(&data), Records { name: "Tra".into(), appearance: Some(0x03C2), class: None, hid: true });
        // The whole name wins over a short one, whichever comes first.
        assert_eq!(records(&[3, 0x09, b'A', b'b', 2, 0x08, b'A']).name, "Ab");
        // A record longer than what's left, one with no type, odd values.
        assert_eq!(records(&[200, 0x09, b'A']), Records::default());
        assert_eq!(records(&[0]), Records::default());
        assert_eq!(records(&[2, 0x19, 0xC2, 2, 0x03, 0x12]), Records::default());
    }

    #[test]
    fn a_device_heard_in_parts() {
        let mut around = Around::new();
        around.advertised(&heard(1, 0, &[3, 0x03, 0x12, 0x18], -50), 1000);
        assert_eq!(around.all()[0].kind, Kind::OtherInput);
        around.advertised(&heard(1, 4, &[3, 0x19, 0xC2, 0x03, 6, 0x09, b'M', b'o', b'u', b's', b'e'], -52), 1010);
        assert_eq!(around.all().len(), 1);
        let found = &around.all()[0];
        assert_eq!((found.name.as_str(), found.kind, found.signal, found.connectable, found.seen), ("Mouse", Kind::Mouse, Some(-52), true, 1010));
        // The first part again doesn't make it less than a mouse.
        around.advertised(&heard(1, 0, &[3, 0x03, 0x12, 0x18], -50), 1100);
        assert_eq!(around.all()[0].kind, Kind::Mouse);
    }

    #[test]
    fn a_flood_does_not_fill_memory_or_hide_a_mouse() {
        let mut around = Around::new();
        around.advertised(&heard(0, 0, &[3, 0x19, 0xC2, 0x03], -80), 0);
        for i in 0..5000u32 {
            let bytes = i.to_le_bytes();
            let device = Advertisement { address: Address([bytes[0], bytes[1], bytes[2], 9, 9, 0xC2]), ..heard(0, 0, &[], -20) };
            around.advertised(&device, 1);
        }
        assert_eq!(around.all().len(), MOST);
        assert_eq!(around.sorted()[0].kind, Kind::Mouse);
        // A mouse heard once the list is full still gets in.
        around.advertised(&heard(77, 0, &[3, 0x19, 0xC2, 0x03], -90), 2);
        assert!(around.find(address(77), Transport::LowEnergy).is_some());
    }

    #[test]
    fn heard_both_ways_shown_once() {
        let mut around = Around::new();
        let classic = InquiryResult { address: address(5), repetition: 7, clock_offset: 1, class: 0x002540, signal: Some(-40), data: Vec::new() };
        around.inquired(&classic, 0);
        around.advertised(&Advertisement { random: false, ..heard(5, 0, &[], -45) }, 0);
        let list = around.sorted();
        assert_eq!((list.len(), list[0].transport, list[0].repetition), (1, Transport::Classic, 2));
        around.advertised(&Advertisement { random: false, ..heard(5, 0, &[3, 0x19, 0xC1, 0x03], -45) }, 0);
        let list = around.sorted();
        assert_eq!((list.len(), list[0].transport), (1, Transport::LowEnergy));
        assert_eq!(list[0].title(), "02:22:33:44:55:05");
    }
}
