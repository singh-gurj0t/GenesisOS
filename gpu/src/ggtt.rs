//! The GGTT, the GPU's global page table: one 8-byte entry per 4 KiB page of
//! GPU addresses (bits 45:12 the page's physical address, bit 0 present),
//! kept in stolen memory and reached through the second half of BAR0. The
//! display, the engines' status pages, rings and contexts are all reached
//! through it. i915's `gt/intel_ggtt.c`.

use alloc::format;
use alloc::string::String;

use crate::Hardware;

pub const PAGE: u64 = 4096;
/// Where the entries start in BAR0 (Gen8 on: the second half of 16 MiB).
pub const ENTRIES_IN_BAR0: u64 = 8 << 20;
pub const PRESENT: u64 = 1;
const ADDRESS: u64 = 0x3FFF_FFFF_F000;

/// Where in the GGTT the driver may look for room: from GPU address `from`
/// (above the aperture and what the firmware uses) up to `size`.
#[derive(Clone, Copy, Debug)]
pub struct Room {
    pub from: u64,
    pub size: u64,
}

/// How many bytes of GPU addresses the GGTT covers, from GMCH_CTRL (its
/// GGMS field, bits 7:6, says how many MiB of entries there are: 2^GGMS).
pub fn size(gmch_control: u16) -> u64 {
    match (gmch_control >> 6) & 3 {
        0 => 0,
        ggms => (1u64 << ggms << 20) / 8 * PAGE,
    }
}

/// How much stolen memory the firmware set aside, from GMCH_CTRL's GMS
/// field (bits 15:8): 32 MiB steps, or from 0xF0 on, 4 MiB ones.
pub fn stolen_size(gmch_control: u16) -> u64 {
    let gms = (gmch_control >> 8) as u64;
    if gms < 0xF0 { gms * (32 << 20) } else { (gms - 0xF0 + 1) * (4 << 20) }
}

/// The entry for the page at physical `address`.
pub fn entry(address: u64) -> u64 {
    address & ADDRESS | PRESENT
}

/// Whether `count` entries from `first` look unused: all the same, so not
/// mapping pages in a row (they're empty, or all point at one scratch
/// page). Returns the first entry that differs otherwise.
pub fn unused(hw: &mut impl Hardware, first: u32, count: u32) -> Result<u64, (u32, u64)> {
    let expected = hw.read_ggtt(first);
    for index in first + 1..first + count {
        let value = hw.read_ggtt(index);
        if value != expected {
            return Err((index, value));
        }
    }
    Ok(expected)
}

/// The first run of `count` unused entries at or above GPU address `from`,
/// below `size`, tried a megabyte apart.
pub fn find_unused(hw: &mut impl Hardware, from: u64, size: u64, count: u32) -> Option<u32> {
    let step = (1 << 20) / PAGE as u32;
    let mut first = from.div_ceil(1 << 20) as u32 * step;
    while (first as u64 + count as u64) * PAGE <= size {
        if unused(hw, first, count).is_ok() {
            return Some(first);
        }
        first += step;
    }
    None
}

/// A summary of what's mapped, from one entry per MiB of GPU addresses.
pub fn summary(hw: &mut impl Hardware, size: u64) -> String {
    let steps = (size >> 20) as u32;
    let per_step = (1 << 20) / PAGE as u32;
    let (mut present, mut highest) = (0, None);
    let mut values = alloc::collections::BTreeMap::new();
    for step in 0..steps {
        let value = hw.read_ggtt(step * per_step);
        *values.entry(value).or_insert(0u32) += 1;
        if value & PRESENT != 0 {
            present += 1;
            highest = Some(step);
        }
    }
    let common = values.iter().max_by_key(|(_, count)| **count).map(|(value, count)| (*value, *count));
    let common = match common {
        Some((value, count)) if count > steps / 2 => format!("; most say {value:#x} ({count})"),
        _ => String::new(),
    };
    match highest {
        Some(top) => format!("one entry per MiB read: {present} of {steps} present, the highest at {top} MiB{common}"),
        None => format!("one entry per MiB read: none of {steps} present{common}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sizes_from_gmch_control() {
        // GGMS 3 (8 MiB of entries: 4 GiB of addresses), GMS 2 (64 MiB).
        let gmch = 2 << 8 | 3 << 6;
        assert_eq!(size(gmch), 4 << 30);
        assert_eq!(stolen_size(gmch), 64 << 20);
        assert_eq!(stolen_size(0xF0 << 8), 4 << 20);
        assert_eq!(stolen_size(0xF3 << 8), 16 << 20);
        assert_eq!(size(0), 0);
    }

    #[test]
    fn entries() {
        assert_eq!(entry(0x1_2345_6000), 0x1_2345_6001);
        assert_eq!(entry(0x1_2345_6789), 0x1_2345_6001);
    }
}
