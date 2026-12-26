//! HCI, the Host Controller Interface (Bluetooth Core 5.4, volume 4, part
//! E): commands (a 16-bit opcode, a parameter length, the parameters) and
//! events (a code, a parameter length, the parameters).

use alloc::string::{String, ToString};
use alloc::vec::Vec;

use crate::bytes::{Address, Reader};

// Commands Genesis sends: their opcodes (the group in the top 6 bits).
// Link control.
pub const INQUIRY: u16 = 0x0401;
pub const INQUIRY_CANCEL: u16 = 0x0402;
pub const CREATE_CONNECTION: u16 = 0x0405;
pub const DISCONNECT: u16 = 0x0406;
pub const CREATE_CONNECTION_CANCEL: u16 = 0x0408;
pub const ACCEPT_CONNECTION: u16 = 0x0409;
pub const REJECT_CONNECTION: u16 = 0x040A;
pub const LINK_KEY_REPLY: u16 = 0x040B;
pub const LINK_KEY_NEGATIVE_REPLY: u16 = 0x040C;
pub const PIN_CODE_NEGATIVE_REPLY: u16 = 0x040E;
pub const AUTHENTICATION_REQUESTED: u16 = 0x0411;
pub const SET_CONNECTION_ENCRYPTION: u16 = 0x0413;
pub const REMOTE_NAME_REQUEST: u16 = 0x0419;
pub const REMOTE_NAME_CANCEL: u16 = 0x041A;
pub const IO_CAPABILITY_REPLY: u16 = 0x042B;
pub const CONFIRMATION_REPLY: u16 = 0x042C;
pub const CONFIRMATION_NEGATIVE_REPLY: u16 = 0x042D;
pub const PASSKEY_NEGATIVE_REPLY: u16 = 0x042F;
pub const OOB_NEGATIVE_REPLY: u16 = 0x0433;
pub const IO_CAPABILITY_NEGATIVE_REPLY: u16 = 0x0434;
// Link policy.
pub const WRITE_DEFAULT_LINK_POLICY: u16 = 0x080F;
// The controller and its baseband.
pub const SET_EVENT_MASK: u16 = 0x0C01;
pub const RESET: u16 = 0x0C03;
pub const WRITE_LOCAL_NAME: u16 = 0x0C13;
pub const WRITE_SCAN_ENABLE: u16 = 0x0C1A;
pub const WRITE_CLASS_OF_DEVICE: u16 = 0x0C24;
pub const WRITE_INQUIRY_MODE: u16 = 0x0C45;
pub const WRITE_SIMPLE_PAIRING_MODE: u16 = 0x0C56;
pub const WRITE_LE_HOST_SUPPORT: u16 = 0x0C6D;
pub const WRITE_SECURE_CONNECTIONS_SUPPORT: u16 = 0x0C7A;
// What it is.
pub const READ_LOCAL_VERSION: u16 = 0x1001;
pub const READ_LOCAL_FEATURES: u16 = 0x1003;
pub const READ_LOCAL_EXTENDED_FEATURES: u16 = 0x1004;
pub const READ_BUFFER_SIZE: u16 = 0x1005;
pub const READ_BD_ADDR: u16 = 0x1009;
// Status.
pub const READ_ENCRYPTION_KEY_SIZE: u16 = 0x1408;
// Low Energy.
pub const LE_SET_EVENT_MASK: u16 = 0x2001;
pub const LE_READ_BUFFER_SIZE: u16 = 0x2002;
pub const LE_SET_RANDOM_ADDRESS: u16 = 0x2005;
pub const LE_SET_SCAN_PARAMETERS: u16 = 0x200B;
pub const LE_SET_SCAN_ENABLE: u16 = 0x200C;
pub const LE_CREATE_CONNECTION: u16 = 0x200D;
pub const LE_CREATE_CONNECTION_CANCEL: u16 = 0x200E;
pub const LE_CONNECTION_UPDATE: u16 = 0x2013;
pub const LE_ENABLE_ENCRYPTION: u16 = 0x2019;
pub const LE_KEY_NEGATIVE_REPLY: u16 = 0x201B;

