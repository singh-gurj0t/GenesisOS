//! The FAT name lookup as it was before it compared names in place (the
//! kernel's fat.rs at the file-sharing commit): every entry of the folder
//! made, then the first whose name matches. Copied as it was, but taking the
//! folder's bytes and giving a plain `Found`, to compare against.

use std::ops::Range;

const ENTRY_SIZE: usize = 32;
const END_OF_DIRECTORY: u8 = 0x00;
const DELETED: u8 = 0xE5;
const LONG_NAME: u8 = 0x0F;
const SYSTEM: u8 = 0x04;
const VOLUME_LABEL: u8 = 0x08;
const DIRECTORY: u8 = 0x10;
const LAST_LONG_ENTRY: u8 = 0x40;
const CHARS_PER_LONG_ENTRY: usize = 13;
const LONG_NAME_CHARS: [usize; CHARS_PER_LONG_ENTRY] = [1, 3, 5, 7, 9, 14, 16, 18, 20, 22, 24, 28, 30];
const LOWERCASE_BASE: u8 = 1 << 3;
const LOWERCASE_EXTENSION: u8 = 1 << 4;

/// An entry as `Entry` has it: name, folder or not, size, date and time,
/// system, first cluster, slots.
#[derive(Clone, Debug, PartialEq)]
pub struct Found {
    pub name: String,
    pub is_dir: bool,
    pub size: u32,
    pub modified: (u16, u16),
    pub system: bool,
    pub first_cluster: u32,
    pub slots: Range<usize>,
}

fn u16_at(bytes: &[u8], offset: usize) -> u16 {
    u16::from_le_bytes([bytes[offset], bytes[offset + 1]])
}

fn u32_at(bytes: &[u8], offset: usize) -> u32 {
    u32::from_le_bytes(bytes[offset..offset + 4].try_into().unwrap())
}

fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 255
        && name != "."
        && name != ".."
        && !name.chars().any(|c| c.is_control() || "\\/:*?\"<>|".contains(c))
}

/// Reads every file and folder in a directory, skipping "." and "..".
pub fn entries(bytes: &[u8]) -> Vec<Found> {
    let mut found = Vec::new();
    let mut long_name: Vec<u16> = Vec::new();
    let mut long_start = None;
    for (index, slot) in bytes.chunks(ENTRY_SIZE).enumerate() {
        let offset = index * ENTRY_SIZE;
        match slot[0] {
            END_OF_DIRECTORY => break,
            DELETED => {
                long_start = None;
                continue;
            }
            _ => {}
        }
        let attributes = slot[11];
        if attributes == LONG_NAME {
            let part = (slot[0] & 0x1F) as usize;
            if slot[0] & LAST_LONG_ENTRY != 0 {
                long_name = vec![0; part * CHARS_PER_LONG_ENTRY];
                long_start = Some(offset);
            }
            if long_start.is_some() && (1..=long_name.len() / CHARS_PER_LONG_ENTRY).contains(&part) {
                for (j, &char_offset) in LONG_NAME_CHARS.iter().enumerate() {
                    long_name[(part - 1) * CHARS_PER_LONG_ENTRY + j] = u16_at(slot, char_offset);
                }
            }
            continue;
        }
        let start = long_start.take();
        if attributes & VOLUME_LABEL != 0 {
            continue;
        }
        let short = short_display_name(slot);
        if short == "." || short == ".." {
            continue;
        }
        let name = match start {
            Some(_) => {
                let len = long_name.iter().position(|&u| u == 0 || u == 0xFFFF).unwrap_or(long_name.len());
                String::from_utf16_lossy(&long_name[..len])
            }
            None => short,
        };
        // A name no file can really have ("..", "/data", empty) is a crafted
        // disk trying to reach outside the folder: skip it.
        if !valid_name(&name) {
            continue;
        }
        found.push(Found {
            name,
            is_dir: attributes & DIRECTORY != 0,
            size: u32_at(slot, 28),
            modified: (u16_at(slot, 24), u16_at(slot, 22)),
            system: attributes & (SYSTEM | DIRECTORY) == SYSTEM,
            first_cluster: (u16_at(slot, 20) as u32) << 16 | u16_at(slot, 26) as u32,
            slots: start.unwrap_or(offset)..offset + ENTRY_SIZE,
        });
    }
    found
}

/// Names are compared without regard to case, as on Windows.
pub fn find_entry(bytes: &[u8], name: &str) -> Option<Found> {
    entries(bytes).into_iter().find(|e| e.name.eq_ignore_ascii_case(name))
}

/// "README  TXT" becomes "README.TXT" (or "readme.txt" if flagged lowercase).
fn short_display_name(slot: &[u8]) -> String {
    let case = |bytes: &[u8], lowercase: bool| -> String {
        let text = String::from_utf8_lossy(bytes);
        let text = text.trim_end();
        if lowercase { text.to_ascii_lowercase() } else { String::from(text) }
    };
    let base = case(&slot[..8], slot[12] & LOWERCASE_BASE != 0);
    let extension = case(&slot[8..11], slot[12] & LOWERCASE_EXTENSION != 0);
    if extension.is_empty() { base } else { base + "." + &extension }
}
