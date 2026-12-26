//! Intel's Bluetooth controllers, as Linux's `drivers/bluetooth/btintel.c`
//! starts them (the "TLV" generation: TyP, Solar, Magnetor and on; the
//! AX211's is a Solar, USB 8087:0033).
//!
//! The controller starts in its bootloader. Asked its version (0xFC05 with
//! 0xFF), it answers with type-length-value records: which chip it's on
//! (CNVi) and which radio (CNVR), which image it's running, its secure
//! boot engine, and so on; the CNVi and CNVR give the firmware file's name
//! (`ibt-0040-0041.sfi`, say). The file is Intel's signed headers and then
//! HCI commands; it's sent with "secure send" (0xFC09) in fragments: the
//! headers' parts (the CSS header, the public key, the signature), then
//! the commands, in pieces that end on a four-byte boundary. The
//! controller checks it and says so in a vendor event; then an Intel Reset
//! (0xFC01) with the boot address found in the file starts the firmware,
//! which says it's up in another vendor event. Last, the device
//! configuration file (`.ddc`) is sent a record at a time (0xFC8B).

use alloc::string::String;
use alloc::vec::Vec;

use crate::hci;

/// Commands.
pub const READ_VERSION: u16 = 0xFC05;
pub const SECURE_SEND: u16 = 0xFC09;
pub const RESET: u16 = 0xFC01;
pub const WRITE_DDC: u16 = 0xFC8B;
const WRITE_BOOT_PARAMS: u16 = 0xFC0E;

/// The image a controller is running.
pub const BOOTLOADER: u8 = 1;
pub const INTERMEDIATE_LOADER: u8 = 2;
pub const OPERATIONAL: u8 = 3;

/// Where the firmware file's parts are.
const RSA_HEADER: usize = 644;
const ECDSA_HEADER: usize = 320;
const CSS_VERSION_AT: usize = 8;
const RSA_VERSION: u32 = 0x0001_0000;
const ECDSA_VERSION: u32 = 0x0002_0000;

/// What a controller says about itself (the records Genesis uses).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Version {
    pub cnvi_top: u32,
    pub cnvr_top: u32,
    pub cnvi_bt: u32,
    pub cnvr_bt: u32,
    pub image: u8,
    pub build_type: u8,
    pub build_number: u32,
    pub timestamp: u16,
    pub secure_boot: u8,
    pub api_lock: u8,
    /// The firmware build the bootloader has (number, week, year).
    pub min_firmware: (u8, u8, u8),
    /// Its secure boot engine: 0 RSA, 1 ECDSA.
    pub sbe_type: u8,
    /// Its address, as its one-time-programmable memory has it.
    pub otp_address: Option<[u8; 6]>,
    pub firmware_id: String,
}

/// Reads the version command's return parameters: its status (0), then
/// type-length-value records.
pub fn version(returned: &[u8]) -> Option<Version> {
    let (&status, mut rest) = returned.split_first()?;
    if status != 0 {
        return None;
    }
    let mut version = Version::default();
    while rest.len() >= 2 {
        let (kind, length) = (rest[0], rest[1] as usize);
        let value = rest.get(2..2 + length)?;
        let word = || value.get(..4).map(|v| u32::from_le_bytes(v.try_into().unwrap()));
        let byte = || value.first().copied();
        match kind {
            0x10 => version.cnvi_top = word()?,
            0x11 => version.cnvr_top = word()?,
            0x12 => version.cnvi_bt = word()?,
            0x13 => version.cnvr_bt = word()?,
            0x1C => version.image = byte()?,
            0x1D => version.timestamp = u16::from_le_bytes([*value.first()?, *value.get(1)?]),
            0x1E => version.build_type = byte()?,
            0x1F => version.build_number = word()?,
            0x28 => version.secure_boot = byte()?,
            0x2B => version.api_lock = byte()?,
            0x2D if length >= 3 => version.min_firmware = (value[0], value[1], value[2]),
            0x2F => version.sbe_type = byte()?,
            0x30 if length >= 6 => version.otp_address = Some(value[..6].try_into().unwrap()),
            0x50 => version.firmware_id = String::from_utf8_lossy(value).trim_end_matches('\0').into(),
            _ => {}
        }
        rest = &rest[2 + length..];
    }
    Some(version)
}

impl Version {
    /// Its hardware variant (0x18 Solar, 0x19 Solar-F, ...).
    pub fn variant(&self) -> u8 {
        ((self.cnvi_bt >> 16) & 0x3F) as u8
    }

