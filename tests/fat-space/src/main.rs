//! Fills, frees and fills again drives in memory with the kernel's own FAT
//! code (kernel/src/fat.rs), and looks at the FAT itself after.
//!
//! - One small file saved over and over on a drive where a big one comes
//!   right after it: its own cluster is the only one to be free near the
//!   start, every other save, and the next free one is behind all the big
//!   file's. How many reads each save takes.
//! - Files written, replaced, added to and deleted at random on drives kept
//!   nearly full (FAT16 and FAT32), to the last cluster now and then: each
//!   file holds what was put in it, no cluster is in two files, none in use
//!   is marked free, none is lost, the drive's own count of free ones is
//!   right, and "the disk is full" is only said when it is. Reads fail now
//!   and then, too.
//!
//! It ends with a sum of what's on those drives: the same for the same
//! choice of clusters, to compare one version of the code with another.

extern crate alloc;

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

#[path = "../../../kernel/src/block.rs"]
#[allow(dead_code)]
mod block;
#[path = "../../../kernel/src/fat.rs"]
#[allow(dead_code, unused_imports)]
mod fat;

/// The kernel's locks (there, who waits lets other threads run).
mod sync {
    pub use spin::Mutex;
}
/// The clock, for files' dates.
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

use block::{BlockDevice, SECTOR_SIZE};
use fat::Volume;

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
}

/// A drive in memory, which counts what's read, and fails a read if asked.
struct Drive {
    data: Mutex<Vec<u8>>,
    reads: Mutex<u64>,
    /// How many reads from now one fails.
    failing: Mutex<Option<u64>>,
}

impl Drive {
    fn new(sectors: usize) -> Arc<Drive> {
        Arc::new(Drive { data: Mutex::new(vec![0; sectors * SECTOR_SIZE]), reads: Mutex::new(0), failing: Mutex::new(None) })
    }
}

impl BlockDevice for Drive {
    fn sectors(&self) -> u64 {
        (self.data.lock().unwrap().len() / SECTOR_SIZE) as u64
    }

    fn read(&self, lba: u64, buffer: &mut [u8]) -> block::Result<()> {
        *self.reads.lock().unwrap() += 1;
        let mut failing = self.failing.lock().unwrap();
        match &mut *failing {
            Some(0) => {
                *failing = None;
                // (As a drive may: part of it was read over what was there.)
                let half = buffer.len() / 2;
                buffer[..half].fill(0);
                return Err("the drive failed");
            }
            Some(left) => *left -= 1,
            None => {}
        }
        let at = lba as usize * SECTOR_SIZE;
        buffer.copy_from_slice(&self.data.lock().unwrap()[at..at + buffer.len()]);
        Ok(())
    }

    fn write(&self, lba: u64, buffer: &[u8]) -> block::Result<()> {
        let at = lba as usize * SECTOR_SIZE;
        self.data.lock().unwrap()[at..at + buffer.len()].copy_from_slice(buffer);
        Ok(())
    }

    fn flush(&self) -> block::Result<()> {
        Ok(())
    }
}

/// An empty FAT16 filesystem of one-sector clusters (`fat::format` makes
/// FAT32 only).
fn format16(drive: &Drive, sectors: usize) {
    let mut boot = [0u8; SECTOR_SIZE];
    let fat_sectors = (sectors * 2).div_ceil(SECTOR_SIZE) as u16;
    boot[..3].copy_from_slice(&[0xEB, 0x3C, 0x90]);
    boot[11..13].copy_from_slice(&512u16.to_le_bytes());
    boot[13] = 1;
    boot[14..16].copy_from_slice(&1u16.to_le_bytes());
    boot[16] = 2;
    boot[17..19].copy_from_slice(&512u16.to_le_bytes());
    boot[19..21].copy_from_slice(&(sectors as u16).to_le_bytes());
    boot[21] = 0xF8;
    boot[22..24].copy_from_slice(&fat_sectors.to_le_bytes());
    boot[43..54].copy_from_slice(b"TEST       ");
    boot[510..].copy_from_slice(&[0x55, 0xAA]);
    drive.write(0, &boot).unwrap();
    let mut first = [0u8; SECTOR_SIZE];
    first[..4].copy_from_slice(&[0xF8, 0xFF, 0xFF, 0xFF]);
    drive.write(1, &first).unwrap();
    drive.write(1 + fat_sectors as u64, &first).unwrap();
}

/// The FAT, read here from the drive's bytes: where it starts, its entries,
/// and whether its two copies are the same.
struct Table {
    entries: Vec<u32>,
    clusters: usize,
    copies_agree: bool,
}

