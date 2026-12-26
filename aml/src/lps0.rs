//! The low-power S0 idle device (LPS0, ID PNP0D80): how an operating system
//! tells the firmware it's going into, and coming out of, "modern standby"
//! (S0ix, suspend-to-idle), as Linux's `drivers/acpi/x86/s2idle.c` does.
//!
//! Its `_DSM` takes a UUID (Intel's, or Microsoft's "platform agnostic"
//! one), a revision and a function number. Function 0 answers with a mask
//! of the functions it has; then, going to sleep: screen off (3), and
//! (Microsoft's) modern standby entry (7), then LPS0 entry (5); coming back:
//! LPS0 exit (6), (Microsoft's) "turn on display" (9) and modern standby
//! exit (8), then screen on (4). Intel's function 1 lists the devices that
//! must be in a low-power state for the platform to reach S0ix.

use alloc::string::String;
use alloc::vec::Vec;

use crate::Value;

/// Its device ID.
pub const ID: &str = "PNP0D80";

/// Intel's UUID (c4eb40a0-6cd2-11e2-bcfd-0800200c9a66) and Microsoft's
/// (11e00d56-ce64-47ce-837b-1f898f9aa461), as `ToUUID` lays them out.
pub const INTEL: [u8; 16] = [0xA0, 0x40, 0xEB, 0xC4, 0xD2, 0x6C, 0xE2, 0x11, 0xBC, 0xFD, 0x08, 0x00, 0x20, 0x0C, 0x9A, 0x66];
pub const MICROSOFT: [u8; 16] = [0x56, 0x0D, 0xE0, 0x11, 0x64, 0xCE, 0xCE, 0x47, 0x83, 0x7B, 0x1F, 0x89, 0x8F, 0x9A, 0xA4, 0x61];

/// Functions.
pub const CONSTRAINTS: u64 = 1;
pub const SCREEN_OFF: u64 = 3;
pub const SCREEN_ON: u64 = 4;
pub const ENTRY: u64 = 5;
pub const EXIT: u64 = 6;
pub const STANDBY_ENTRY: u64 = 7;
pub const STANDBY_EXIT: u64 = 8;
pub const DISPLAY_ON_INTENT: u64 = 9;

/// The `_DSM` arguments for `function` with `uuid` at `revision`.
pub fn arguments(uuid: &[u8; 16], revision: u64, function: u64) -> [Value; 4] {
    [Value::Buffer(uuid.to_vec()), Value::Integer(revision), Value::Integer(function), Value::Package(Vec::new())]
}

/// Function 0's answer as a mask of functions (bit n: function n), as Linux
/// reads it: a buffer of one to four bytes.
pub fn function_mask(answer: &Value) -> Option<u32> {
    match answer {
        Value::Buffer(bytes) if !bytes.is_empty() && bytes.len() <= 4 => Some(bytes.iter().rev().fold(0, |mask, &b| mask << 8 | b as u32)),
        _ => None,
    }
}

/// Going to sleep, in Linux's order (each made only if that UUID's mask
/// has it): screen off (Intel's, then Microsoft's), modern standby entry,
/// LPS0 entry (Microsoft's, then Intel's). Every call is made with
/// revision 1, as Linux does on Intel machines.
pub const ENTERING: [(&[u8; 16], u64); 5] = [(&INTEL, SCREEN_OFF), (&MICROSOFT, SCREEN_OFF), (&MICROSOFT, STANDBY_ENTRY), (&MICROSOFT, ENTRY), (&INTEL, ENTRY)];

/// Coming back, in Linux's order: LPS0 exit (Intel's, then Microsoft's),
/// "turn on display", modern standby exit, screen on (Microsoft's, then
/// Intel's).
pub const LEAVING: [(&[u8; 16], u64); 6] =
    [(&INTEL, EXIT), (&MICROSOFT, EXIT), (&MICROSOFT, DISPLAY_ON_INTENT), (&MICROSOFT, STANDBY_EXIT), (&MICROSOFT, SCREEN_ON), (&INTEL, SCREEN_ON)];

/// Intel's function 1 answer: the enabled constraints, as (device path,
/// the shallowest D-state it may be in), as Linux's
/// `lpi_device_get_constraints` reads them.
pub fn constraints(answer: &Value) -> Vec<(String, u64)> {
    let mut list = Vec::new();
    for entry in answer.package().unwrap_or(&[]) {
        let (mut name, mut enabled, mut info) = (None, 0, None);
        for element in entry.package().unwrap_or(&[]) {
            match element {
                Value::Integer(v) => enabled = *v,
                Value::String(text) | Value::Path(text) => name = Some(text.clone()),
                Value::Package(items) => info = Some(items.as_slice()),
                _ => {}
            }
        }
        let (Some(name), Some(info)) = (name, info) else { continue };
        if enabled == 0 {
            continue;
        }
        // A revision, then packages of (an ID, the D-state).
        let state = info.iter().filter_map(|item| item.package()).filter(|p| p.len() >= 2).filter_map(|p| p[1].integer()).last();
        if let Some(state) = state {
            list.push((name, state));
        }
    }
    list
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn masks_and_constraints() {
        assert_eq!(function_mask(&Value::Buffer(alloc::vec![0x7F])), Some(0x7F));
        assert_eq!(function_mask(&Value::Buffer(alloc::vec![0xFF, 0x01])), Some(0x1FF));
        assert_eq!(function_mask(&Value::Buffer(Vec::new())), None);
        assert_eq!(function_mask(&Value::Integer(3)), None);
        let device = |name: &str, enabled: u64, state: u64| {
            Value::Package(alloc::vec![
                Value::String(String::from(name)),
                Value::Integer(enabled),
                Value::Package(alloc::vec![Value::Integer(0), Value::Package(alloc::vec![Value::Integer(0xFF), Value::Integer(state)])]),
            ])
        };
        let answer = Value::Package(alloc::vec![device("\\_SB.PC00.XHCI", 1, 3), device("\\_SB.PC00.SAT0", 0, 3), device("\\_SB.PC00.CNVW", 1, 3)]);
        assert_eq!(constraints(&answer), [(String::from("\\_SB.PC00.XHCI"), 3), (String::from("\\_SB.PC00.CNVW"), 3)]);
        let [uuid, revision, function, _] = arguments(&INTEL, 1, ENTRY);
        assert_eq!((uuid, revision, function), (Value::Buffer(INTEL.to_vec()), Value::Integer(1), Value::Integer(5)));
        assert_eq!(ENTERING.len(), 5);
        assert_eq!(LEAVING[0], (&INTEL, EXIT));
    }
}
