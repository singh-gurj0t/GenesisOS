//! Finding HID-over-I2C devices in the firmware's ACPI tables.
//!
//! The tables describe the hardware in AML, a bytecode meant to be run by an
//! interpreter. Genesis doesn't have one, so this looks through the bytes
//! instead: for devices that say they speak HID over I2C (compatible ID
//! `PNP0C50`), the I2C connections described inside them (address,
//! controller), and the numbers that hint at the rest. Firmware often fills
//! some in only when it runs (Intel's reference code stores the address into
//! a field called `BADR`, and the HID descriptor's register into `HID2`), so
//! those stores count too. The driver then tries the likely addresses and
//! registers until a device answers.

use alloc::string::String;
use alloc::vec::Vec;

/// A HID-over-I2C device found in the tables.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Device {
    /// Its ACPI name, such as `TPD0`.
    pub name: String,
    /// Its hardware ID, such as `ELAN0791`, if written out plainly.
    pub hardware_id: Option<String>,
    /// I2C addresses it may be at.
    pub addresses: Vec<u16>,
    /// The I2C controller's ACPI path, such as `\_SB.PC00.I2C0`.
    pub controller: Option<String>,
    /// Registers its HID descriptor may be at.
    pub registers: Vec<u16>,
}

/// The `_DSM` UUID whose function 1 gives the HID descriptor's register,
/// as its bytes appear in AML.
const HID_I2C_UUID: [u8; 16] = [0xF7, 0xF6, 0xDF, 0x3C, 0x67, 0x42, 0x55, 0x45, 0xAD, 0x05, 0xB3, 0x0A, 0x3D, 0x89, 0x38, 0xDE];

/// Every HID-over-I2C device in `tables` (the DSDT and SSDTs, headers and
/// all).
pub fn find(tables: &[&[u8]]) -> Vec<Device> {
    let mut found: Vec<Device> = Vec::new();
    for table in tables {
        let aml = table.get(36..).unwrap_or(&[]);
        let devices = devices(aml);
        for marker in markers(aml) {
            // The innermost device the marker is in.
            let Some(&(start, end, name)) = devices.iter().filter(|d| d.0 <= marker && marker < d.1).min_by_key(|d| d.1 - d.0) else { continue };
            let name = String::from(core::str::from_utf8(&name).unwrap_or("????"));
            if found.iter().any(|d| d.name == name) {
                continue;
            }
            found.push(describe(&aml[start..end], name));
        }
    }
    found
}

/// What's said about a device in its own bytes.
fn describe(aml: &[u8], name: String) -> Device {
    let mut device = Device { name, ..Device::default() };
    // An ID stored into _HID when the firmware runs beats the placeholder
    // it starts with (such as MSFT1234).
    let mut stored_id = None;
    let add = |list: &mut Vec<u16>, value: u64| {
        if value > 0 && value <= 0xFFFF && !list.contains(&(value as u16)) {
            list.push(value as u16);
        }
    };
    for at in 0..aml.len() {
        // Name (_HID, "ELAN0791")
        if aml[at..].starts_with(&[0x08, b'_', b'H', b'I', b'D', 0x0D]) && device.hardware_id.is_none() {
            device.hardware_id = string(aml, at + 6);
        }
        if let Some((address, controller)) = i2c_connection(aml, at) {
            add(&mut device.addresses, address as u64);
            if device.controller.is_none() {
                device.controller = controller.filter(|c| c != "NULL");
            }
        }
        // Store ("ELAN0788", _HID)
        if aml[at..].starts_with(&[0x70, 0x0D])
            && stored_id.is_none()
            && let Some(id) = string(aml, at + 2)
            && aml[at + 3 + id.len()..].starts_with(b"_HID")
        {
            stored_id = Some(id);
        }
        // Store (number, BADR) or Store (number, HID2); Name (HID2, number).
        if aml[at] == 0x70
            && let Some((value, used)) = integer(aml, at + 1)
        {
            match aml.get(at + 1 + used..at + 5 + used) {
                Some(b"BADR") => add(&mut device.addresses, value),
                Some(b"HID2") => add(&mut device.registers, value),
                _ => {}
            }
        }
        if aml[at..].starts_with(b"\x08HID2")
            && let Some((value, _)) = integer(aml, at + 5)
        {
            add(&mut device.registers, value);
        }
    }
    if stored_id.is_some() {
        device.hardware_id = stored_id;
    }
    // _DSM: the numbers it returns after the HID-over-I2C UUID.
    if let Some(uuid) = aml.windows(16).position(|w| w == HID_I2C_UUID) {
        for at in uuid + 16..aml.len() {
            if aml[at] == 0xA4
                && let Some((value, _)) = integer(aml, at + 1)
            {
                add(&mut device.registers, value);
            }
        }
    }
    device
}