    pub fn variant_name(&self) -> &'static str {
        match self.variant() {
            0x17 => "TyP",
            0x18 => "Solar",
            0x19 => "Solar-F",
            0x1B => "Magnetor",
            0x1C => "Gale Peak",
            0x1D => "BlazarU",
            0x1E => "BlazarI",
            0x1F => "Scorpius Peak",
            _ => "an Intel controller Genesis doesn't know",
        }
    }

    /// Whether Genesis can start it: the variants whose firmware is sent
    /// as here (from TyP to Magnetor; later ones may need an "unlocker" or
    /// an intermediate loader first, which Genesis doesn't do yet).
    pub fn supported(&self) -> bool {
        matches!(self.variant(), 0x17 | 0x18 | 0x19 | 0x1B)
    }

    pub fn image_name(&self) -> &'static str {
        match self.image {
            BOOTLOADER => "its bootloader",
            INTERMEDIATE_LOADER => "its intermediate loader",
            OPERATIONAL => "its firmware",
            _ => "an image it didn't name",
        }
    }

    /// The firmware file it needs, with `suffix` ("sfi" for the firmware,
    /// "ddc" for its configuration), named as Linux names it: from its
    /// CNVi and CNVR (type and step each).
    pub fn file_name(&self, suffix: &str) -> String {
        let pack = |top: u32| ((((top & 0xFFF) << 4) | ((top >> 24) & 0xF)) as u16).swap_bytes();
        let (cnvi, cnvr) = (pack(self.cnvi_top), pack(self.cnvr_top));
        if self.variant() >= 0x1E {
            if self.image == BOOTLOADER {
                return alloc::format!("ibt-{cnvi:04x}-{cnvr:04x}-iml.{suffix}");
            }
            if !self.firmware_id.is_empty() {
                return alloc::format!("ibt-{cnvi:04x}-{cnvr:04x}-{}.{suffix}", self.firmware_id);
            }
        }
        alloc::format!("ibt-{cnvi:04x}-{cnvr:04x}.{suffix}")
    }
}

/// Sending a firmware file: the secure send commands (each a command
/// packet), the boot address and build the file holds.
#[derive(Debug, PartialEq, Eq)]
pub struct Download {
    pub commands: Vec<Vec<u8>>,
    pub boot_address: u32,
    /// The file's firmware build (number, week, year).
    pub build: (u8, u8, u8),
    pub bytes: usize,
}

impl Download {
    /// Whether the bootloader already has this build (Linux then doesn't
    /// send it, and only boots it).
    pub fn already_loaded(&self, version: &Version) -> bool {
        self.build == version.min_firmware
    }
}

/// Secure send of `data` as fragments of `kind` (0 the CSS header, 1
/// commands, 2 the signature, 3 the public key), 252 bytes at most each.
fn secure_send(commands: &mut Vec<Vec<u8>>, kind: u8, data: &[u8]) {
    for piece in data.chunks(252) {
        let mut parameters = Vec::with_capacity(1 + piece.len());
        parameters.push(kind);
        parameters.extend_from_slice(piece);
        commands.push(hci::command(SECURE_SEND, &parameters));
    }
}

/// How to send `file` (an `.sfi`) to a controller that said `version`, as
/// Linux's `btintel_download_fw_tlv` does for these variants: its RSA
/// headers (secure boot engine 0) or its ECDSA ones (1), then its commands
/// in four-byte-aligned fragments.
pub fn download(file: &[u8], version: &Version) -> Result<Download, &'static str> {
    if file.len() < RSA_HEADER + ECDSA_HEADER {
        return Err("the firmware file is too small");
    }
    let word = |at: usize| u32::from_le_bytes(file[at..at + 4].try_into().unwrap());
    if word(CSS_VERSION_AT) != RSA_VERSION {
        return Err("the firmware file's header isn't the kind expected (RSA first)");
    }
    if file[RSA_HEADER] != 0x06 || word(RSA_HEADER + CSS_VERSION_AT) != ECDSA_VERSION {
        return Err("the firmware file has no ECDSA header after its RSA one");
    }
    let mut commands = Vec::new();
    match version.sbe_type {
        0 => {
            secure_send(&mut commands, 0, &file[..128]);
            secure_send(&mut commands, 3, &file[128..384]);
            secure_send(&mut commands, 2, &file[388..644]);
        }
        1 => {
            let at = RSA_HEADER;
            secure_send(&mut commands, 0, &file[at..at + 128]);
            secure_send(&mut commands, 3, &file[at + 128..at + 224]);
            secure_send(&mut commands, 2, &file[at + 224..at + 320]);
        }
        _ => return Err("the controller has a secure boot engine Genesis doesn't know"),
    }
    // The commands, a fragment each time they end on four bytes (the file
    // has Intel's NOPs in it to make them).
    let payload = &file[RSA_HEADER + ECDSA_HEADER..];
    let (mut start, mut at) = (0, 0);
    let (mut boot_address, mut build) = (None, (0, 0, 0));
    while at < payload.len() {
        let header = payload.get(at..at + 3).ok_or("the firmware file ends inside a command")?;
        let opcode = u16::from_le_bytes([header[0], header[1]]);
        let parameters = payload.get(at + 3..at + 3 + header[2] as usize).ok_or("the firmware file ends inside a command")?;
        if opcode == WRITE_BOOT_PARAMS && parameters.len() >= 7 {
            boot_address = Some(u32::from_le_bytes(parameters[..4].try_into().unwrap()));
            build = (parameters[4], parameters[5], parameters[6]);
        }
        at += 3 + parameters.len();
        if (at - start) % 4 == 0 {
            secure_send(&mut commands, 1, &payload[start..at]);
            start = at;
        }
    }
    if start != at {
        return Err("the firmware file's commands don't end on a four-byte boundary");
    }
    let boot_address = boot_address.ok_or("the firmware file doesn't say where to start it")?;
    Ok(Download { commands, boot_address, build, bytes: file.len() })
}

