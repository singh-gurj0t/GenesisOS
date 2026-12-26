//! Looks names up with the kernel's own FAT code (kernel/src/fat.rs:
//! `find_in` and `entries_in`, which compare a name where it is in its
//! folder, and `find_numbered`, which looks only at those with its number) and with the code from before (before.rs, which made every entry
//! of the folder, then took the first that matched), in many made-up
//! folders, and checks they always answer the same: the same entry or none,
//! with the same name, size, dates, first cluster and slots (where deleting,
//! renaming, moving and resizing then write).
//!
//! The folders: long names over one to twenty slots; short names with each
//! case flag; names that differ only in case; deleted slots before, inside
//! and after long names; long names left without their short entry, with
//! parts missing, out of order, repeated, or with the wrong checksum;
//! names past their end marker; non-ASCII names (accents, CJK, surrogate
//! pairs, lone surrogates) and short names with bytes over 127; the volume
//! label, "." and "..", names no file may have; a long name across a
//! cluster's end; full folders with no end marker; and random ones. Each is
//! asked for every name in it, the same in other cases, near misses, and
//! names it hasn't.

extern crate alloc;

#[path = "../../../kernel/src/block.rs"]
#[allow(dead_code)]
mod block;
#[path = "../../../kernel/src/fat.rs"]
#[allow(dead_code, unused_imports)]
mod fat;
mod before;

/// The kernel's locks (there, who waits lets other threads run).
mod sync {
    pub use spin::Mutex;
}
/// The clock, for files' dates (fat.rs asks it when it writes).
mod rtc {
    pub struct DateTime {
        pub year: u16,
        pub month: u8,
        pub day: u8,
        pub hour: u8,
        pub minute: u8,
        pub second: u8,
    }

    pub fn now() -> DateTime {
        DateTime { year: 2026, month: 12, day: 23, hour: 12, minute: 0, second: 0 }
    }
}

use before::Found;

const SLOT: usize = 32;
/// A cluster of a folder: 8 sectors.
const CLUSTER_SLOTS: usize = 8 * 512 / SLOT;

/// The same numbers every run.
struct Random(u64);

impl Random {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }

    fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }

    fn chance(&mut self, percent: usize) -> bool {
        self.below(100) < percent
    }

    fn pick<'a, T>(&mut self, from: &'a [T]) -> &'a T {
        &from[self.below(from.len())]
    }
}

/// A folder's slots, made one at a time.
#[derive(Default)]
struct Folder {
    bytes: Vec<u8>,
}

fn checksum(short: &[u8; 11]) -> u8 {
    short.iter().fold(0u8, |sum, &b| (sum >> 1 | sum << 7).wrapping_add(b))
}

impl Folder {
    fn slots(&self) -> usize {
        self.bytes.len() / SLOT
    }

    fn raw(&mut self, slot: [u8; SLOT]) {
        self.bytes.extend_from_slice(&slot);
    }

    /// A short entry: its 11 name bytes, attributes, case flags, first
    /// cluster, size, and a date and time.
    fn short(&mut self, name: [u8; 11], attributes: u8, case: u8, cluster: u32, size: u32, when: (u16, u16)) {
        let mut slot = [0u8; SLOT];
        slot[..11].copy_from_slice(&name);
        slot[11] = attributes;
        slot[12] = case;
        slot[20..22].copy_from_slice(&((cluster >> 16) as u16).to_le_bytes());
        slot[22..24].copy_from_slice(&when.1.to_le_bytes());
        slot[24..26].copy_from_slice(&when.0.to_le_bytes());
        slot[26..28].copy_from_slice(&(cluster as u16).to_le_bytes());
        slot[28..32].copy_from_slice(&size.to_le_bytes());
        self.raw(slot);
    }

    /// One long-name slot: part `part` (with the last flag if `last`) of
    /// `units` (13 of them, from `part`'s place).
    fn long_part(&mut self, units: &[u16], part: usize, last: bool, sum: u8) {
        const PLACES: [usize; 13] = [1, 3, 5, 7, 9, 14, 16, 18, 20, 22, 24, 28, 30];
        let mut slot = [0u8; SLOT];
        slot[0] = (part as u8 & 0x1F) | if last { 0x40 } else { 0 };
        slot[11] = 0x0F;
        slot[13] = sum;
        for (i, &at) in PLACES.iter().enumerate() {
            let unit = units.get((part.max(1) - 1) * 13 + i).copied().unwrap_or(0xFFFF);
            slot[at..at + 2].copy_from_slice(&unit.to_le_bytes());
        }
        self.raw(slot);
    }

