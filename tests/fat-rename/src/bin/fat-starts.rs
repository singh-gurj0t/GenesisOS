//! What files start with is kept in memory (kernel/src/fat.rs: `Start`), so
//! that asking how big a file is, or where a link points, reads the drive
//! only once. This holds the kernel's own FAT code to what's really on a
//! drive in memory: files are written whole, a piece at a time and on their
//! ends, changed where they are, deleted, renamed, moved and put in each
//! other's place, in an order drawn by lot, while all of them are read; and
//! after each step every file, read through the volume that did it and
//! through one opened just then, must hold what it should. Then the same
//! with other threads reading all the while, whose reads begin before a
//! change and end after it: what they saw then may be anything, but it
//! mustn't be kept.

extern crate alloc;

use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::SeqCst};

#[path = "../../../../kernel/src/block.rs"]
#[allow(dead_code)]
mod block;
#[path = "../drive.rs"]
#[allow(dead_code)]
mod drive;
#[path = "../../../../kernel/src/fat.rs"]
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
        DateTime { year: 2026, month: 12, day: 26, hour: 12, minute: 0, second: 0 }
    }
}

use block::BlockDevice;
use drive::{Drive, Fault, SECTORS, mount, read};
use fat::Volume;

/// The drive, counting what's read of it, and slow now and then (another
/// thread gets in between).
struct Counted {
    drive: Arc<Drive>,
    reads: AtomicUsize,
    slow: AtomicBool,
}

impl BlockDevice for Counted {
    fn sectors(&self) -> u64 {
        self.drive.sectors()
    }

    fn read(&self, lba: u64, buffer: &mut [u8]) -> block::Result<()> {
        let count = self.reads.fetch_add(1, SeqCst);
        self.drive.read(lba, buffer)?;
        if self.slow.load(SeqCst) && count % 3 == 0 {
            std::thread::sleep(std::time::Duration::from_micros(50));
        }
        Ok(())
    }

    fn write(&self, lba: u64, buffer: &[u8]) -> block::Result<()> {
        self.drive.write(lba, buffer)
    }

    fn flush(&self) -> block::Result<()> {
        self.drive.flush()
    }
}

/// The same numbers every run.
struct Random(u64);

impl Random {
    fn next(&mut self, below: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 % below as u64) as usize
    }
}

const FOLDERS: [&str; 3] = ["", "a/", "b/"];
const NAMES: usize = 8;

fn place(random: &mut Random) -> String {
    format!("{}file-{}", FOLDERS[random.next(FOLDERS.len())], random.next(NAMES))
}

/// Contents like no others.
fn contents(random: &mut Random, step: usize) -> Vec<u8> {
    let sizes = [0, 1, 15, 16, 23, 63, 64, 65, 200, 512, 4096, 5000, 20_000];
    let size = sizes[random.next(sizes.len())];
    format!("{step}:").bytes().cycle().take(size).collect()
}

/// Does one thing, to the volume and to what's expected of it.
fn step(volume: &Arc<Volume>, files: &mut BTreeMap<String, Vec<u8>>, random: &mut Random, number: usize) {
    let (path, other) = (place(random), place(random));
    match random.next(8) {
        0 | 1 => {
            let new = contents(random, number);
            volume.write(&path, &new).expect("it's written");
            files.insert(path, new);
        }
        2 if files.contains_key(&path) => {
            let (new, keep) = (contents(random, number), if random.next(2) == 0 { 0 } else { u64::MAX });
            let mut writer = volume.writer(&path, keep).expect("it's opened");
            writer.write(&new).expect("it's written");
            if random.next(4) == 0 {
                return; // given up: as it was
            }
            writer.finish().expect("it's finished");
            let file = files.get_mut(&path).unwrap();
            if keep == 0 {
                file.clear();
            }
            file.extend(new);
        }
        3 | 4 if files.get(&path).is_some_and(|file| !file.is_empty()) => {
            // Its first piece changed where it is, and it may get longer.
            let file = files.get_mut(&path).unwrap();
            let old = file.len();
            let mut new = file.clone();
            new.resize(old + random.next(2) * random.next(6000), 0);
            for (byte, mark) in new.iter_mut().take(fat::PIECE).zip(format!("changed {number} ").bytes().cycle()) {
                *byte = mark;
            }
            let read = |at: u64, piece: &mut [u8]| {
                for (i, byte) in piece.iter_mut().enumerate() {
                    *byte = new.get(at as usize + i).copied().unwrap_or(0);
                }
            };
            volume.change(&path, (old as u64, new.len() as u64), &[0], read).expect("it's changed");
            *file = new;
        }
        5 if files.contains_key(&path) => {
            volume.remove(&path).expect("it's deleted");
            files.remove(&path);
        }
        6 if files.contains_key(&path) && files.contains_key(&other) && path != other => {
            volume.replace(&path, &other, None).expect("it takes the other's place");
            let file = files.remove(&path).unwrap();
            files.insert(other, file);
        }
        7 if files.contains_key(&path) && !files.contains_key(&other) => {
            volume.move_entry(&path, &other).expect("it's moved");
            let file = files.remove(&path).unwrap();
            files.insert(other, file);
        }
        _ => {}
    }
}