/// Where devices are said to speak HID over I2C: their `PNP0C50` or
/// `ACPI0C50` IDs, as strings or as a compressed EISA ID.
fn markers(aml: &[u8]) -> Vec<usize> {
    const PATTERNS: [&[u8]; 3] = [b"\x0DPNP0C50\x00", b"\x0DACPI0C50\x00", &[0x0C, 0x41, 0xD0, 0x0C, 0x50]];
    (0..aml.len()).filter(|&at| PATTERNS.iter().any(|p| aml[at..].starts_with(p))).collect()
}

/// Every `Device` in `aml`: where it starts and ends, and its name.
fn devices(aml: &[u8]) -> Vec<(usize, usize, [u8; 4])> {
    let mut found = Vec::new();
    for at in 0..aml.len().saturating_sub(2) {
        if aml[at] != 0x5B || aml[at + 1] != 0x82 {
            continue;
        }
        let Some((length, used)) = package_length(aml, at + 2) else { continue };
        let end = at + 2 + length;
        if end > aml.len() || length < used + 4 {
            continue;
        }
        if let Some(name) = name(aml, at + 2 + used) {
            found.push((at, end, name));
        }
    }
    found
}

/// A package length: 1 to 4 bytes, the first one's top two bits saying how
/// many follow. Returns the length and the bytes it took.
fn package_length(aml: &[u8], at: usize) -> Option<(usize, usize)> {
    let lead = *aml.get(at)?;
    let more = (lead >> 6) as usize;
    if more == 0 {
        return Some(((lead & 0x3F) as usize, 1));
    }
    if lead & 0x30 != 0 {
        return None;
    }
    let mut length = (lead & 0x0F) as usize;
    for i in 0..more {
        length |= (*aml.get(at + 1 + i)? as usize) << (4 + 8 * i);
    }
    Some((length, 1 + more))
}

/// The last segment of a name string (after any `\` or `^` prefixes, or a
/// list of segments).
fn name(aml: &[u8], at: usize) -> Option<[u8; 4]> {
    let mut at = at;
    while matches!(aml.get(at), Some(b'\\' | b'^')) {
        at += 1;
    }
    let (count, start) = match *aml.get(at)? {
        0x2E => (2, at + 1),
        0x2F => (*aml.get(at + 1)? as usize, at + 2),
        _ => (1, at),
    };
    let last = start + count.checked_sub(1)? * 4;
    let segment: [u8; 4] = aml.get(last..last + 4)?.try_into().ok()?;
    let lead = segment[0].is_ascii_uppercase() || segment[0] == b'_';
    let rest = segment[1..].iter().all(|&c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == b'_');
    (lead && rest).then_some(segment)
}

/// A number: Zero, One, Ones, or a byte, word or double word.
fn integer(aml: &[u8], at: usize) -> Option<(u64, usize)> {
    Some(match *aml.get(at)? {
        0x00 => (0, 1),
        0x01 => (1, 1),
        0xFF => (u64::MAX, 1),
        0x0A => (*aml.get(at + 1)? as u64, 2),
        0x0B => (u16::from_le_bytes(aml.get(at + 1..at + 3)?.try_into().ok()?) as u64, 3),
        0x0C => (u32::from_le_bytes(aml.get(at + 1..at + 5)?.try_into().ok()?) as u64, 5),
        _ => return None,
    })
}

/// A string ending in a zero byte, if it's printable.
fn string(aml: &[u8], at: usize) -> Option<String> {
    let rest = aml.get(at..)?;
    let end = rest.iter().position(|&b| b == 0)?;
    let text = &rest[..end];
    (!text.is_empty() && text.len() < 64 && text.iter().all(|b| b.is_ascii_graphic()))
        .then(|| String::from(core::str::from_utf8(text).unwrap_or("")))
}

