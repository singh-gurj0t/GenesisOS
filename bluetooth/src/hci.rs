//! HCI, the Host Controller Interface (Bluetooth Core 5.4, volume 4, part
//! E): commands (a 16-bit opcode, a parameter length, the parameters) and
//! events (a code, a parameter length, the parameters).

use alloc::string::String;
use alloc::vec::Vec;

/// Commands Genesis sends.
pub const RESET: u16 = 0x0C03;
pub const READ_LOCAL_VERSION: u16 = 0x1001;
pub const READ_BD_ADDR: u16 = 0x1009;

/// Events.
pub const COMMAND_COMPLETE: u8 = 0x0E;
pub const COMMAND_STATUS: u8 = 0x0F;
pub const HARDWARE_ERROR: u8 = 0x10;
pub const VENDOR: u8 = 0xFF;

/// A command packet: the opcode, the parameters' length, the parameters.
pub fn command(opcode: u16, parameters: &[u8]) -> Vec<u8> {
    let mut packet = Vec::with_capacity(3 + parameters.len());
    packet.extend_from_slice(&opcode.to_le_bytes());
    packet.push(parameters.len().min(255) as u8);
    packet.extend_from_slice(&parameters[..parameters.len().min(255)]);
    packet
}

/// An event, as far as Genesis looks at it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Event {
    /// A command finished: its opcode, and what it returned (its status
    /// first, for most).
    Complete { opcode: u16, returned: Vec<u8> },
    /// A command was taken (status 0) or refused.
    Status { opcode: u16, status: u8 },
    /// The controller's own (Intel's say when firmware loaded and booted).
    Vendor(Vec<u8>),
    /// Any other: its code and parameters.
    Other(u8, Vec<u8>),
}

/// Reads an event packet.
pub fn event(packet: &[u8]) -> Option<Event> {
    let (&code, rest) = packet.split_first()?;
    let (&length, parameters) = rest.split_first()?;
    let parameters = parameters.get(..length as usize)?;
    Some(match code {
        COMMAND_COMPLETE if parameters.len() >= 3 => Event::Complete { opcode: u16::from_le_bytes([parameters[1], parameters[2]]), returned: parameters[3..].to_vec() },
        COMMAND_STATUS if parameters.len() >= 4 => Event::Status { status: parameters[0], opcode: u16::from_le_bytes([parameters[2], parameters[3]]) },
        VENDOR => Event::Vendor(parameters.to_vec()),
        _ => Event::Other(code, parameters.to_vec()),
    })
}

/// Puts events back together from the pieces USB brings them in (each a
/// packet of at most the endpoint's size).
#[derive(Default)]
pub struct Assembler {
    partial: Vec<u8>,
}

impl Assembler {
    pub const fn new() -> Assembler {
        Assembler { partial: Vec::new() }
    }

    /// Adds a piece; returns the events it finished.
    pub fn add(&mut self, piece: &[u8]) -> Vec<Vec<u8>> {
        self.partial.extend_from_slice(piece);
        let mut events = Vec::new();
        while self.partial.len() >= 2 {
            let whole = 2 + self.partial[1] as usize;
            if self.partial.len() < whole {
                break;
            }
            events.push(self.partial.drain(..whole).collect());
        }
        events
    }

    /// Drops a half-received event (after an error).
    pub fn clear(&mut self) {
        self.partial.clear();
    }
}

/// What Read Local Version Information returns.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LocalVersion {
    pub hci: u8,
    pub hci_revision: u16,
    pub lmp: u8,
    pub manufacturer: u16,
    pub lmp_subversion: u16,
}

/// Reads Read Local Version Information's return parameters (status
/// first).
pub fn local_version(returned: &[u8]) -> Option<LocalVersion> {
    if returned.len() < 9 || returned[0] != 0 {
        return None;
    }
    let word = |at: usize| u16::from_le_bytes([returned[at], returned[at + 1]]);
    Some(LocalVersion { hci: returned[1], hci_revision: word(2), lmp: returned[4], manufacturer: word(5), lmp_subversion: word(7) })
}

/// The Bluetooth version an HCI (or LMP) version number stands for.
pub fn version_name(version: u8) -> &'static str {
    match version {
        6 => "4.0",
        7 => "4.1",
        8 => "4.2",
        9 => "5.0",
        10 => "5.1",
        11 => "5.2",
        12 => "5.3",
        13 => "5.4",
        14 => "6.0",
        15 => "6.1",
        _ => "older or unknown",
    }
}

/// Reads Read BD_ADDR's return parameters: the controller's address, as
/// written ("02:22:33:...").
pub fn address(returned: &[u8]) -> Option<String> {
    if returned.len() < 7 || returned[0] != 0 {
        return None;
    }
    // Sent least significant byte first.
    let bytes: Vec<String> = returned[1..7].iter().rev().map(|b| alloc::format!("{b:02x}")).collect();
    Some(bytes.join(":"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn commands_and_events() {
        assert_eq!(command(RESET, &[]), [0x03, 0x0C, 0]);
        assert_eq!(command(0xFC05, &[0xFF]), [0x05, 0xFC, 1, 0xFF]);
        // Command Complete for Read Local Version: 1 packet allowed, status
        // 0, HCI 5.3 (12), revision 0x1234, LMP 12, Intel (2), subversion.
        let packet = [0x0E, 12, 1, 0x01, 0x10, 0, 12, 0x34, 0x12, 12, 2, 0, 0x78, 0x56];
        let Some(Event::Complete { opcode, returned }) = event(&packet) else { panic!() };
        assert_eq!(opcode, READ_LOCAL_VERSION);
        let version = local_version(&returned).unwrap();
        assert_eq!(version, LocalVersion { hci: 12, hci_revision: 0x1234, lmp: 12, manufacturer: 2, lmp_subversion: 0x5678 });
        assert_eq!(version_name(version.hci), "5.3");
        assert_eq!(event(&[0x0F, 4, 0, 1, 0x01, 0xFC]), Some(Event::Status { opcode: 0xFC01, status: 0 }));
        assert_eq!(event(&[0xFF, 2, 0x06, 0]), Some(Event::Vendor(alloc::vec![0x06, 0])));
        assert_eq!(event(&[0x0E, 5, 1]), None);
        assert_eq!(address(&[0, 0x66, 0x55, 0x44, 0x33, 0x22, 0x02]).unwrap(), "02:22:33:44:55:66");
    }

    #[test]
    fn events_in_pieces() {
        let mut assembler = Assembler::default();
        // A 70-byte event in a 64-byte piece and a 6-byte one, then two
        // small events in one piece.
        let mut long = alloc::vec![0x0E, 68];
        long.extend((0..68).map(|i| i as u8));
        assert!(assembler.add(&long[..64]).is_empty());
        assert_eq!(assembler.add(&long[64..]), [long.clone()]);
        let both = [0x0F, 4, 0, 1, 0x01, 0xFC, 0xFF, 1, 0x02];
        assert_eq!(assembler.add(&both), [both[..6].to_vec(), both[6..].to_vec()]);
    }
}