// Events: their codes.
pub const INQUIRY_COMPLETE: u8 = 0x01;
pub const INQUIRY_RESULT: u8 = 0x02;
pub const CONNECTION_COMPLETE: u8 = 0x03;
pub const CONNECTION_REQUEST: u8 = 0x04;
pub const DISCONNECTION_COMPLETE: u8 = 0x05;
pub const AUTHENTICATION_COMPLETE: u8 = 0x06;
pub const REMOTE_NAME_COMPLETE: u8 = 0x07;
pub const ENCRYPTION_CHANGE: u8 = 0x08;
pub const COMMAND_COMPLETE: u8 = 0x0E;
pub const COMMAND_STATUS: u8 = 0x0F;
pub const HARDWARE_ERROR: u8 = 0x10;
pub const COMPLETED_PACKETS: u8 = 0x13;
pub const PIN_CODE_REQUEST: u8 = 0x16;
pub const LINK_KEY_REQUEST: u8 = 0x17;
pub const LINK_KEY_NOTIFICATION: u8 = 0x18;
pub const INQUIRY_RESULT_RSSI: u8 = 0x22;
pub const EXTENDED_INQUIRY_RESULT: u8 = 0x2F;
pub const ENCRYPTION_KEY_REFRESH: u8 = 0x30;
pub const IO_CAPABILITY_REQUEST: u8 = 0x31;
pub const IO_CAPABILITY_RESPONSE: u8 = 0x32;
pub const CONFIRMATION_REQUEST: u8 = 0x33;
pub const PASSKEY_REQUEST: u8 = 0x34;
pub const OOB_REQUEST: u8 = 0x35;
pub const SIMPLE_PAIRING_COMPLETE: u8 = 0x36;
pub const PASSKEY_NOTIFICATION: u8 = 0x3B;
pub const KEYPRESS_NOTIFICATION: u8 = 0x3C;
pub const LE_META: u8 = 0x3E;
pub const VENDOR: u8 = 0xFF;

// Low Energy events, inside [`LE_META`].
pub const LE_CONNECTION_COMPLETE: u8 = 0x01;
pub const LE_ADVERTISING_REPORT: u8 = 0x02;
pub const LE_CONNECTION_UPDATED: u8 = 0x03;
pub const LE_KEY_REQUEST: u8 = 0x05;

/// The events Genesis asks for (those always sent aside): what
/// [`SET_EVENT_MASK`] is given.
const WANTED: [u8; 24] = [
    INQUIRY_COMPLETE, INQUIRY_RESULT, CONNECTION_COMPLETE, CONNECTION_REQUEST, DISCONNECTION_COMPLETE, AUTHENTICATION_COMPLETE,
    REMOTE_NAME_COMPLETE, ENCRYPTION_CHANGE, HARDWARE_ERROR, PIN_CODE_REQUEST, LINK_KEY_REQUEST, LINK_KEY_NOTIFICATION,
    INQUIRY_RESULT_RSSI, EXTENDED_INQUIRY_RESULT, ENCRYPTION_KEY_REFRESH, IO_CAPABILITY_REQUEST, IO_CAPABILITY_RESPONSE,
    CONFIRMATION_REQUEST, PASSKEY_REQUEST, OOB_REQUEST, SIMPLE_PAIRING_COMPLETE, PASSKEY_NOTIFICATION, KEYPRESS_NOTIFICATION, LE_META,
];

/// The event mask's parameters: event N is bit N - 1.
pub fn event_mask() -> [u8; 8] {
    WANTED.iter().fold(0u64, |mask, &code| mask | 1 << (code - 1)).to_le_bytes()
}

/// The Low Energy event mask's, the same way.
pub fn le_event_mask() -> [u8; 8] {
    [LE_CONNECTION_COMPLETE, LE_ADVERTISING_REPORT, LE_CONNECTION_UPDATED, LE_KEY_REQUEST].iter().fold(0u64, |mask, &code| mask | 1 << (code - 1)).to_le_bytes()
}

