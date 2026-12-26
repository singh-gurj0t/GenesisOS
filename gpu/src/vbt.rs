//! What the firmware says of the laptop's own panel: Intel's Video BIOS
//! Table (VBT), which it leaves in memory for the graphics driver, in or
//! near the "OpRegion" the chip's PCI configuration points to. Read as
//! i915's `display/intel_opregion.c` and `display/intel_bios.c` do, and only
//! for whether the panel may refresh itself (PSR), and how. Nothing in it is
//! trusted to be where it says.

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

/// The most the table may say it is long (they're about 8 KiB).
const LONGEST: usize = 256 << 10;

// The OpRegion.
const OPREGION_SIZE: usize = 8 << 10;
const VERSION: usize = 0x16;
const MAILBOXES: usize = 0x58;
const MAILBOX_ASLE: u32 = 1 << 2;
const MAILBOX_ASLE_EXTENSION: u32 = 1 << 4;
/// In mailbox 3 (ASLE): where else the table is, and how long.
const TABLE_ADDRESS: usize = 0x3BA;
const TABLE_SIZE: usize = 0x3C2;
const TABLE_HERE: usize = 0x400;
const ASLE_EXTENSION: usize = 0x1C00;

// The table's blocks.
const BLOCK_PSR: u8 = 9;
const BLOCK_DRIVER_FEATURES: u8 = 12;
const BLOCK_PANEL: u8 = 40;
const BLOCK_PANEL_POWER: u8 = 44;
const BLOCK_MIPI_SEQUENCE: u8 = 53;

/// How the panel wants to be asked to refresh itself.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SelfRefresh {
    /// The link to it stays on meanwhile.
    pub link_stays: bool,
    /// Pictures without a change before it begins.
    pub idle_frames: u8,
    /// How long it takes to wake, for each of the two training patterns:
    /// 0 500 us, 1 100 us, 2 2500 us, 3 none.
    pub first: u16,
    pub second: u16,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Vbt {
    pub version: u16,
    /// Which of its 16 panels the laptop has. `None`: whichever has the ID
    /// the panel itself says.
    pub panel: Option<u8>,
    /// Whether the panel may refresh itself. `None`: it depends on which it
    /// is.
    pub refreshes_itself: Option<bool>,
    pub how: Option<SelfRefresh>,
}

fn word(bytes: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_le_bytes(bytes.get(at..at.checked_add(2)?)?.try_into().ok()?))
}

fn dword(bytes: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes(bytes.get(at..at.checked_add(4)?)?.try_into().ok()?))
}

/// Finds the table and reads it. `address` is what the PCI configuration
/// says (ASLS), and `read` gives so many bytes of memory from a physical
/// address on.
pub fn find(address: u32, mut read: impl FnMut(u64, usize) -> Option<Vec<u8>>) -> Result<Vbt, String> {
    if address == 0 {
        return Err(String::from("the firmware left no table about the panel"));
    }
    let region = read(address as u64, OPREGION_SIZE).filter(|region| region.len() == OPREGION_SIZE).ok_or("its table can't be reached")?;
    if !region.starts_with(b"IntelGraphicsMem") {
        return Err(format!("there's no OpRegion at {address:#x}"));
    }
    let (minor, major) = (region[VERSION], region[VERSION + 1]);
    let mailboxes = dword(&region, MAILBOXES).unwrap_or(0);
    if major >= 2 && mailboxes & MAILBOX_ASLE != 0 {
        let place = dword(&region, TABLE_ADDRESS).unwrap_or(0) as u64 | (dword(&region, TABLE_ADDRESS + 4).unwrap_or(0) as u64) << 32;
        let size = dword(&region, TABLE_SIZE).unwrap_or(0) as usize;
        // (From version 2.1 on it's counted from the OpRegion.)
        let place = if major > 2 || minor >= 1 { place.checked_add(address as u64) } else { Some(place) }.filter(|_| place != 0);
        if let Some(place) = place
            && (1..=LONGEST).contains(&size)
            && place + size as u64 <= 1 << 32
            && let Some(vbt) = read(place, size).and_then(|table| parse(&table))
        {
            return Ok(vbt);
        }
    }
    let end = if mailboxes & MAILBOX_ASLE_EXTENSION != 0 { ASLE_EXTENSION } else { OPREGION_SIZE };
    parse(&region[TABLE_HERE..end]).ok_or_else(|| format!("the OpRegion (version {major}.{minor}) has no table that can be read"))
}

/// The block `wanted` of those from `blocks` on.
fn block(blocks: &[u8], from: usize, wanted: u8) -> Option<&[u8]> {
    let mut at = from;
    loop {
        let id = *blocks.get(at)?;
        let size = if id == BLOCK_MIPI_SEQUENCE && *blocks.get(at + 3)? >= 3 { dword(blocks, at + 4)? as usize } else { word(blocks, at + 1)? as usize };
        let data = blocks.get(at + 3..(at + 3).checked_add(size)?)?;
        if id == wanted {
            return Some(data);
        }
        at += 3 + size;
    }
}