/// Intel Reset's parameters: a soft reset into the firmware just loaded,
/// at `boot_address`.
pub fn reset(boot_address: u32) -> [u8; 8] {
    let mut parameters = [0x00, 0x01, 0x00, 0x01, 0, 0, 0, 0];
    parameters[4..].copy_from_slice(&boot_address.to_le_bytes());
    parameters
}

/// Intel's vendor events while starting.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VendorEvent {
    /// The firmware started.
    Bootup,
    /// The firmware file was checked: its result (0 is good).
    SecureSendResult(u8),
    Other(u8),
}

pub fn vendor_event(parameters: &[u8]) -> Option<VendorEvent> {
    Some(match *parameters.first()? {
        0x02 => VendorEvent::Bootup,
        0x06 => VendorEvent::SecureSendResult(*parameters.get(1)?),
        other => VendorEvent::Other(other),
    })
}

/// The device configuration file as commands: each record (its length,
/// a 16-bit ID, its value) sent as it is.
pub fn ddc_commands(file: &[u8]) -> Result<Vec<Vec<u8>>, &'static str> {
    let mut commands = Vec::new();
    let mut at = 0;
    while at < file.len() {
        let length = file[at] as usize + 1;
        if length < 3 || at + length > file.len() {
            return Err("the device configuration file has a broken record");
        }
        commands.push(hci::command(WRITE_DDC, &file[at..at + length]));
        at += length;
    }
    Ok(commands)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A version answer as an AX211's bootloader might give it.
    fn answer(sbe_type: u8) -> Vec<u8> {
        let mut bytes = alloc::vec![0u8];
        let mut record = |kind: u8, value: &[u8]| {
            bytes.push(kind);
            bytes.push(value.len() as u8);
            bytes.extend_from_slice(value);
        };
        record(0x10, &0x0000_0400u32.to_le_bytes());
        record(0x11, &0x0000_0410u32.to_le_bytes());
        record(0x12, &0x0019_3700u32.to_le_bytes());
        record(0x13, &0x0000_0000u32.to_le_bytes());
        record(0x1C, &[BOOTLOADER]);
        record(0x28, &[1]);
        record(0x2D, &[10, 20, 23]);
        record(0x2F, &[sbe_type]);
        record(0x30, &[0x66, 0x55, 0x44, 0x33, 0x22, 0x02]);
        record(0x99, &[1, 2, 3]);
        bytes
    }

    #[test]
    fn reads_the_version() {
        let version = version(&answer(1)).unwrap();
        assert_eq!((version.variant(), version.variant_name(), version.supported()), (0x19, "Solar-F", true));
        assert_eq!((version.image, version.image_name()), (BOOTLOADER, "its bootloader"));
        assert_eq!((version.min_firmware, version.sbe_type), ((10, 20, 23), 1));
        assert_eq!(version.file_name("sfi"), "ibt-0040-0041.sfi");
        assert_eq!(version.file_name("ddc"), "ibt-0040-0041.ddc");
        // A step in the CNVi top's bits 24-27.
        let stepped = Version { cnvi_top: 0x0200_0400, ..version.clone() };
        assert_eq!(stepped.file_name("sfi"), "ibt-0240-0041.sfi");
        // A refused command, and a record cut short.
        assert_eq!(super::version(&[0x12]), None);
        assert_eq!(super::version(&[0, 0x10, 4, 1, 2]), None);
    }

    /// A firmware file: an RSA header (version at 8), an ECDSA one (0x06
    /// first, its version at 8), then commands: Write Boot Params (10
    /// bytes) and a 6-byte NOP (16 together), then a 4-byte one.
    fn sfi() -> Vec<u8> {
        let mut file = alloc::vec![0u8; RSA_HEADER + ECDSA_HEADER];
        for (i, b) in file.iter_mut().enumerate() {
            *b = i as u8;
        }
        file[CSS_VERSION_AT..CSS_VERSION_AT + 4].copy_from_slice(&RSA_VERSION.to_le_bytes());
        file[RSA_HEADER] = 0x06;
        file[RSA_HEADER + CSS_VERSION_AT..RSA_HEADER + CSS_VERSION_AT + 4].copy_from_slice(&ECDSA_VERSION.to_le_bytes());
        file.extend_from_slice(&[0x0E, 0xFC, 7, 0x45, 0x23, 0x01, 0x00, 10, 20, 23]);
        file.extend_from_slice(&[0x02, 0xFC, 3, 0, 0, 0]);
        file.extend_from_slice(&[0x02, 0xFC, 1, 0]);
        file
    }

    #[test]
    fn plans_the_download() {
        let file = sfi();
        let ecdsa = download(&file, &version(&answer(1)).unwrap()).unwrap();
        assert_eq!((ecdsa.boot_address, ecdsa.build), (0x0001_2345, (10, 20, 23)));
        // The CSS header (128 bytes), the key (96), the signature (96),
        // then the commands in two fragments (16 and 4 bytes).
        let kinds: Vec<(u8, usize)> = ecdsa.commands.iter().map(|c| (c[3], c[2] as usize - 1)).collect();
        assert_eq!(kinds, [(0, 128), (3, 96), (2, 96), (1, 16), (1, 4)]);
        assert_eq!(&ecdsa.commands[0][..5], &[0x09, 0xFC, 129, 0, file[644]]);
        assert_eq!(&ecdsa.commands[3][4..], &file[964..980]);
        assert!(ecdsa.already_loaded(&version(&answer(1)).unwrap()));
        // RSA: 128, then 256 (252 + 4), then 256 (252 + 4).
        let rsa = download(&file, &version(&answer(0)).unwrap()).unwrap();
        let kinds: Vec<(u8, usize)> = rsa.commands.iter().map(|c| (c[3], c[2] as usize - 1)).collect();
        assert_eq!(kinds, [(0, 128), (3, 252), (3, 4), (2, 252), (2, 4), (1, 16), (1, 4)]);
        assert_eq!(&rsa.commands[1][4..], &file[128..380]);
        assert_eq!(&rsa.commands[3][4..], &file[388..640]);
        assert_eq!(&rsa.commands[5][4..], &file[964..980]);
        // Broken files.
        assert!(download(&file[..900], &version(&answer(1)).unwrap()).is_err());
        let mut unaligned = file.clone();
        unaligned.truncate(file.len() - 4);
        unaligned.extend_from_slice(&[0x02, 0xFC, 0]);
        assert!(download(&unaligned, &version(&answer(1)).unwrap()).is_err());
        assert_eq!(reset(0x0001_2345), [0, 1, 0, 1, 0x45, 0x23, 0x01, 0]);
        assert_eq!(vendor_event(&[0x06, 0, 0x09, 0xFC, 0]), Some(VendorEvent::SecureSendResult(0)));
        assert_eq!(vendor_event(&[0x02, 0, 1, 0, 0, 0, 0]), Some(VendorEvent::Bootup));
    }

    /// A file from firmware\ibt, when it's been downloaded.
    fn downloaded(name: &str) -> Option<Vec<u8>> {
        std::fs::read(std::format!("{}/../firmware/ibt/{name}", env!("CARGO_MANIFEST_DIR"))).ok()
    }

    #[test]
    fn the_ax211s_files() {
        // linux-firmware's, for the AX211 (Solar): both secure boot engines'
        // headers read, the commands end on four-byte boundaries, and the
        // file says where to start it.
        let Some(file) = downloaded("ibt-0040-0041.sfi") else { return };
        for engine in [0, 1] {
            let version = Version { sbe_type: engine, ..version(&answer(engine)).unwrap() };
            let plan = download(&file, &version).unwrap();
            assert_ne!(plan.boot_address, 0);
            assert!(plan.commands.iter().all(|c| c.len() <= 256 && c[..2] == [0x09, 0xFC]));
            std::println!("engine {engine}: {} commands, boot address {:#x}, build {:?}", plan.commands.len(), plan.boot_address, plan.build);
        }
        if let Some(ddc) = downloaded("ibt-0040-0041.ddc") {
            assert_eq!(ddc_commands(&ddc).unwrap().len(), 2);
        }
    }

    #[test]
    fn device_configuration() {
        // Two records: length 3 (ID 0x0101, one byte), length 4.
        let file = [3, 0x01, 0x01, 0x05, 4, 0x02, 0x01, 0x10, 0x20];
        let commands = ddc_commands(&file).unwrap();
        assert_eq!(commands, [alloc::vec![0x8B, 0xFC, 4, 3, 0x01, 0x01, 0x05], alloc::vec![0x8B, 0xFC, 5, 4, 0x02, 0x01, 0x10, 0x20]]);
        assert!(ddc_commands(&[5, 1, 1]).is_err());
    }
}