/// A command packet: the opcode, the parameters' length, the parameters.
pub fn command(opcode: u16, parameters: &[u8]) -> Vec<u8> {
    let mut packet = Vec::with_capacity(3 + parameters.len());
    packet.extend_from_slice(&opcode.to_le_bytes());
    packet.push(parameters.len().min(255) as u8);
    packet.extend_from_slice(&parameters[..parameters.len().min(255)]);
    packet
}

/// What an error code (volume 1, part F) means, for those that come up.
pub fn error_name(code: u8) -> &'static str {
    match code {
        0x02 | 0x3E => "the connection didn't come up",
        0x04 => "it didn't answer",
        0x05 => "the keys didn't match",
        0x06 => "it no longer has its key for this PC",
        0x08 => "it went out of reach",
        0x0B => "it's connected already",
        0x0C => "the controller can't do that now",
        0x0D | 0x0E | 0x0F => "it turned the connection down",
        0x10 => "it didn't take the connection in time",
        0x13 | 0x14 | 0x15 => "it ended the connection",
        0x16 => "this PC ended the connection",
        0x18 => "it doesn't take pairing now",
        0x22 => "it stopped answering",
        0x29 | 0x2F | 0x25 => "its encryption isn't good enough",
        0x37 => "it doesn't know this way of pairing",
        0x38 => "it's busy pairing with something else",
        0x3D => "an encrypted packet from it was wrong",
        _ => "the controller gave an error",
    }
}

/// A device an inquiry found.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InquiryResult {
    pub address: Address,
    /// How often it listens for connections (0 to 2), and its clock's
    /// offset: both make connecting to it quicker.
    pub repetition: u8,
    pub clock_offset: u16,
    /// Its class of device.
    pub class: u32,
    pub signal: Option<i8>,
    /// Its extended inquiry response: data records as in advertisements.
    pub data: Vec<u8>,
}

/// What a Low Energy device said about itself.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Advertisement {
    /// 0 and 1 can be connected to; 4 is an answer to a scan.
    pub kind: u8,
    pub random: bool,
    pub address: Address,
    pub data: Vec<u8>,
    pub signal: Option<i8>,
}

/// An event, as far as Genesis looks at it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Event {
    /// A command finished: how many more may be sent now, its opcode, and
    /// what it returned (its status first, for most).
    Complete { allowed: u8, opcode: u16, returned: Vec<u8> },
    /// A command was taken (status 0) or refused.
    Status { allowed: u8, opcode: u16, status: u8 },
    InquiryComplete { status: u8 },
    Inquired(Vec<InquiryResult>),
    /// `kind` 1 is an ACL link, the one for data.
    Connected { status: u8, handle: u16, address: Address, kind: u8 },
    ConnectionRequest { address: Address, class: u32, kind: u8 },
    Disconnected { status: u8, handle: u16, reason: u8 },
    Authenticated { status: u8, handle: u16 },
    Named { status: u8, address: Address, name: Vec<u8> },
    /// `mode` 0 is off; 1 E0 (or AES-CCM on Low Energy); 2 AES-CCM.
    Encryption { status: u8, handle: u16, mode: u8 },
    KeyRefreshed { status: u8, handle: u16 },
    HardwareError(u8),
    /// Data packets sent: how many, for each connection.
    Sent(Vec<(u16, u16)>),
    PinCodeRequest(Address),
    LinkKeyRequest(Address),
    LinkKey { address: Address, key: [u8; 16], kind: u8 },
    IoCapabilityRequest(Address),
    IoCapability { address: Address, capability: u8, requirements: u8 },
    ConfirmationRequest { address: Address, number: u32 },
    PasskeyRequest(Address),
    OobRequest(Address),
    PairingComplete { status: u8, address: Address },
    Passkey { address: Address, number: u32 },
    /// What was pressed on a device a passkey is being typed on.
    Keypress { address: Address, kind: u8 },
    /// `role` 0 when this PC is the central.
    LeConnected { status: u8, handle: u16, role: u8, random: bool, address: Address },
    Advertised(Vec<Advertisement>),
    LeKeyRequest { handle: u16 },
    /// The controller's own (Intel's say when firmware loaded and booted).
    Vendor(Vec<u8>),
    /// Any other: its code and parameters.
    Other(u8, Vec<u8>),
}