fn table(drive: &Drive) -> Table {
    let data = drive.data.lock().unwrap();
    let half = |at: usize| u16::from_le_bytes([data[at], data[at + 1]]) as usize;
    let whole = |at: usize| u32::from_le_bytes(data[at..at + 4].try_into().unwrap());
    let total = if half(19) != 0 { half(19) } else { whole(32) as usize };
    let fat16 = half(22) != 0;
    let fat_sectors = if fat16 { half(22) } else { whole(36) as usize };
    let start = half(14);
    let clusters = (total - start - 2 * fat_sectors - (half(17) * 32).div_ceil(SECTOR_SIZE)) / data[13] as usize;
    let copy = |which: usize| &data[(start + which * fat_sectors) * SECTOR_SIZE..(start + (which + 1) * fat_sectors) * SECTOR_SIZE];
    let entries = match fat16 {
        true => copy(0).chunks_exact(2).map(|e| u16::from_le_bytes([e[0], e[1]]) as u32).map(|e| if e >= 0xFFF8 { u32::MAX } else { e }).collect(),
        false => copy(0).chunks_exact(4).map(|e| u32::from_le_bytes(e.try_into().unwrap()) & 0x0FFF_FFFF).map(|e| if e >= 0x0FFF_FFF8 { u32::MAX } else { e }).collect(),
    };
    Table { entries, clusters, copies_agree: copy(0) == copy(1) }
}

fn read(volume: &Arc<Volume>, path: &str) -> Option<Vec<u8>> {
    let mut reader = volume.reader(path).ok()?;
    let mut data = vec![0; reader.size() as usize];
    let mut done = 0;
    while done < data.len() {
        match reader.read_at(done as u64, &mut data[done..]).ok()? {
            0 => return None,
            n => done += n,
        }
    }
    Some(data)
}

/// Every file as it should be, and the FAT too: what's wrong with it.
/// `lost` clusters may be in no file (a failed read may leave some).
fn wrong(drive: &Arc<Drive>, volume: &Arc<Volume>, files: &BTreeMap<String, Vec<u8>>, failed: bool) -> Option<String> {
    let table = table(drive);
    if !table.copies_agree {
        return Some(String::from("the FAT's two copies differ"));
    }
    let used: Vec<usize> = (2..table.clusters + 2).filter(|&c| table.entries[c] != 0).collect();
    // A cluster two others lead to is in two files.
    let mut led_to = vec![0u8; table.entries.len()];
    for &cluster in &used {
        let next = table.entries[cluster];
        if next != u32::MAX {
            if table.entries.get(next as usize).is_none_or(|&e| e == 0) {
                return Some(format!("cluster {cluster} leads to {next}, which is free"));
            }
            led_to[next as usize] += 1;
        }
    }
    if let Some(shared) = led_to.iter().position(|&n| n > 1) {
        return Some(format!("cluster {shared} is in two files"));
    }
    let cluster_bytes = volume.free_space().unwrap().0 as usize;
    // Chains: one a file (that isn't empty), and FAT32's top folder.
    let chains = used.iter().filter(|&&c| led_to[c] == 0).count();
    let should: usize = files.values().filter(|f| !f.is_empty()).count() + (drive.data.lock().unwrap()[22] == 0) as usize;
    if chains < should || (chains > should && !failed) {
        return Some(format!("{chains} chains of clusters for {should} files"));
    }
    let held: usize = files.values().map(|f| f.len().div_ceil(cluster_bytes)).sum();
    if !failed && used.len() > held + 40 {
        return Some(format!("{} clusters used by files that need {held}", used.len()));
    }
    let free = table.clusters - used.len();
    let (_, _, said) = volume.free_space().unwrap();
    if said as usize != free && !failed {
        return Some(format!("{said} clusters said to be free: {free} are"));
    }
    for (path, held) in files {
        if read(volume, path).as_ref() != Some(held) {
            return Some(format!("{path} doesn't hold what was put in it"));
        }
    }
    None
}

/// Saves a small file over and over, and says how many reads each took.
fn saves(problems: &mut Vec<String>) {
    // 512 MiB: 131,000 clusters in 1,024 sectors of FAT.
    let drive = Drive::new(1 << 20);
    fat::format(&(drive.clone() as Arc<dyn BlockDevice>), "TEST").unwrap();
    let volume = Arc::new(Volume::mount(drive.clone()).unwrap());
    volume.write("small.txt", b"one").unwrap();
    volume.write("big.bin", b"").unwrap();
    let mut big = volume.writer("big.bin", 0).unwrap();
    for _ in 0..460 {
        big.write(&vec![7; 1 << 20]).unwrap();
    }
    big.finish().unwrap();
    let (mut most, mut first) = (0, 0);
    let before = *drive.reads.lock().unwrap();
    for round in 0..200u32 {
        let start = *drive.reads.lock().unwrap();
        volume.write("small.txt", format!("round {round}").as_bytes()).unwrap();
        let took = *drive.reads.lock().unwrap() - start;
        // (The first few find the way past the big file.)
        if round < 4 {
            first = first.max(took);
        } else {
            most = most.max(took);
        }
    }
    let all = *drive.reads.lock().unwrap() - before;
    println!("a small file saved 200 times on a drive that's 90% full: {all} reads, at most {first} for one of the first four, {most} for one after");
    if most > 8 {
        problems.push(format!("a save took {most} reads"));
    }
    if read(&volume, "small.txt").as_deref() != Some(b"round 199") {
        problems.push(String::from("the small file isn't what was saved last"));
    }
}