    /// A long name as FAT keeps it (its end marker, then padding), its parts
    /// last first, as `order` says (None: as they should be).
    fn long(&mut self, name: &[u16], sum: u8, order: Option<Vec<(usize, bool)>>) {
        let mut units = name.to_vec();
        if units.len() % 13 != 0 {
            units.push(0);
        }
        let parts = units.len().div_ceil(13).max(1);
        let order = order.unwrap_or_else(|| (1..=parts).rev().map(|p| (p, p == parts)).collect());
        for (part, last) in order {
            self.long_part(&units, part, last, sum);
        }
    }

    fn deleted(&mut self, random: &mut Random) {
        let mut slot = [0u8; SLOT];
        for b in slot.iter_mut() {
            *b = random.next() as u8;
        }
        slot[0] = 0xE5;
        self.raw(slot);
    }

    fn end(&mut self) {
        self.raw([0u8; SLOT]);
    }
}

/// Short names (11 bytes, as on the disk) to make entries of.
fn short_name(random: &mut Random) -> [u8; 11] {
    const PLAIN: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789$%'-_@~`!(){}^#&";
    let mut name = [b' '; 11];
    let base = 1 + random.below(8);
    let extension = random.below(4);
    for i in 0..base {
        name[i] = *random.pick(PLAIN);
    }
    for i in 0..extension {
        name[8 + i] = *random.pick(PLAIN);
    }
    match random.below(12) {
        // Bytes over 127 (a code page's letters), a space inside, a dot
        // inside, a control character, lowercase on the disk, 0x05 first.
        0 => name[random.below(base)] = 0x80 + random.below(128) as u8,
        1 if base > 2 => name[1] = b' ',
        2 => name[random.below(base)] = b'.',
        3 => name[random.below(base)] = random.below(32) as u8 | 1,
        4 => name[random.below(base)] = b'a' + random.below(26) as u8,
        5 => name[0] = 0x05,
        _ => {}
    }
    name
}

/// Long names to make entries of, as UTF-16.
fn long_name(random: &mut Random) -> Vec<u16> {
    const PIECES: &[&str] = &[
        "Program Files", "readme", "README", "ReadMe", ".txt", ".TXT", "x86_64-windows", "Ünïcödé", "日本語のファイル", "😀",
        "a", "Z", " ", ".", "..", "-", "~1", "name with spaces", "x", "ÄÖÜ", "äöü", "ß", "İ", "ı", "Ω", "ω", "ﬁ", "0123456789",
    ];
    let mut text = String::new();
    let pieces = 1 + random.below(6);
    for _ in 0..pieces {
        text.push_str(random.pick(PIECES));
    }
    let mut units: Vec<u16> = text.encode_utf16().collect();
    match random.below(10) {
        // A lone surrogate, a control character, characters no file may
        // have, a name up to FAT's longest (and past it).
        0 => units.insert(random.below(units.len() + 1), 0xD800 + random.below(0x800) as u16),
        1 => units.insert(random.below(units.len() + 1), random.below(32) as u16),
        2 => units.insert(random.below(units.len() + 1), *random.pick(&[b'/' as u16, b'\\' as u16, b':' as u16, b'*' as u16, b'"' as u16])),
        3 => {
            while units.len() < 240 + random.below(30) {
                units.push(b'a' as u16 + random.below(26) as u16);
            }
        }
        _ => {}
    }
    units.truncate(255 + random.below(5));
    units
}

/// Adds a file or folder: its short entry, after a long name or not, in one
/// of the ways a disk may have it (well made or not).
fn add_entry(folder: &mut Folder, random: &mut Random) {
    let short = short_name(random);
    let attributes = *random.pick(&[0x20, 0x20, 0x10, 0x04, 0x24, 0x01, 0x02, 0x08, 0x28, 0x18]);
    let case = *random.pick(&[0, 0, 0x08, 0x10, 0x18]);
    let cluster = random.next() as u32;
    let size = random.next() as u32;
    let when = (random.next() as u16, random.next() as u16);
    if random.chance(65) {
        let name = long_name(random);
        let right = checksum(&short);
        let sum = if random.chance(90) { right } else { right.wrapping_add(1) };
        let units = name.len() + usize::from(name.len() % 13 != 0);
        let parts = units.div_ceil(13).max(1);
        let order = match random.below(14) {
            // Parts missing, out of order, repeated, numbered past the
            // name's length, a part 0, no "last" flag, two "last" flags.
            0 if parts > 1 => Some((2..=parts).rev().map(|p| (p, p == parts)).collect()),
            1 if parts > 1 => Some((1..=parts).map(|p| (p, p == parts)).collect()),
            2 => Some((1..=parts).rev().flat_map(|p| [(p, p == parts), (p, false)]).collect()),
            3 => Some((1..=parts + 1).rev().map(|p| (p, p == parts)).collect()),
            // (Part 0 with the last flag: a first byte of 0 would end the folder.)
            4 => Some((0..=parts).rev().map(|p| (p, p == parts || p == 0)).collect()),
            5 => Some((1..=parts).rev().map(|p| (p, false)).collect()),
            6 if parts > 1 => Some((1..=parts).rev().map(|p| (p, p == parts || p == 1)).collect()),
            _ => None,
        };
        folder.long(&name, sum, order);
        match random.below(12) {
            // The long name left without its short entry: a deleted slot,
            // another long name, the end, or nothing after it.
            0 => {
                folder.deleted(random);
                folder.short(short, attributes, case, cluster, size, when);
            }
            1 => add_entry(folder, random),
            // (An end here hides the rest of the folder: seldom.)
            2 if random.chance(5) => folder.end(),
            2 | 3 => {}
            // After it, a volume label, or "." / "..".
            4 => folder.short(*b"MYDISK     ", 0x08, 0, 0, 0, (0, 0)),
            5 => folder.short(*random.pick(&[*b".          ", *b"..         "]), 0x10, 0, cluster, 0, when),
            _ => folder.short(short, attributes, case, cluster, size, when),
        }
    } else {
        folder.short(short, attributes, case, cluster, size, when);
    }
}