/// A signal's strength in dBm: 127 stands for "not known".
fn signal(byte: u8) -> Option<i8> {
    (byte as i8 != 127).then_some(byte as i8)
}

/// A connection handle: 12 bits (the rest is reserved).
fn handle(reader: &mut Reader) -> Option<u16> {
    reader.u16().map(|handle| handle & 0x0FFF)
}

/// Reads an event packet. One whose parameters are cut short is given as
/// [`Event::Other`]; `None` if it isn't whole.
pub fn event(packet: &[u8]) -> Option<Event> {
    let (&code, rest) = packet.split_first()?;
    let (&length, parameters) = rest.split_first()?;
    let parameters = parameters.get(..length as usize)?;
    Some(known(code, parameters).unwrap_or_else(|| Event::Other(code, parameters.to_vec())))
}

fn known(code: u8, parameters: &[u8]) -> Option<Event> {
    let mut r = Reader::new(parameters);
    let r = &mut r;
    Some(match code {
        COMMAND_COMPLETE => Event::Complete { allowed: r.u8()?, opcode: r.u16()?, returned: r.rest().to_vec() },
        COMMAND_STATUS => {
            let (status, allowed) = (r.u8()?, r.u8()?);
            Event::Status { allowed, opcode: r.u16()?, status }
        }
        INQUIRY_COMPLETE => Event::InquiryComplete { status: r.u8()? },
        INQUIRY_RESULT | INQUIRY_RESULT_RSSI | EXTENDED_INQUIRY_RESULT => {
            let mut results = Vec::new();
            for _ in 0..r.u8()? {
                let Some(result) = inquiry_result(code, r) else { break };
                results.push(result);
            }
            Event::Inquired(results)
        }
        CONNECTION_COMPLETE => Event::Connected { status: r.u8()?, handle: handle(r)?, address: r.address()?, kind: r.u8()? },
        CONNECTION_REQUEST => Event::ConnectionRequest { address: r.address()?, class: r.u24()?, kind: r.u8()? },
        DISCONNECTION_COMPLETE => Event::Disconnected { status: r.u8()?, handle: handle(r)?, reason: r.u8()? },
        AUTHENTICATION_COMPLETE => Event::Authenticated { status: r.u8()?, handle: handle(r)? },
        REMOTE_NAME_COMPLETE => Event::Named { status: r.u8()?, address: r.address()?, name: r.rest().to_vec() },
        ENCRYPTION_CHANGE => Event::Encryption { status: r.u8()?, handle: handle(r)?, mode: r.u8()? },
        ENCRYPTION_KEY_REFRESH => Event::KeyRefreshed { status: r.u8()?, handle: handle(r)? },
        HARDWARE_ERROR => Event::HardwareError(r.u8()?),
        COMPLETED_PACKETS => {
            let mut sent = Vec::new();
            for _ in 0..r.u8()? {
                let (Some(handle), Some(count)) = (handle(r), r.u16()) else { break };
                sent.push((handle, count));
            }
            Event::Sent(sent)
        }
        PIN_CODE_REQUEST => Event::PinCodeRequest(r.address()?),
        LINK_KEY_REQUEST => Event::LinkKeyRequest(r.address()?),
        LINK_KEY_NOTIFICATION => Event::LinkKey { address: r.address()?, key: r.array()?, kind: r.u8()? },
        IO_CAPABILITY_REQUEST => Event::IoCapabilityRequest(r.address()?),
        IO_CAPABILITY_RESPONSE => {
            let (address, capability, _oob) = (r.address()?, r.u8()?, r.u8()?);
            Event::IoCapability { address, capability, requirements: r.u8()? }
        }
        CONFIRMATION_REQUEST => Event::ConfirmationRequest { address: r.address()?, number: r.u32()? },
        PASSKEY_REQUEST => Event::PasskeyRequest(r.address()?),
        OOB_REQUEST => Event::OobRequest(r.address()?),
        SIMPLE_PAIRING_COMPLETE => Event::PairingComplete { status: r.u8()?, address: r.address()? },
        PASSKEY_NOTIFICATION => Event::Passkey { address: r.address()?, number: r.u32()? },
        KEYPRESS_NOTIFICATION => Event::Keypress { address: r.address()?, kind: r.u8()? },
        LE_META => match r.u8()? {
            LE_CONNECTION_COMPLETE => {
                let (status, handle, role, kind) = (r.u8()?, handle(r)?, r.u8()?, r.u8()?);
                Event::LeConnected { status, handle, role, random: kind & 1 != 0, address: r.address()? }
            }
            LE_ADVERTISING_REPORT => {
                let mut reports = Vec::new();
                for _ in 0..r.u8()? {
                    let Some(report) = advertisement(r) else { break };
                    reports.push(report);
                }
                Event::Advertised(reports)
            }
            LE_KEY_REQUEST => Event::LeKeyRequest { handle: handle(r)? },
            _ => return None,
        },
        VENDOR => Event::Vendor(parameters.to_vec()),
        _ => return None,
    })
}