/// Reads the table itself.
pub fn parse(table: &[u8]) -> Option<Vbt> {
    if !table.starts_with(b"$VBT") {
        return None;
    }
    let table = table.get(..word(table, 24)? as usize)?;
    let blocks = table.get(dword(table, 28)? as usize..)?;
    let (version, header, size) = (word(blocks, 16)?, word(blocks, 18)? as usize, word(blocks, 20)? as usize);
    let blocks = blocks.get(..size)?;

    let panel = *block(blocks, header, BLOCK_PANEL)?.first()?;
    let panel = match panel {
        0..=15 => Some(panel),
        0xFF => None,
        _ => return None,
    };
    let refreshes_itself = if version >= 228 {
        match (block(blocks, header, BLOCK_PANEL_POWER).and_then(|power| word(power, 24)), panel) {
            (None | Some(0), _) => Some(false),
            (Some(which), Some(panel)) => Some(which >> panel & 1 != 0),
            (Some(0xFFFF), None) => Some(true),
            (Some(_), None) => None,
        }
    } else {
        Some(block(blocks, header, BLOCK_DRIVER_FEATURES).and_then(|features| word(features, 17)).is_some_and(|flags| flags >> 9 & 1 != 0))
    };
    let how = panel.and_then(|panel| {
        let how = block(blocks, header, BLOCK_PSR)?;
        let at = panel as usize * 6;
        // (Before version 205 the times were in units of 100 us.)
        let time = |at: usize| Some(if version >= 205 { word(how, at)?.min(2) + (word(how, at)? == 3) as u16 } else { [3, 1, 0, 0, 0, 0].get(word(how, at)? as usize).copied().unwrap_or(2) });
        Some(SelfRefresh { link_stays: how.get(at)? & 1 != 0, idle_frames: how.get(at + 1)? & 0xF, first: time(at + 2)?, second: time(at + 4)? })
    });
    Some(Vbt { version, panel, refreshes_itself, how })
}

#[cfg(test)]
pub mod tests {
    use super::*;

    /// A table as a laptop's might be, `version` of it, for panel `panel`,
    /// with the PSR flags `psr`.
    pub fn table(version: u16, panel: u8, psr: u16) -> Vec<u8> {
        let mut blocks: Vec<(u8, Vec<u8>)> = Vec::from([(1, Vec::from([0; 5])), (BLOCK_PANEL, Vec::from([panel, 0xFF, 0, 0]))]);
        let mut features = Vec::from([0; 19]);
        features[18] = ((psr != 0) as u8) << 1;
        blocks.push((BLOCK_DRIVER_FEATURES, features));
        // (One whose size is elsewhere.)
        let mut sequence = Vec::from([3, 0, 0, 0, 0]);
        sequence.extend([7; 70_000 % 251]);
        let size = sequence.len() as u32;
        sequence[1..5].copy_from_slice(&size.to_le_bytes());
        blocks.push((BLOCK_MIPI_SEQUENCE, sequence));
        let mut power = Vec::from([0; 60]);
        power[24..26].copy_from_slice(&psr.to_le_bytes());
        blocks.push((BLOCK_PANEL_POWER, power));
        let mut how = Vec::from([0; 100]);
        for panel in 0..16 {
            how[panel * 6..panel * 6 + 6].copy_from_slice(&[(panel == 3) as u8, 0x17, 1, 0, 0, 0]);
        }
        blocks.push((BLOCK_PSR, how));

        let mut bdb = Vec::from(*b"BIOS_DATA_BLOCK ");
        bdb.extend(version.to_le_bytes());
        bdb.extend(22u16.to_le_bytes());
        bdb.extend([0; 2]);
        for (id, data) in blocks {
            bdb.push(id);
            // (Its size, but for the one that has that inside.)
            bdb.extend(if id == BLOCK_MIPI_SEQUENCE { [0; 2] } else { (data.len() as u16).to_le_bytes() });
            bdb.extend(data);
        }
        let size = bdb.len() as u16;
        bdb[20..22].copy_from_slice(&size.to_le_bytes());

        let mut table = Vec::from(*b"$VBT ALDERLAKE-P    ");
        table.extend(100u16.to_le_bytes());
        table.extend(48u16.to_le_bytes());
        table.extend((48 + size).to_le_bytes());
        table.extend([0; 2]);
        table.extend(48u32.to_le_bytes());
        table.extend([0; 16]);
        table.extend(bdb);
        table
    }