/// A made-up folder: random entries among deleted slots, "." and "..", a
/// label, maybe an end and slots after it.
fn random_folder(random: &mut Random, entries: usize) -> Folder {
    let mut folder = Folder::default();
    if random.chance(50) {
        folder.short(*b".          ", 0x10, 0, 5, 0, (1, 2));
        folder.short(*b"..         ", 0x10, 0, 0, 0, (1, 2));
    }
    if random.chance(10) {
        folder.short(*b"LABEL      ", 0x08, 0, 0, 0, (0, 0));
    }
    for _ in 0..entries {
        if random.chance(10) {
            folder.deleted(random);
        }
        add_entry(&mut folder, random);
    }
    if random.chance(70) {
        folder.end();
        // What comes after the end isn't read.
        if random.chance(30) {
            add_entry(&mut folder, random);
        }
    }
    folder
}

/// A folder whose long names cross from one cluster into the next: each
/// starts a few slots before a cluster's end.
fn across_clusters(random: &mut Random) -> Folder {
    let mut folder = Folder::default();
    for cluster in 1..4 {
        while folder.slots() < cluster * CLUSTER_SLOTS - 1 - random.below(4) {
            folder.deleted(random);
        }
        let name: Vec<u16> = format!("A long name across cluster {cluster}'s end, of many slots.txt").encode_utf16().collect();
        let short = *b"ALONGN~1TXT";
        folder.long(&name, checksum(&short), None);
        folder.short(short, 0x20, 0, cluster as u32 + 10, 1234, (5, 6));
    }
    folder.end();
    folder
}

/// A full folder: no end, every slot used, a whole number of clusters.
fn full_folder(random: &mut Random) -> Folder {
    let mut folder = Folder::default();
    let wanted = CLUSTER_SLOTS * (1 + random.below(3));
    while folder.slots() < wanted {
        add_entry(&mut folder, random);
    }
    folder.bytes.truncate(wanted * SLOT);
    // (A long name cut short at the end is left as it is.)
    folder
}

/// Names that differ only in case, side by side, short and long.
fn same_but_case(random: &mut Random) -> Folder {
    let mut folder = Folder::default();
    for (i, name) in ["readme.txt", "README.TXT", "ReadMe.txt", "Ünïcode.txt", "üNÏCODE.TXT"].iter().enumerate() {
        let short = [*b"README  TXT", *b"README~1TXT", *b"README~2TXT", *b"NICODE~1TXT", *b"NICODE~2TXT"][i];
        if random.chance(50) || i > 0 {
            let units: Vec<u16> = name.encode_utf16().collect();
            folder.long(&units, checksum(&short), None);
        }
        folder.short(short, 0x20, *random.pick(&[0, 0x08, 0x10, 0x18]), i as u32 + 3, i as u32, (7, 8));
    }
    for case in [0, 0x08, 0x10, 0x18] {
        folder.short(*b"MIXED   TXT", 0x20, case, 40 + case as u32, 0, (0, 0));
    }
    folder.end();
    folder
}