/// One device in an inquiry result event: each of the three kinds has a
/// little more than the last.
fn inquiry_result(code: u8, r: &mut Reader) -> Option<InquiryResult> {
    let (address, repetition, _) = (r.address()?, r.u8()?, r.u8()?);
    if code == INQUIRY_RESULT {
        r.u8()?;
    }
    let (class, clock_offset) = (r.u24()?, r.u16()?);
    let signal = if code == INQUIRY_RESULT { None } else { signal(r.u8()?) };
    let data = if code == EXTENDED_INQUIRY_RESULT { r.rest().to_vec() } else { Vec::new() };
    Some(InquiryResult { address, repetition, clock_offset, class, signal, data })
}

fn advertisement(r: &mut Reader) -> Option<Advertisement> {
    let (kind, address_kind, address, length) = (r.u8()?, r.u8()?, r.address()?, r.u8()?);
    let data = r.take(length as usize)?.to_vec();
    Some(Advertisement { kind, random: address_kind & 1 != 0, address, data, signal: signal(r.u8()?) })
}

/// Puts events back together from the pieces USB brings them in (each a
/// packet of at most the endpoint's size); or data packets, whose length
/// is in another place.
#[derive(Default)]
pub struct Assembler {
    partial: Vec<u8>,
    data: bool,
}

impl Assembler {
    /// For events: a code, a length byte, that many bytes.
    pub const fn new() -> Assembler {
        Assembler { partial: Vec::new(), data: false }
    }

    /// For data packets: a connection handle, a 16-bit length, that many
    /// bytes.
    pub const fn for_data() -> Assembler {
        Assembler { partial: Vec::new(), data: true }
    }

    /// Adds a piece; returns the packets it finished.
    pub fn add(&mut self, piece: &[u8]) -> Vec<Vec<u8>> {
        self.partial.extend_from_slice(piece);
        let mut packets = Vec::new();
        loop {
            let whole = match (self.data, self.partial.as_slice()) {
                (false, [_, length, ..]) => 2 + *length as usize,
                (true, [_, _, low, high, ..]) => 4 + u16::from_le_bytes([*low, *high]) as usize,
                _ => break,
            };
            if self.partial.len() < whole {
                break;
            }
            packets.push(self.partial.drain(..whole).collect());
        }
        packets
    }