/// How a file starts, read as `stat` and links are: a little of it, twice.
fn starts(volume: &Arc<Volume>, path: &str) -> Option<Vec<u8>> {
    let mut reader = volume.reader(path).ok()?;
    let mut start = vec![0; 16];
    let count = reader.read_at(0, &mut start).ok()?;
    start.truncate(count);
    let mut all = vec![0; reader.size().min(64) as usize];
    reader.read_at(0, &mut all).ok()?;
    assert!(all.starts_with(&start), "{path}: read twice, two ways");
    Some(all)
}

fn check(volume: &Arc<Volume>, files: &BTreeMap<String, Vec<u8>>, after: usize) {
    for folder in FOLDERS {
        for name in 0..NAMES {
            let path = format!("{folder}file-{name}");
            let wanted = files.get(&path);
            assert_eq!(starts(volume, &path), wanted.map(|file| file[..file.len().min(64)].to_vec()), "{path} after step {after}");
            assert_eq!(read(volume, &path).as_ref(), wanted, "all of {path} after step {after}");
        }
    }
}

fn main() {
    let drive = Drive::new(SECTORS, Arc::default(), Fault::None);
    fat::format(&(drive.clone() as Arc<dyn BlockDevice>), "TEST").expect("it's formatted");
    let counted = Arc::new(Counted { drive: drive.clone(), reads: AtomicUsize::new(0), slow: AtomicBool::new(false) });
    let volume = Arc::new(Volume::mount(counted.clone()).expect("the drive can be opened"));
    for folder in ["a", "b"] {
        volume.make_dir(folder).expect("a folder's made");
    }
    let (mut files, mut random) = (BTreeMap::new(), Random(0x9E37_79B9_7F4A_7C15));

    const STEPS: usize = 4000;
    for number in 0..STEPS {
        step(&volume, &mut files, &mut random, number);
        check(&volume, &files, number);
        if number % 100 == 0 {
            check(&mount(&drive), &files, number);
        }
    }
    println!("ok: {STEPS} steps, every file read after each");

    // Asked again, nothing's read.
    let before = counted.reads.load(SeqCst);
    for path in files.keys() {
        starts(&volume, path);
    }
    assert_eq!(counted.reads.load(SeqCst), before, "what was at hand was read again");
    println!("ok: what files start with isn't read twice");

    // The same, while others read.
    counted.slow.store(true, SeqCst);
    let over = Arc::new(AtomicBool::new(false));
    let readers: Vec<_> = (1..4)
        .map(|seed| {
            let (volume, over) = (volume.clone(), over.clone());
            std::thread::spawn(move || {
                let (mut random, mut count) = (Random(seed * 77_777), 0);
                while !over.load(SeqCst) {
                    let path = place(&mut random);
                    if let Ok(mut reader) = volume.reader(&path) {
                        let _ = reader.read_at(0, &mut [0; 16]);
                        count += 1;
                    }
                }
                count
            })
        })
        .collect();
    const BUSY: usize = 20_000;
    for number in STEPS..STEPS + BUSY {
        step(&volume, &mut files, &mut random, number);
        let path = place(&mut random);
        assert_eq!(starts(&volume, &path), files.get(&path).map(|file| file[..file.len().min(64)].to_vec()), "{path} after step {number}, while others read");
    }
    over.store(true, SeqCst);
    let reads: usize = readers.into_iter().map(|reader| reader.join().unwrap()).sum();
    check(&volume, &files, STEPS + BUSY);
    println!("ok: {BUSY} steps while others read {reads} times");
}