/// Files at random on a drive kept nearly full.
fn churn(what: &str, drive: Arc<Drive>, steps: usize, faults: bool, seed: u64) -> Vec<String> {
    let mut problems = Vec::new();
    let mut volume = Arc::new(Volume::mount(drive.clone()).unwrap());
    let mut random = Random(seed);
    let mut files: BTreeMap<String, Vec<u8>> = BTreeMap::new();
    let (cluster, clusters, _) = volume.free_space().unwrap();
    let (cluster, clusters) = (cluster as usize, clusters as usize);
    let (mut fulls, mut failures, mut done) = (0, 0, 0);
    for step in 0..steps {
        let name = format!("F{}", random.below(120));
        // (Bigger ones while there's room, to keep it nearly full.)
        let held: usize = files.values().map(|f| f.len().div_ceil(cluster)).sum();
        let share = if held < clusters * 97 / 100 { clusters / 12 } else { clusters / 200 };
        let size = match random.below(6) {
            0 => 0,
            1 | 2 => random.below(cluster * 3) + 1,
            _ => random.below(cluster * share) + 1,
        };
        let content: Vec<u8> = (0..size).map(|i| (step + i / 7) as u8).collect();
        if faults && random.below(12) == 0 {
            *drive.failing.lock().unwrap() = Some(random.below(20) as u64);
        }
        let there = files.contains_key(&name);
        let old = files.get(&name).cloned().unwrap_or_default();
        let (result, after) = match random.below(10) {
            0..=2 if there => (volume.remove(&name), None),
            3..=5 if there => {
                // Added to, or cut and written on, as a program does.
                let keep = if random.below(2) == 0 { old.len() } else { random.below(old.len() + 1) };
                let mut now = old[..keep].to_vec();
                now.extend(&content);
                let result = volume.writer(&name, keep as u64).and_then(|mut writer| {
                    for piece in content.chunks(5000) {
                        writer.write(piece)?;
                    }
                    writer.finish()
                });
                (result, Some(now))
            }
            _ => (volume.write(&name, &content), Some(content)),
        };
        *drive.failing.lock().unwrap() = None;
        match result {
            Ok(()) => {
                done += 1;
                match after {
                    Some(now) => files.insert(name.clone(), now),
                    None => files.remove(&name),
                };
            }
            Err("the disk is full") => {
                fulls += 1;
                // It is: there's less room than it needed.
                let needs = after.map_or(0, |now| now.len().div_ceil(cluster) + 1);
                let free = table(&drive).entries[2..clusters + 2].iter().filter(|&&e| e == 0).count();
                if free > needs {
                    problems.push(format!("{what}, step {step}: said to be full with {free} free, and {needs} needed"));
                }
            }
            Err(_) if faults => {
                failures += 1;
                // Either is right, but it must be one of them. (What failed
                // may have left clusters in no file.)
                let now = read(&volume, &name);
                match now {
                    Some(data) if there && data == old => {}
                    Some(data) if after.as_ref() == Some(&data) => {
                        files.insert(name.clone(), data);
                    }
                    Some(data) if data.is_empty() && !there => {
                        files.insert(name.clone(), data);
                    }
                    None if !there || after.is_none() => {
                        files.remove(&name);
                    }
                    _ => problems.push(format!("{what}, step {step}: {name} is neither the old nor the new after a read failed")),
                }
            }
            Err(problem) => problems.push(format!("{what}, step {step}: {problem}")),
        }
        if step % 10 == 9 || step + 1 == steps {
            problems.extend(wrong(&drive, &volume, &files, faults).map(|p| format!("{what}, step {step}: {p}")));
        }
        if step % 500 == 499 {
            // Opened again: what's on it is all there is.
            volume = Arc::new(Volume::mount(drive.clone()).unwrap());
            problems.extend(wrong(&drive, &volume, &files, faults).map(|p| format!("{what}, opened again after step {step}: {p}")));
        }
        if problems.len() > 5 {
            break;
        }
    }
    let sum = drive.data.lock().unwrap().iter().fold(0xCBF2_9CE4_8422_2325u64, |sum, &b| (sum ^ b as u64).wrapping_mul(0x100_0000_01B3));
    println!("{what}: {done} of {steps} steps done, {fulls} times full, {failures} failed reads told of; what's on it: {sum:016x}");
    problems
}

fn main() {
    let mut problems = Vec::new();
    saves(&mut problems);
    for seed in [0x9E37_79B9_7F4A_7C15, 0xD1B5_4A32_D192_ED03] {
        for faults in [false, true] {
            let with = if faults { ", reads failing" } else { "" };
            let small = Drive::new(12_000);
            format16(&small, 12_000);
            problems.extend(churn(&format!("FAT16{with}"), small, 3000, faults, seed));
            let large = Drive::new(68_000);
            fat::format(&(large.clone() as Arc<dyn BlockDevice>), "TEST").unwrap();
            problems.extend(churn(&format!("FAT32{with}"), large, 1000, faults, seed));
        }
    }
    for problem in &problems {
        println!("WRONG: {problem}");
    }
    println!("{}", if problems.is_empty() { "PASS" } else { "FAIL" });
    std::process::exit(!problems.is_empty() as i32);
}