/// The names to ask a folder for: each it has, in other cases, near misses,
/// and some it hasn't.
fn questions(found: &[Found], random: &mut Random) -> Vec<String> {
    let mut asked = vec![
        String::new(), ".".into(), "..".into(), "README.TXT".into(), "readme.txt".into(), "missing".into(), "ALONGN~1.TXT".into(),
        "MYDISK".into(), "LABEL".into(), "mixed.txt".into(), "\u{FFFD}".into(), "日本語のファイル".into(),
    ];
    for entry in found {
        let name = &entry.name;
        asked.push(name.clone());
        asked.push(name.to_ascii_uppercase());
        asked.push(name.to_ascii_lowercase());
        asked.push(name.chars().map(|c| if c.is_ascii_uppercase() { c.to_ascii_lowercase() } else { c.to_ascii_uppercase() }).collect());
        // Unicode's own case (which isn't FAT's): must not match both ways.
        asked.push(name.to_uppercase());
        asked.push(name.to_lowercase());
        asked.push(format!("{name} "));
        asked.push(format!("{name}."));
        asked.push(format!("{name}x"));
        let mut shorter = name.clone();
        shorter.pop();
        asked.push(shorter);
        if let Some((base, extension)) = name.rsplit_once('.') {
            asked.push(format!("{base}"));
            asked.push(format!("{base}.{extension}{extension}"));
        }
        if random.chance(20) {
            let mut changed: Vec<char> = name.chars().collect();
            if !changed.is_empty() {
                let at = random.below(changed.len());
                changed[at] = *random.pick(&['a', 'Z', 'é', '_', ' ', '\u{FFFD}']);
            }
            asked.push(changed.into_iter().collect());
        }
    }
    asked
}

fn same(new: &fat::Entry, old: &Found) -> bool {
    new.name == old.name
        && new.is_dir == old.is_dir
        && new.size == old.size
        && new.modified == old.modified
        && new.system == old.system
        && new.first_cluster == old.first_cluster
        && new.slots == old.slots
}

fn describe(entry: Option<&fat::Entry>) -> String {
    match entry {
        Some(e) => format!("{:?} (dir {}, size {}, {:?}, system {}, cluster {}, slots {:?})", e.name, e.is_dir, e.size, e.modified, e.system, e.first_cluster, e.slots),
        None => "none".into(),
    }
}

/// Asks `folder` for each name both ways; returns how many it asked.
fn check(kind: &str, number: usize, folder: &Folder, random: &mut Random, failures: &mut usize) -> usize {
    let bytes = &folder.bytes;
    let old_all = before::entries(bytes);
    let new_all = fat::entries_in(bytes);
    if old_all.len() != new_all.len() || old_all.iter().zip(&new_all).any(|(o, n)| !same(n, o)) {
        *failures += 1;
        eprintln!("{kind} folder {number}: its entries differ ({} before, {} now)", old_all.len(), new_all.len());
    }
    let asked = questions(&old_all, random);
    let numbers = fat::numbered(bytes);
    for name in &asked {
        let old = before::find_entry(bytes, name);
        // (Gone through, and by the names' numbers.)
        for (how, new) in [("now", fat::find_in(bytes, name)), ("by its number", fat::find_numbered(bytes, &numbers, name))] {
            let agree = match (&new, &old) {
                (None, None) => true,
                (Some(n), Some(o)) => same(n, o),
                _ => false,
            };
            if !agree {
                *failures += 1;
                if *failures <= 20 {
                    eprintln!("{kind} folder {number}, asked {name:?}: before {:?}, {how} {}", old, describe(new.as_ref()));
                }
            }
        }
    }
    asked.len()
}

fn main() {
    let mut random = Random(0x9E37_79B9_7F4A_7C15);
    let (mut folders, mut asked, mut found, mut failures) = (0, 0, 0, 0);
    let mut run = |kind: &str, count: usize, make: &mut dyn FnMut(&mut Random) -> Folder, random: &mut Random| {
        let (mut here, mut slots) = (0, 0);
        for number in 0..count {
            let folder = make(random);
            here += before::entries(&folder.bytes).len();
            slots += folder.slots();
            asked += check(kind, number, &folder, random, &mut failures);
            folders += 1;
        }
        println!("{kind}: {count} folders, {slots} slots, {here} entries");
        found += here;
    };
    run("across-clusters", 50, &mut across_clusters, &mut random);
    run("same-but-case", 200, &mut same_but_case, &mut random);
    run("full", 300, &mut full_folder, &mut random);
    run("small", 3000, &mut |r: &mut Random| {
        let entries = 1 + r.below(8);
        random_folder(r, entries)
    }, &mut random);
    run("big", 300, &mut |r: &mut Random| {
        let entries = 50 + r.below(400);
        random_folder(r, entries)
    }, &mut random);
    println!("{folders} folders, {found} entries in them, {asked} names asked: {failures} answers differ");
    if failures > 0 {
        println!("FAIL");
        std::process::exit(1);
    }
    println!("PASS");
}