    /// Drops a half-received packet (after an error).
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
    let mut r = Reader::new(returned);
    if r.u8()? != 0 {
        return None;
    }
    Some(r.address()?.to_string())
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
        let Some(Event::Complete { allowed, opcode, returned }) = event(&packet) else { panic!() };
        assert_eq!((allowed, opcode), (1, READ_LOCAL_VERSION));
        let version = local_version(&returned).unwrap();
        assert_eq!(version, LocalVersion { hci: 12, hci_revision: 0x1234, lmp: 12, manufacturer: 2, lmp_subversion: 0x5678 });
        assert_eq!(version_name(version.hci), "5.3");
        assert_eq!(event(&[0x0F, 4, 0, 1, 0x01, 0xFC]), Some(Event::Status { allowed: 1, opcode: 0xFC01, status: 0 }));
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
        // Data: handle 1, a first piece, 5 bytes, split inside its header.
        let mut assembler = Assembler::for_data();
        assert!(assembler.add(&[0x01, 0x20, 5]).is_empty());
        assert_eq!(assembler.add(&[0, 1, 2, 3, 4, 5, 0x02]), [[0x01, 0x20, 5, 0, 1, 2, 3, 4, 5]]);
    }

    #[test]
    fn asks_for_the_events_it_reads() {
        // Bit N - 1 for event N (volume 4, part E, 7.3.1): inquiry complete
        // is bit 0, simple pairing complete 53, Low Energy's 61.
        let mask = u64::from_le_bytes(event_mask());
        for bit in [0, 1, 2, 3, 4, 5, 6, 7, 15, 21, 22, 23, 33, 46, 47, 48, 49, 50, 51, 52, 53, 58, 59, 61] {
            assert!(mask >> bit & 1 != 0, "bit {bit}");
        }
        assert_eq!(mask.count_ones(), 24);
        assert_eq!(u64::from_le_bytes(le_event_mask()), 0b10111);
    }

    #[test]
    fn events_from_devices() {
        let address = Address::parse("02:22:33:44:55:66").unwrap();
        // An inquiry result with RSSI: one device, scan repetition 1, a
        // keyboard's class, clock offset 0x1234, -60 dBm.
        let packet = [0x22, 15, 1, 0x66, 0x55, 0x44, 0x33, 0x22, 0x02, 1, 0, 0x40, 0x25, 0x00, 0x34, 0x12, 0xC4];
        let expected = InquiryResult { address, repetition: 1, clock_offset: 0x1234, class: 0x002540, signal: Some(-60), data: Vec::new() };
        assert_eq!(event(&packet), Some(Event::Inquired(alloc::vec![expected.clone()])));
        // The older kind, without a signal but with a reserved byte more.
        let packet = [0x02, 15, 1, 0x66, 0x55, 0x44, 0x33, 0x22, 0x02, 1, 0, 0, 0x40, 0x25, 0x00, 0x34, 0x12];
        assert_eq!(event(&packet), Some(Event::Inquired(alloc::vec![InquiryResult { signal: None, ..expected }])));
        // One that says it has three devices and has none.
        assert_eq!(event(&[0x22, 1, 3]), Some(Event::Inquired(Vec::new())));
        // An advertisement: connectable, a random address, 3 bytes of data.
        let packet = [0x3E, 15, 0x02, 1, 0x00, 0x01, 0x66, 0x55, 0x44, 0x33, 0x22, 0x02, 3, 2, 1, 6, 0xBF];
        let expected = Advertisement { kind: 0, random: true, address, data: alloc::vec![2, 1, 6], signal: Some(-65) };
        assert_eq!(event(&packet), Some(Event::Advertised(alloc::vec![expected])));
        // One whose data is said to be longer than the packet.
        let packet = [0x3E, 12, 0x02, 1, 0x00, 0x01, 0x66, 0x55, 0x44, 0x33, 0x22, 0x02, 31, 2];
        assert_eq!(event(&packet), Some(Event::Advertised(Vec::new())));
        assert_eq!(event(&[0x13, 9, 2, 0x01, 0x00, 2, 0, 0x02, 0x00, 1, 0]), Some(Event::Sent(alloc::vec![(1, 2), (2, 1)])));
        assert_eq!(event(&[0x05, 4, 0, 0x01, 0xF0, 0x13]), Some(Event::Disconnected { status: 0, handle: 1, reason: 0x13 }));
        assert_eq!(event(&[0x05, 2, 0, 1]), Some(Event::Other(0x05, alloc::vec![0, 1])));
    }
}