/// An I2C serial bus connection resource descriptor at `at`: the device's
/// address, and the controller's path.
fn i2c_connection(aml: &[u8], at: usize) -> Option<(u16, Option<String>)> {
    if *aml.get(at)? != 0x8E {
        return None;
    }
    let length = u16::from_le_bytes(aml.get(at + 1..at + 3)?.try_into().ok()?) as usize;
    let body = aml.get(at + 3..at + 3 + length)?;
    // Revision, source index, bus type (1 is I2C), flags, type flags (2),
    // type revision, type data length (2), speed (4), address (2).
    if length < 15 || !(1..=2).contains(&body[0]) || body[2] != 1 {
        return None;
    }
    let type_length = u16::from_le_bytes([body[7], body[8]]) as usize;
    let speed = u32::from_le_bytes(body[9..13].try_into().ok()?);
    let address = u16::from_le_bytes([body[13], body[14]]);
    if type_length < 6 || address > 0x3FF || !(speed == 0 || (10_000..=5_000_000).contains(&speed)) {
        return None;
    }
    let controller = body.get(9 + type_length..).and_then(|source| string(source, 0));
    Some((address, controller))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// AML for `Device (name) { contents }`.
    fn device(name: &[u8; 4], contents: &[u8]) -> Vec<u8> {
        let length = contents.len() + 4 + 2; // with a two-byte package length
        let mut aml = alloc::vec![0x5B, 0x82, 0x40 | (length & 0xF) as u8, (length >> 4) as u8];
        aml.extend_from_slice(name);
        aml.extend_from_slice(contents);
        aml
    }

    /// An I2cSerialBusV2 descriptor for `address` on `controller`.
    fn i2c(address: u16, controller: &str) -> Vec<u8> {
        let mut body = alloc::vec![2, 0, 1, 0, 0, 0, 1, 6, 0];
        body.extend_from_slice(&400_000u32.to_le_bytes());
        body.extend_from_slice(&address.to_le_bytes());
        body.extend_from_slice(controller.as_bytes());
        body.push(0);
        let mut descriptor = alloc::vec![0x8E];
        descriptor.extend_from_slice(&(body.len() as u16).to_le_bytes());
        descriptor.extend_from_slice(&body);
        descriptor
    }

    fn table(aml: &[u8]) -> Vec<u8> {
        let mut table = alloc::vec![0; 36];
        table[..4].copy_from_slice(b"SSDT");
        table.extend_from_slice(aml);
        table
    }

    #[test]
    fn finds_a_touchpad_written_out_plainly() {
        let mut contents = b"\x08_HID\x0DELAN0791\x00".to_vec();
        contents.extend_from_slice(&[0x08, b'_', b'C', b'I', b'D', 0x0C, 0x41, 0xD0, 0x0C, 0x50]); // EisaId ("PNP0C50")
        contents.extend_from_slice(b"\x08SBFB\x11");
        contents.extend_from_slice(&i2c(0x15, "\\_SB.PC00.I2C0"));
        contents.extend_from_slice(b"\x14_DSM");
        contents.extend_from_slice(&HID_I2C_UUID);
        contents.extend_from_slice(&[0xA4, 0x01]); // Return (One)
        let mut aml = device(b"KBD0", b"\x08_HID\x0DPNP0303\x00"); // not this one
        aml.extend(device(b"TPD0", &contents));

        let found = find(&[&table(&aml)]);
        assert_eq!(
            found,
            [Device {
                name: "TPD0".into(),
                hardware_id: Some("ELAN0791".into()),
                addresses: alloc::vec![0x15],
                controller: Some("\\_SB.PC00.I2C0".into()),
                registers: alloc::vec![1],
            }]
        );
    }

    #[test]
    fn finds_what_intel_reference_firmware_fills_in_later() {
        // The address is 0 until _INI stores one into BADR (and the HID
        // descriptor's register into HID2), depending on which pad it is.
        let mut contents = b"\x08_CID\x0DPNP0C50\x00\x08HID2\x00\x08SBFB\x11".to_vec();
        contents.extend_from_slice(&i2c(0, "NULL"));
        contents.extend_from_slice(b"\x70\x0A\x2CBADR\x70\x0A\x20HID2"); // Synaptics
        contents.extend_from_slice(b"\x70\x0A\x15BADR\x70\x01HID2"); // ELAN
        contents.extend_from_slice(b"\x08_HID\x0DMSFT1234\x00\x70\x0DELAN0788\x00_HID");
        let found = find(&[&table(&device(b"TPD0", &contents))]);
        assert_eq!(found[0].hardware_id.as_deref(), Some("ELAN0788"));
        assert_eq!(found[0].addresses, [0x2C, 0x15]);
        assert_eq!(found[0].registers, [0x20, 1]);
        assert_eq!(found[0].controller, None);
    }

    #[test]
    fn ignores_devices_that_arent_hid_over_i2c() {
        let mut contents = b"\x08_HID\x0DINT33D5\x00\x08SBFB\x11".to_vec();
        contents.extend_from_slice(&i2c(0x48, "\\_SB.PC00.I2C2"));
        assert!(find(&[&table(&device(b"SENS", &contents))]).is_empty());
    }
}