    /// An OpRegion of version `major`.`minor`, with `inside` in it.
    fn region(major: u8, minor: u8, inside: &[u8], place: u64, size: u32) -> Vec<u8> {
        let mut region = Vec::from([0; OPREGION_SIZE]);
        region[..16].copy_from_slice(b"IntelGraphicsMem");
        region[VERSION] = minor;
        region[VERSION + 1] = major;
        region[MAILBOXES] = 0b1_0101;
        region[TABLE_ADDRESS..TABLE_ADDRESS + 8].copy_from_slice(&place.to_le_bytes());
        region[TABLE_SIZE..TABLE_SIZE + 4].copy_from_slice(&size.to_le_bytes());
        region[TABLE_HERE..TABLE_HERE + inside.len()].copy_from_slice(inside);
        region
    }

    #[test]
    fn reads_what_the_firmware_says() {
        let vbt = parse(&table(250, 2, 1 << 2)).unwrap();
        let how = SelfRefresh { link_stays: false, idle_frames: 7, first: 1, second: 0 };
        assert_eq!(vbt, Vbt { version: 250, panel: Some(2), refreshes_itself: Some(true), how: Some(how) });
        assert_eq!(parse(&table(250, 3, 1 << 2)).unwrap(), Vbt { version: 250, panel: Some(3), refreshes_itself: Some(false), how: Some(SelfRefresh { link_stays: true, ..how }) });
        // Which panel it is, the panel itself says.
        for (psr, refreshes_itself) in [(0, Some(false)), (0xFFFF, Some(true)), (4, None)] {
            assert_eq!(parse(&table(250, 0xFF, psr)).unwrap(), Vbt { version: 250, panel: None, refreshes_itself, how: None });
        }
        // Older ones say it elsewhere, and the times otherwise.
        assert_eq!(parse(&table(200, 5, 1)).unwrap().refreshes_itself, Some(true));
        assert_eq!(parse(&table(200, 5, 1)).unwrap().how.unwrap(), SelfRefresh { second: 3, ..how });
        assert_eq!(parse(&table(250, 77, 0)), None);
    }

    #[test]
    fn finds_it_where_it_is() {
        let (here, there) = (table(250, 2, 0), table(250, 2, 4));
        let memory = |region: Vec<u8>, at: u64| {
            let there = there.clone();
            move |address: u64, size: usize| match address {
                0x7000_0000 => Some(region.clone()),
                _ if address == at => Some(there[..size].to_vec()),
                _ => panic!("nothing is at {address:#x}"),
            }
        };
        let size = there.len() as u32;
        let refreshes = |found: Result<Vbt, String>| found.unwrap().refreshes_itself.unwrap();
        // In the OpRegion, somewhere else, and so far behind it.
        assert!(!refreshes(find(0x7000_0000, memory(region(2, 1, &here, 0, 0), 0))));
        assert!(refreshes(find(0x7000_0000, memory(region(2, 0, &here, 0x6000_0000, size), 0x6000_0000))));
        assert!(refreshes(find(0x7000_0000, memory(region(2, 1, &here, 0x2000, size), 0x7000_2000))));
        // Nonsense isn't followed.
        for (place, size) in [(u64::MAX, 100), (1 << 40, 100), (0x2000, u32::MAX), (0x2000, LONGEST as u32 + 1), (0x2000, 0)] {
            assert!(!refreshes(find(0x7000_0000, memory(region(2, 1, &here, place, size), 0))));
        }
        // Nor what's in that place when the firmware doesn't use it.
        let mut unused = region(2, 1, &here, 0x2000, size);
        unused[MAILBOXES] = 0b1_0001;
        assert!(!refreshes(find(0x7000_0000, memory(unused, 0))));
        // A long one goes on where another mailbox would be, if there's none.
        let mut long = there.clone();
        long.resize(OPREGION_SIZE - TABLE_HERE, 0);
        let whole = (long.len() as u16).to_le_bytes();
        long[24..26].copy_from_slice(&whole);
        let mut without = region(2, 1, &long, 0, 0);
        without[MAILBOXES] = 0b101;
        assert!(refreshes(find(0x7000_0000, memory(without, 0))));
        assert!(find(0x7000_0000, memory(region(2, 1, &long, 0, 0), 0)).is_err());
        assert!(find(0, |_, _| None).unwrap_err().contains("left no table"));
        assert!(find(0x7000_0000, |_, _| None).unwrap_err().contains("can't be reached"));
        assert!(find(0x7000_0000, |_, size| Some(alloc::vec![0; size])).unwrap_err().contains("no OpRegion"));
        assert!(find(0x7000_0000, memory(region(2, 1, &[], 0, 0), 0)).unwrap_err().contains("no table that can be read"));
    }

    #[test]
    fn whatever_it_holds_nothing_breaks() {
        let good = table(250, 2, 4);
        for end in 0..good.len() {
            assert_eq!(parse(&good[..end]), None);
        }
        let mut state = 0x9E37_79B9_7F4A_7C15u64;
        for _ in 0..200_000 {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            let mut bad = good.clone();
            for n in 0..3 {
                let at = (state >> (n * 16)) as usize % if n == 0 { 80 } else { bad.len() };
                bad[at] = (state >> (n * 5 + 40)) as u8;
            }
            let _ = parse(&bad);
        }
    }
}
