//! The FAT filesystem (FAT16 and FAT32), which every operating system can
//! read and which EFI boot partitions use.
//!
//! A FAT volume is split into clusters of a few sectors each. The file
//! allocation table (the FAT) has one entry per cluster saying which cluster
//! comes next in the same file, so every file is a chain of clusters.
//! Directories are files of 32-byte entries. A file's long name is stored in
//! extra entries just before its short "8.3" entry.

use alloc::collections::BTreeMap;
use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec;
use alloc::vec::Vec;
use core::ops::Range;

use crate::block::{BlockDevice, SECTOR_SIZE};
use crate::sync::Mutex;

// (Said where it is for tests/fat-rename, which takes this file by its path.)
#[path = "fat/stream.rs"]
mod stream;
pub use stream::{Reader, Writer};
#[path = "fat/change.rs"]
mod change;
pub use change::{MOST as MOST_PIECES, NOTES, PIECE};

pub type Result<T> = core::result::Result<T, &'static str>;

const ENTRY_SIZE: usize = 32;
const END_OF_DIRECTORY: u8 = 0x00;
const DELETED: u8 = 0xE5;
const LONG_NAME: u8 = 0x0F;
const SYSTEM: u8 = 0x04;
const VOLUME_LABEL: u8 = 0x08;
const DIRECTORY: u8 = 0x10;
const ARCHIVE: u8 = 0x20;
const LAST_LONG_ENTRY: u8 = 0x40;
const CHARS_PER_LONG_ENTRY: usize = 13;
/// Where a long name entry keeps its 13 UTF-16 characters.
const LONG_NAME_CHARS: [usize; CHARS_PER_LONG_ENTRY] = [1, 3, 5, 7, 9, 14, 16, 18, 20, 22, 24, 28, 30];
/// Short-name flags saying the base name or extension is really lowercase.
const LOWERCASE_BASE: u8 = 1 << 3;
const LOWERCASE_EXTENSION: u8 = 1 << 4;
/// The date and time now, as FAT keeps them: the date's bits are the year
/// since 1980, the month and the day; the time's the hour, the minute and
/// the second halved.
fn now() -> (u16, u16) {
    let now = crate::rtc::now();
    let year = now.year.clamp(1980, 2107) - 1980;
    (year << 9 | (now.month as u16) << 5 | now.day as u16, (now.hour as u16) << 11 | (now.minute as u16) << 5 | now.second as u16 / 2)
}

const FREE: u32 = 0;
const FIRST_CLUSTER: u32 = 2;
/// The most a folder may hold: 2 MiB, 65,536 entries.
const MAX_FOLDER_BYTES: usize = 2 << 20;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Fat16,
    Fat32,
}

/// A file or folder.
#[derive(Clone)]
pub struct Entry {
    pub name: String,
    pub is_dir: bool,
    pub size: u32,
    /// When it was last changed: FAT's date and time (0 if never said).
    pub modified: (u16, u16),
    /// A file marked as the system's (FAT's "system" attribute): how a
    /// symbolic link is kept (see `fs::make_link`).
    pub system: bool,
    pub(crate) first_cluster: u32,
    /// Byte offsets in the parent directory of the entry's first slot (a
    /// long name part, if any) and of its short entry.
    pub(crate) slots: Range<usize>,
}

impl Entry {
    /// A folder that isn't stored in any filesystem, such as a mount point.
    pub fn folder(name: &str) -> Entry {
        Entry { name: String::from(name), is_dir: true, size: 0, modified: (0, 0), system: false, first_cluster: 0, slots: 0..0 }
    }

    /// When it was last changed, such as "29 Nov 2026 11:19".
    pub fn modified_text(&self) -> Option<String> {
        const MONTHS: [&str; 12] = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];
        let (date, time) = self.modified;
        let month = MONTHS.get(((date >> 5) & 0xF).checked_sub(1)? as usize)?;
        Some(alloc::format!("{} {month} {} {:02}:{:02}", date & 0x1F, 1980 + (date >> 9), time >> 11, (time >> 5) & 0x3F))
    }
}

/// Which directory: FAT16 keeps the root directory in a fixed area; all
/// other directories are cluster chains.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Dir {
    FixedRoot,
    Chain(u32),
}

/// A directory's raw contents, and the disk sector behind each 512 bytes.
#[derive(Clone)]
struct DirData {
    dir: Dir,
    bytes: Vec<u8>,
    sectors: Vec<u64>,
}

/// A directory kept, and where the names in it are.
struct Kept {
    data: DirData,
    /// A number made of each name (`name_number`) and where its slots
    /// start, in order: made once names have been looked for in it a few
    /// times (`LOOKS`) as it is.
    names: Vec<(u32, u32)>,
    looks: u32,
}

/// Finding a name in a directory goes through half of it, or all, if it
/// isn't there; numbering all its names takes about as long as this many.
const LOOKS: u32 = 4;

impl Kept {
    /// What `find_entry` says of it.
    fn find(&mut self, name: &str) -> Option<Entry> {
        let bytes = &self.data.bytes;
        if self.looks < LOOKS {
            self.looks += 1;
            return find_in(bytes, name);
        }
        if self.looks == LOOKS {
            self.looks += 1;
            self.names = numbered(bytes);
        }
        find_numbered(bytes, &self.names, name)
    }

    /// Whether what's called `name` in it is a folder, and its first
    /// cluster (its entry isn't made: a path has many folders on the way).
    fn folder(&mut self, name: &str) -> Option<(bool, u32)> {
        let what = |slot: &[u8]| (slot[11] & DIRECTORY != 0, entry_cluster(slot));
        if !valid_name(name) {
            return None;
        }
        let mut found = None;
        if self.looks <= LOOKS {
            return self.find(name).map(|entry| (entry.is_dir, entry.first_cluster));
        }
        each_numbered(&self.data.bytes, &self.names, name, |_, slot, _| {
            found = Some(what(slot));
            true
        });
        found
    }
}

pub struct Volume {
    device: Arc<dyn BlockDevice>,
    pub kind: Kind,
    sectors_per_cluster: u64,
    fat_start: u64,
    fat_sectors: u64,
    fat_count: u64,
    /// FAT16's root directory area: first sector and length.
    fixed_root: Option<(u64, u64)>,
    root_cluster: u32,
    data_start: u64,
    /// Number of data clusters; valid cluster numbers start at 2.
    clusters: u32,
    /// One operation at a time; also caches the FAT sector read last.
    state: Mutex<State>,
    /// Held while a file's changed where it is (see fat/change.rs): which
    /// one that failed for. No other is till that's been made good.
    changing: Mutex<Option<String>>,
    /// The volume's name ("GENESIS", say), or empty.
    pub label: String,
}

struct State {
    cached_sector: Option<u64>,
    cache: [u8; SECTOR_SIZE],
    /// The cached FAT sector has changes not written out yet
    /// (`flush_fat`).
    dirty: bool,
    /// Where to start looking for a free cluster.
    next_free: u32,
    /// The FAT's sectors that were seen to have no free cluster in them, a
    /// bit each: looking for one passes them by, unread, until a cluster in
    /// them is freed (`set_next_cluster`).
    full: Vec<u64>,
    /// How many clusters are free: counted the first time it's asked
    /// (`free_space`), kept up to date after.
    free: Option<u32>,
    /// The directories used last, as they are on the disk (kept up to date
    /// as they're written), the latest last: a path's folders are read
    /// from here rather than the disk each time (installing a program's
    /// thousands of files reads the same few folders over and over).
    dirs: Vec<Kept>,
    /// What files start with (see `Start`), by their first cluster: of those
    /// asked for last, till the cluster's free again or written over.
    starts: BTreeMap<u32, Start>,
    /// Counted up each time a cluster is freed or a file changed where it
    /// is: what was read of a file found before that isn't kept.
    changes: u64,
}

/// How many directories, and how many bytes of them, are kept.
const MAX_DIRS: usize = 64;
const MAX_DIR_BYTES: usize = 4 << 20;

/// The first bytes of a file. Whoever asks how big a file is reads them (a
/// sealed one's says so, and any may be sealed), and all of a symbolic
/// link's: listing a folder of programs read the drive over a thousand
/// times, one core at a time.
type Start = [u8; START];
const START: usize = 64;
/// How many files' starts are kept: some 400 KiB of them.
const MAX_STARTS: usize = 4096;

fn u16_at(bytes: &[u8], offset: usize) -> u16 {
    u16::from_le_bytes([bytes[offset], bytes[offset + 1]])
}

fn u32_at(bytes: &[u8], offset: usize) -> u32 {
    u32::from_le_bytes(bytes[offset..offset + 4].try_into().unwrap())
}

fn put_u16(bytes: &mut [u8], offset: usize, value: u16) {
    bytes[offset..offset + 2].copy_from_slice(&value.to_le_bytes());
}

fn put_u32(bytes: &mut [u8], offset: usize, value: u32) {
    bytes[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
}

/// Whether `sector` looks like the first sector of a FAT filesystem.
pub fn looks_like_fat(sector: &[u8]) -> bool {
    let jump = sector[0] == 0xEB || sector[0] == 0xE9;
    let sectors_per_cluster = sector[13];
    jump && u16_at(sector, 11) == SECTOR_SIZE as u16
        && sectors_per_cluster.is_power_of_two()
        && (1..=2).contains(&sector[16])
        && sector[510..512] == [0x55, 0xAA]
}

/// Splits "a/b/c" into ("a/b", "c").
fn split_parent(path: &str) -> (&str, &str) {
    let path = path.trim_matches('/');
    path.rsplit_once('/').unwrap_or(("", path))
}

fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 255
        && name != "."
        && name != ".."
        && !name.chars().any(|c| c.is_control() || "\\/:*?\"<>|".contains(c))
}

impl Volume {
    /// Opens the FAT filesystem on `device`.
    pub fn mount(device: Arc<dyn BlockDevice>) -> Result<Volume> {
        let mut boot = [0; SECTOR_SIZE];
        device.read(0, &mut boot)?;
        if !looks_like_fat(&boot) {
            return Err("no FAT filesystem");
        }
        let sectors_per_cluster = boot[13] as u64;
        let reserved = u16_at(&boot, 14) as u64;
        let fat_count = boot[16] as u64;
        let root_entries = u16_at(&boot, 17) as u64;
        let total = match u16_at(&boot, 19) {
            0 => u32_at(&boot, 32) as u64,
            small => small as u64,
        };
        let fat_sectors = match u16_at(&boot, 22) {
            0 => u32_at(&boot, 36) as u64,
            small => small as u64,
        };
        let root_sectors = (root_entries * ENTRY_SIZE as u64).div_ceil(SECTOR_SIZE as u64);
        let fat_start = reserved;
        let data_start = fat_start + fat_count * fat_sectors + root_sectors;
        // What the boot sector says must fit on the disk (a crafted one
        // could otherwise claim billions of clusters).
        if total > device.sectors() || fat_count == 0 {
            return Err("the filesystem is damaged (bigger than its disk)");
        }
        let clusters = total.checked_sub(data_start).ok_or("the filesystem is damaged")? / sectors_per_cluster;
        // The cluster count decides the FAT type, not the label.
        let kind = match clusters {
            0..4085 => return Err("FAT12 isn't supported"),
            4085..65525 => Kind::Fat16,
            0x0FFF_FFF5.. => return Err("the filesystem is damaged (too many clusters)"),
            _ => Kind::Fat32,
        };
        // ...and the FAT must have an entry for every cluster.
        let entry_bytes = if kind == Kind::Fat16 { 2 } else { 4 };
        if fat_sectors * SECTOR_SIZE as u64 / entry_bytes < clusters + 2 {
            return Err("the filesystem is damaged (its FAT is too small)");
        }
        let mut volume = Volume {
            device,
            kind,
            sectors_per_cluster,
            fat_start,
            fat_sectors,
            fat_count,
            fixed_root: (kind == Kind::Fat16).then_some((fat_start + fat_count * fat_sectors, root_sectors)),
            root_cluster: if kind == Kind::Fat32 { u32_at(&boot, 44) } else { 0 },
            data_start,
            clusters: clusters as u32,
            state: Mutex::new(State { cached_sector: None, cache: [0; SECTOR_SIZE], dirty: false, next_free: FIRST_CLUSTER, full: Vec::new(), free: None, dirs: Vec::new(), starts: BTreeMap::new(), changes: 0 }),
            changing: Mutex::new(None),
            label: String::new(),
        };
        volume.label = volume.read_label(&boot);
        Ok(volume)
    }

    /// The volume's label: from its entry in the root folder (where Windows
    /// keeps it up to date), or else from the boot sector.
    fn read_label(&self, boot: &[u8]) -> String {
        let text = |bytes: &[u8]| String::from(core::str::from_utf8(bytes).unwrap_or("").trim_end());
        let from_root = (|| {
            let mut state = self.state.lock();
            let data = self.load_dir(&mut state, self.root()).ok()?;
            data.bytes.chunks(ENTRY_SIZE).take_while(|slot| slot[0] != END_OF_DIRECTORY).find_map(|slot| {
                (slot[0] != DELETED && slot[11] != LONG_NAME && slot[11] & VOLUME_LABEL != 0).then(|| text(&slot[..11]))
            })
        })();
        let in_boot = if self.kind == Kind::Fat32 { text(&boot[71..82]) } else { text(&boot[43..54]) };
        match from_root.unwrap_or(in_boot) {
            label if label == "NO NAME" => String::new(),
            label => label,
        }
    }

    fn cluster_bytes(&self) -> usize {
        self.sectors_per_cluster as usize * SECTOR_SIZE
    }

    fn cluster_sector(&self, cluster: u32) -> u64 {
        self.data_start + (cluster - FIRST_CLUSTER) as u64 * self.sectors_per_cluster
    }

    fn root(&self) -> Dir {
        match self.kind {
            Kind::Fat16 => Dir::FixedRoot,
            Kind::Fat32 => Dir::Chain(self.root_cluster),
        }
    }

    fn end_of_chain(&self) -> u32 {
        match self.kind {
            Kind::Fat16 => 0xFFFF,
            Kind::Fat32 => 0x0FFF_FFFF,
        }
    }

    fn is_valid_cluster(&self, cluster: u32) -> bool {
        (FIRST_CLUSTER..self.clusters + FIRST_CLUSTER).contains(&cluster)
    }

    // The FAT itself.

    /// Where cluster `cluster`'s FAT entry lives: sector and byte offset.
    fn fat_position(&self, cluster: u32) -> (u64, usize) {
        let entry_size = if self.kind == Kind::Fat16 { 2 } else { 4 };
        let offset = cluster as u64 * entry_size;
        (self.fat_start + offset / SECTOR_SIZE as u64, (offset % SECTOR_SIZE as u64) as usize)
    }

    fn load_fat_sector(&self, state: &mut State, sector: u64) -> Result<()> {
        if state.cached_sector != Some(sector) {
            self.flush_fat(state)?;
            // (If it can't be read, what's in the cache is no sector's.)
            state.cached_sector = None;
            self.device.read(sector, &mut state.cache)?;
            state.cached_sector = Some(sector);
        }
        Ok(())
    }

    fn next_cluster(&self, state: &mut State, cluster: u32) -> Result<u32> {
        let (sector, offset) = self.fat_position(cluster);
        self.load_fat_sector(state, sector)?;
        Ok(match self.kind {
            Kind::Fat16 => u16_at(&state.cache, offset) as u32,
            Kind::Fat32 => u32_at(&state.cache, offset) & 0x0FFF_FFFF,
        })
    }

    /// Writes the cached FAT sector to every copy of the FAT, if it has
    /// changed since it was read.
    fn flush_fat(&self, state: &mut State) -> Result<()> {
        if let (true, Some(sector)) = (state.dirty, state.cached_sector) {
            for copy in 0..self.fat_count {
                self.device.write(sector + copy * self.fat_sectors, &state.cache)?;
            }
            state.dirty = false;
        }
        Ok(())
    }

    /// Sets cluster `cluster`'s FAT entry, in the cached sector: it reaches
    /// the disk (every copy of the FAT) when another sector is needed or at
    /// `flush_fat`, which whoever changes the FAT calls before going on, so
    /// the FAT is written before anything that depends on it, as before,
    /// but each sector once rather than once per cluster.
    fn set_next_cluster(&self, state: &mut State, cluster: u32, next: u32) -> Result<()> {
        let (sector, offset) = self.fat_position(cluster);
        self.load_fat_sector(state, sector)?;
        match self.kind {
            Kind::Fat16 => put_u16(&mut state.cache, offset, next as u16),
            Kind::Fat32 => {
                // The top four bits are reserved and must be kept.
                let kept = u32_at(&state.cache, offset) & 0xF000_0000;
                put_u32(&mut state.cache, offset, kept | next);
            }
        }
        state.dirty = true;
        if next == FREE {
            Self::forget_start(state, cluster);
            let at = (sector - self.fat_start) as usize;
            if let Some(bits) = state.full.get_mut(at / 64) {
                *bits &= !(1 << (at % 64));
            }
        }
        Ok(())
    }

    /// What the file that starts at cluster `first` starts with isn't what
    /// it was: it's been changed where it is, or deleted.
    fn forget_start(state: &mut State, first: u32) {
        state.starts.remove(&first);
        state.changes += 1;
    }

    /// Every cluster of the chain starting at `first`.
    fn chain(&self, state: &mut State, first: u32) -> Result<Vec<u32>> {
        self.chain_up_to(state, first, self.clusters as usize)
    }

    /// The chain starting at `first`, which shouldn't be longer than `most`
    /// clusters: longer is a damaged (or crafted) disk, perhaps one whose
    /// chain loops, and reading it all could take more memory than there is.
    fn chain_up_to(&self, state: &mut State, first: u32, most: usize) -> Result<Vec<u32>> {
        let mut chain = Vec::new();
        let mut cluster = first;
        while self.is_valid_cluster(cluster) {
            if chain.len() >= most {
                return Err("the filesystem is damaged (a cluster chain is too long, or loops)");
            }
            chain.push(cluster);
            cluster = self.next_cluster(state, cluster)?;
        }
        Ok(chain)
    }

    /// The first `count` clusters of the chain starting at `first` (fewer
    /// if it ends sooner).
    fn chain_start(&self, state: &mut State, first: u32, count: usize) -> Result<Vec<u32>> {
        let mut chain = Vec::with_capacity(count);
        let mut cluster = first;
        while chain.len() < count && self.is_valid_cluster(cluster) {
            chain.push(cluster);
            if chain.len() < count {
                cluster = self.next_cluster(state, cluster)?;
            }
        }
        Ok(chain)
    }

    /// The most clusters a folder may have: 2 MiB of entries (65,536).
    fn folder_clusters(&self) -> usize {
        (MAX_FOLDER_BYTES / self.cluster_bytes()).max(1)
    }

    /// Allocates `count` clusters, linked into a chain: the first free ones
    /// from `next_free` on, a FAT sector at a time.
    fn allocate_chain(&self, state: &mut State, count: usize) -> Result<Vec<u32>> {
        let mut chain: Vec<u32> = Vec::with_capacity(count);
        let mut candidate = state.next_free;
        let mut checked = 0;
        while chain.len() < count {
            if checked >= self.clusters {
                self.free_clusters(state, &chain)?;
                return Err("the disk is full");
            }
            if !self.is_valid_cluster(candidate) {
                candidate = FIRST_CLUSTER;
            }
            // The clusters whose entries are in the same sector.
            let entries = (SECTOR_SIZE / if self.kind == Kind::Fat16 { 2 } else { 4 }) as u32;
            let at = candidate / entries;
            let first = (at * entries).max(FIRST_CLUSTER);
            let end = ((at + 1) * entries).min(self.clusters + FIRST_CLUSTER);
            let (word, bit) = (at as usize / 64, 1 << (at % 64));
            if state.full.get(word).is_some_and(|bits| bits & bit != 0) {
                checked += end - candidate;
                candidate = end;
                continue;
            }
            while candidate < end && chain.len() < count {
                if self.next_cluster(state, candidate)? == FREE {
                    self.set_next_cluster(state, candidate, self.end_of_chain())?;
                    if let Some(free) = &mut state.free {
                        *free = free.saturating_sub(1);
                    }
                    if let Some(&previous) = chain.last() {
                        self.set_next_cluster(state, previous, candidate)?;
                    }
                    chain.push(candidate);
                }
                candidate += 1;
                checked += 1;
            }
            if candidate < end {
                break;
            }
            // Gone through to its end: nothing's left in it, unless it's
            // before where this started.
            let mut left = false;
            for cluster in first..end {
                left |= self.next_cluster(state, cluster)? == FREE;
            }
            if !left {
                if state.full.len() <= word {
                    state.full.resize(word + 1, 0);
                }
                state.full[word] |= bit;
            }
        }
        state.next_free = candidate;
        self.flush_fat(state)?;
        Ok(chain)
    }

    fn free_clusters(&self, state: &mut State, clusters: &[u32]) -> Result<()> {
        for &cluster in clusters {
            self.set_next_cluster(state, cluster, FREE)?;
            if let Some(free) = &mut state.free {
                *free += 1;
            }
        }
        // A directory kept that started at one of them is gone.
        if !state.dirs.is_empty() {
            let kept: alloc::collections::BTreeSet<u32> = state.dirs.iter().filter_map(|d| if let Dir::Chain(first) = d.data.dir { Some(first) } else { None }).collect();
            if clusters.iter().any(|cluster| kept.contains(cluster)) {
                state.dirs.retain(|d| !matches!(d.data.dir, Dir::Chain(first) if clusters.contains(&first)));
            }
        }
        if let Some(&first) = clusters.iter().min() {
            state.next_free = state.next_free.min(first);
        }
        self.flush_fat(state)
    }

    /// The volume's size and free space: bytes a cluster, clusters in all,
    /// and free ones. The first time, the FAT is read through to count
    /// them (64 KiB at a time); after, the count is kept as clusters are
    /// taken and given back.
    pub fn free_space(&self) -> Result<(u64, u64, u64)> {
        let mut state = self.state.lock();
        if state.free.is_none() {
            self.flush_fat(&mut state)?;
            let entry = if self.kind == Kind::Fat16 { 2 } else { 4 };
            let end = (self.clusters as u64 + FIRST_CLUSTER as u64) * entry;
            let mut chunk = alloc::vec![0u8; 64 * 1024];
            let (mut free, mut at) = (0u32, 0u64);
            while at < end {
                let bytes = (end - at).min(chunk.len() as u64).next_multiple_of(SECTOR_SIZE as u64) as usize;
                self.device.read(self.fat_start + at / SECTOR_SIZE as u64, &mut chunk[..bytes])?;
                for (i, value) in chunk[..bytes].chunks_exact(entry as usize).enumerate() {
                    let cluster = at / entry + i as u64;
                    if cluster < FIRST_CLUSTER as u64 || cluster >= end / entry {
                        continue;
                    }
                    let next = if entry == 2 { u16_at(value, 0) as u32 } else { u32_at(value, 0) & 0x0FFF_FFFF };
                    free += (next == FREE) as u32;
                }
                at += bytes as u64;
            }
            state.free = Some(free);
        }
        Ok((self.cluster_bytes() as u64, self.clusters as u64, state.free.unwrap_or(0) as u64))
    }

    // Reading and writing clusters.

    /// Reads the clusters of `chain` into `buffer`, merging runs of
    /// neighbouring clusters into single reads.
    fn read_clusters(&self, chain: &[u32], buffer: &mut [u8]) -> Result<()> {
        let cluster_bytes = self.cluster_bytes();
        let mut i = 0;
        while i < chain.len() {
            let mut run = 1;
            while i + run < chain.len() && chain[i + run] == chain[i] + run as u32 {
                run += 1;
            }
            let bytes = &mut buffer[i * cluster_bytes..(i + run) * cluster_bytes];
            self.device.read(self.cluster_sector(chain[i]), bytes)?;
            i += run;
        }
        Ok(())
    }

    /// Writes `data` over the clusters of `chain`, padding with zeros,
    /// merging runs of neighbouring clusters into single writes (as
    /// `read_clusters` does), so a drive gets few big writes rather than one
    /// per cluster.
    fn write_clusters(&self, chain: &[u32], data: &[u8]) -> Result<()> {
        let cluster_bytes = self.cluster_bytes();
        let mut padded = vec![0; chain.len() * cluster_bytes];
        padded[..data.len()].copy_from_slice(data);
        let mut i = 0;
        while i < chain.len() {
            let mut run = 1;
            while i + run < chain.len() && chain[i + run] == chain[i] + run as u32 {
                run += 1;
            }
            self.device.write(self.cluster_sector(chain[i]), &padded[i * cluster_bytes..(i + run) * cluster_bytes])?;
            i += run;
        }
        Ok(())
    }

    // Directories.

    fn load_dir(&self, state: &mut State, dir: Dir) -> Result<DirData> {
        Ok(self.kept_dir(state, dir)?.data.clone())
    }

    /// The same, where it's kept, to look in.
    fn kept_dir<'a>(&self, state: &'a mut State, dir: Dir) -> Result<&'a mut Kept> {
        if let Some(at) = state.dirs.iter().position(|kept| kept.data.dir == dir) {
            state.dirs[at..].rotate_left(1);
        } else {
            let data = self.read_dir(state, dir)?;
            Self::keep_dir(state, data);
        }
        state.dirs.last_mut().ok_or("the filesystem is damaged")
    }

    fn read_dir(&self, state: &mut State, dir: Dir) -> Result<DirData> {
        let sectors: Vec<u64> = match dir {
            Dir::FixedRoot => {
                let (start, count) = self.fixed_root.ok_or("the filesystem is damaged")?;
                (start..start + count).collect()
            }
            Dir::Chain(first) => self
                .chain_up_to(state, first, self.folder_clusters())?
                .into_iter()
                .flat_map(|cluster| {
                    let start = self.cluster_sector(cluster);
                    start..start + self.sectors_per_cluster
                })
                .collect(),
        };
        // (Runs of neighbouring sectors in one read each.)
        let mut bytes = vec![0; sectors.len() * SECTOR_SIZE];
        let mut i = 0;
        while i < sectors.len() {
            let run = (1..sectors.len() - i).take_while(|&k| sectors[i + k] == sectors[i] + k as u64).count() + 1;
            self.device.read(sectors[i], &mut bytes[i * SECTOR_SIZE..(i + run) * SECTOR_SIZE])?;
            i += run;
        }
        Ok(DirData { dir, bytes, sectors })
    }

    /// Keeps a directory as it is on the disk now.
    fn keep_dir(state: &mut State, data: DirData) {
        Self::forget_dir(state, data.dir);
        state.dirs.push(Kept { data, names: Vec::new(), looks: 0 });
        while state.dirs.len() > MAX_DIRS || (state.dirs.len() > 1 && state.dirs.iter().map(|d| d.data.bytes.len()).sum::<usize>() > MAX_DIR_BYTES) {
            state.dirs.remove(0);
        }
    }

    /// Forgets a directory kept (it's about to change other than by
    /// `save_dir`).
    fn forget_dir(state: &mut State, dir: Dir) {
        state.dirs.retain(|kept| kept.data.dir != dir);
    }

    /// Writes back the sectors of a directory that cover `range`; the
    /// directory is kept as it is now.
    fn save_dir(&self, state: &mut State, data: &DirData, range: Range<usize>) -> Result<()> {
        for index in range.start / SECTOR_SIZE..range.end.div_ceil(SECTOR_SIZE) {
            if let Err(problem) = self.device.write(data.sectors[index], &data.bytes[index * SECTOR_SIZE..][..SECTOR_SIZE]) {
                Self::forget_dir(state, data.dir);
                return Err(problem);
            }
        }
        Self::keep_dir(state, data.clone());
        Ok(())
    }

    /// The directory at `path` (relative to the volume's root).
    fn find_dir(&self, state: &mut State, path: &str) -> Result<Dir> {
        path.split('/').filter(|part| !part.is_empty()).try_fold(self.root(), |dir, name| self.folder_in(state, dir, name))
    }

    /// The folder called `name` in `dir`.
    fn folder_in(&self, state: &mut State, dir: Dir, name: &str) -> Result<Dir> {
        match self.kept_dir(state, dir)?.folder(name) {
            None => Err("no such folder"),
            Some((false, _)) => Err("not a folder"),
            Some((true, 0)) => Ok(self.root()),
            Some((true, first)) => Ok(Dir::Chain(first)),
        }
    }

    /// The directories from the root down to the one at `path`, both
    /// included.
    fn dirs_on_path(&self, state: &mut State, path: &str) -> Result<Vec<Dir>> {
        let mut dirs = vec![self.root()];
        for name in path.split('/').filter(|part| !part.is_empty()) {
            dirs.push(self.folder_in(state, *dirs.last().unwrap(), name)?);
        }
        Ok(dirs)
    }

    /// Adds an entry named `name` to `data`, growing the directory if
    /// needed, and writes it to disk. Returns its slots (see `Entry`).
    fn add_entry(&self, state: &mut State, data: &mut DirData, name: &str, attributes: u8, cluster: u32, size: u32, (date, time): (u16, u16)) -> Result<Range<usize>> {
        let short = short_name(data, name).ok_or("the folder is full")?;
        let units: Vec<u16> = name.encode_utf16().collect();
        let long_entries = units.len().div_ceil(CHARS_PER_LONG_ENTRY);
        let needed = long_entries + 1;

        let start = match free_slots(data, needed) {
            Some(start) => start,
            None => {
                let Dir::Chain(first) = data.dir else {
                    return Err("the folder is full");
                };
                // Add a cluster to the directory and look again.
                let last = *self.chain(state, first)?.last().ok_or("the filesystem is damaged")?;
                let added = self.allocate_chain(state, 1)?[0];
                self.write_clusters(&[added], &[])?;
                // (Empty for good before it's the folder's: what it held
                // before would be read as entries.)
                self.device.flush()?;
                self.set_next_cluster(state, last, added)?;
                self.flush_fat(state)?;
                Self::forget_dir(state, data.dir);
                *data = self.load_dir(state, data.dir)?;
                free_slots(data, needed).ok_or("the name is too long")?
            }
        };

        let checksum = short.iter().fold(0u8, |sum, &b| (sum >> 1 | sum << 7).wrapping_add(b));
        for i in 0..long_entries {
            // Long name parts come last part first.
            let part = long_entries - i;
            let slot = &mut data.bytes[start + i * ENTRY_SIZE..][..ENTRY_SIZE];
            slot.fill(0);
            slot[0] = part as u8 | if i == 0 { LAST_LONG_ENTRY } else { 0 };
            slot[11] = LONG_NAME;
            slot[13] = checksum;
            for (j, &offset) in LONG_NAME_CHARS.iter().enumerate() {
                let index = (part - 1) * CHARS_PER_LONG_ENTRY + j;
                let unit = match index.cmp(&units.len()) {
                    core::cmp::Ordering::Less => units[index],
                    core::cmp::Ordering::Equal => 0, // end of the name
                    core::cmp::Ordering::Greater => 0xFFFF, // padding
                };
                put_u16(slot, offset, unit);
            }
        }
        let short_slot = start + long_entries * ENTRY_SIZE;
        let slot = &mut data.bytes[short_slot..][..ENTRY_SIZE];
        slot.fill(0);
        slot[..11].copy_from_slice(&short);
        slot[11] = attributes;
        put_u16(slot, 14, time); // created
        put_u16(slot, 16, date);
        put_u16(slot, 18, date); // last accessed
        put_u16(slot, 22, time); // last written
        put_u16(slot, 24, date);
        set_entry_cluster(slot, cluster);
        put_u32(slot, 28, size);
        self.save_dir(state, data, start..short_slot + ENTRY_SIZE)?;
        Ok(start..short_slot + ENTRY_SIZE)
    }

    /// Changes what's at `at` in the directory `dir`, on the disk too, to
    /// `bytes`.
    fn put_slots(&self, state: &mut State, dir: Dir, at: usize, bytes: &[u8]) -> Result<()> {
        let mut data = self.load_dir(state, dir)?;
        data.bytes[at..at + bytes.len()].copy_from_slice(bytes);
        self.save_dir(state, &data, at..at + bytes.len())
    }

    /// Marks the entry at `slots` in the directory `dir` deleted. What it
    /// was the entry of stays where it is on the disk.
    fn drop_entry(&self, state: &mut State, dir: Dir, slots: &Range<usize>) -> Result<()> {
        let mut data = self.load_dir(state, dir)?;
        for slot in slots.clone().step_by(ENTRY_SIZE) {
            data.bytes[slot] = DELETED;
        }
        self.save_dir(state, &data, slots.clone())
    }

    /// The last step of giving something a new name: its new entry is in
    /// `to`, at `new`, and its old one goes now (at `old` in `from`, holding
    /// `was`). The new one is on the disk for good first, so if the power
    /// goes there's one or the other, or both. If the old one can't be
    /// changed, the new one goes instead: it's where it was.
    fn finish_move(&self, state: &mut State, (from, old, was): (Dir, &Range<usize>, &[u8]), (to, new): (Dir, &Range<usize>)) -> Result<()> {
        // (Both in one sector: its last write has it right either way.)
        let sector = |at: usize| at / SECTOR_SIZE;
        let one_sector = from == to && sector(old.start.min(new.start)) == sector(old.end.max(new.end) - 1);
        let gone = if one_sector { Ok(()) } else { self.device.flush() }.and_then(|()| self.drop_entry(state, from, old));
        if gone.is_err() && self.put_slots(state, from, old.start, was).is_ok() {
            let _ = self.drop_entry(state, to, new);
        }
        gone
    }

    // The public interface. Paths are relative to the volume's root and
    // use '/'.

    pub fn list(&self, path: &str) -> Result<Vec<Entry>> {
        let mut state = self.state.lock();
        let dir = self.find_dir(&mut state, path)?;
        let mut found = entries(&self.kept_dir(&mut state, dir)?.data);
        if dir == self.root() {
            found.retain(|e| !e.name.eq_ignore_ascii_case(NOTES));
        }
        // (A companion isn't listed: see `companion`. One whose file has
        // gone, deleted by another system, is.)
        let owners: Vec<String> = found.iter().filter_map(|e| companion_of(&e.name)).map(str::to_ascii_lowercase).collect();
        if !owners.is_empty() {
            let there: alloc::collections::BTreeSet<String> = found.iter().map(|e| e.name.to_ascii_lowercase()).filter(|name| owners.contains(name)).collect();
            found.retain(|e| companion_of(&e.name).is_none_or(|owner| !there.contains(&owner.to_ascii_lowercase())));
        }
        Ok(found)
    }

    /// Finds a file or folder.
    pub fn stat(&self, path: &str) -> Result<Entry> {
        self.find(&mut self.state.lock(), path)
    }

    fn find(&self, state: &mut State, path: &str) -> Result<Entry> {
        let (parent, name) = split_parent(path);
        if name.is_empty() {
            return Ok(Entry::folder(""));
        }
        let dir = self.find_dir(state, parent)?;
        self.kept_dir(state, dir)?.find(name).ok_or("no such file or folder")
    }

    /// Creates the file at `path` holding `contents`, replacing any file
    /// already there. The contents are on the disk for good before the entry
    /// points at them, and that is before the old ones' room is free: if the
    /// power goes, the file has the old contents or the new, whole, whatever
    /// order the drive writes in. (See `stream::Writer::finish` too.)
    pub fn write(&self, path: &str, contents: &[u8]) -> Result<()> {
        let size = u32::try_from(contents.len()).map_err(|_| "FAT files can't be over 4 GiB")?;
        let (parent, name) = split_parent(path);
        if !valid_name(name) {
            return Err("that's not a valid file name");
        }
        let mut state = self.state.lock();
        let dir = self.find_dir(&mut state, parent)?;
        let mut data = self.load_dir(&mut state, dir)?;
        let existing = find_entry(&data, name);
        if existing.as_ref().is_some_and(|e| e.is_dir) {
            return Err("there's a folder with that name");
        }

        // Write the new contents into fresh clusters first, so a failure
        // leaves any old file untouched.
        let chain = self.allocate_chain(&mut state, contents.len().div_ceil(self.cluster_bytes()))?;
        let written = self.write_clusters(&chain, contents).and_then(|()| if chain.is_empty() { Ok(()) } else { self.device.flush() });
        if let Err(problem) = written {
            self.free_clusters(&mut state, &chain)?;
            return Err(problem);
        }
        let first = chain.first().copied().unwrap_or(0);
        match existing {
            Some(old) => {
                let slot = &mut data.bytes[old.slots.end - ENTRY_SIZE..old.slots.end];
                set_entry_cluster(slot, first);
                put_u32(slot, 28, size);
                let (date, time) = now();
                put_u16(slot, 18, date);
                put_u16(slot, 22, time);
                put_u16(slot, 24, date);
                self.save_dir(&mut state, &data, old.slots.end - ENTRY_SIZE..old.slots.end)?;
                self.device.flush()?;
                let old_chain = self.chain(&mut state, old.first_cluster)?;
                self.free_clusters(&mut state, &old_chain)
            }
            None => {
                self.add_entry(&mut state, &mut data, name, ARCHIVE, first, size, now())?;
                self.device.flush()
            }
        }
    }

    /// Makes an empty file at `path`, where nothing is, to be written next:
    /// it may not be on the disk for good before that is.
    pub fn create(&self, path: &str) -> Result<()> {
        let (parent, name) = split_parent(path);
        if !valid_name(name) {
            return Err("that's not a valid file name");
        }
        let mut state = self.state.lock();
        let dir = self.find_dir(&mut state, parent)?;
        let mut data = self.load_dir(&mut state, dir)?;
        if find_entry(&data, name).is_some() {
            return Err("something with that name already exists");
        }
        self.add_entry(&mut state, &mut data, name, ARCHIVE, 0, 0, now()).map(|_| ())
    }

    /// Makes sure all that was written to the volume is stored for good.
    pub fn flush(&self) -> Result<()> {
        self.device.flush()
    }

    /// Marks the file at `path` as the system's (see `Entry::system`).
    pub fn mark_system(&self, path: &str) -> Result<()> {
        let (parent, name) = split_parent(path);
        let mut state = self.state.lock();
        let dir = self.find_dir(&mut state, parent)?;
        let mut data = self.load_dir(&mut state, dir)?;
        let entry = find_entry(&data, name).ok_or("no such file or folder")?;
        if entry.is_dir {
            return Err("that's a folder");
        }
        let short = entry.slots.end - ENTRY_SIZE;
        data.bytes[short + 11] |= SYSTEM;
        self.save_dir(&mut state, &data, short..entry.slots.end)?;
        self.device.flush()
    }

    pub fn make_dir(&self, path: &str) -> Result<()> {
        let (parent, name) = split_parent(path);
        if !valid_name(name) {
            return Err("that's not a valid folder name");
        }
        let mut state = self.state.lock();
        let parent_dir = self.find_dir(&mut state, parent)?;
        let mut data = self.load_dir(&mut state, parent_dir)?;
        if find_entry(&data, name).is_some() {
            return Err("something with that name already exists");
        }

        // A new directory starts with "." (itself) and ".." (its parent).
        let cluster = self.allocate_chain(&mut state, 1)?[0];
        let parent_cluster = match parent_dir {
            Dir::Chain(first) if first != self.root_cluster => first,
            _ => 0, // ".." in a top-level folder points at the root as 0
        };
        let mut contents = vec![0; ENTRY_SIZE * 2];
        let (date, time) = now();
        for (slot, (dot_name, target)) in contents.chunks_mut(ENTRY_SIZE).zip([(".", cluster), ("..", parent_cluster)]) {
            slot[..11].fill(b' ');
            slot[..dot_name.len()].copy_from_slice(dot_name.as_bytes());
            slot[11] = DIRECTORY;
            put_u16(slot, 14, time);
            put_u16(slot, 16, date);
            put_u16(slot, 22, time);
            put_u16(slot, 24, date);
            set_entry_cluster(slot, target);
        }
        self.write_clusters(&[cluster], &contents)?;
        // (As a file's contents: see `write`.)
        self.device.flush()?;
        self.add_entry(&mut state, &mut data, name, DIRECTORY, cluster, 0, (date, time))?;
        self.device.flush()
    }

    /// Deletes a file or an empty folder.
    pub fn remove(&self, path: &str) -> Result<()> {
        let (parent, name) = split_parent(path);
        let mut state = self.state.lock();
        let dir = self.find_dir(&mut state, parent)?;
        let mut data = self.load_dir(&mut state, dir)?;
        let entry = find_entry(&data, name).ok_or("no such file or folder")?;
        if entry.is_dir && !entries(&self.load_dir(&mut state, Dir::Chain(entry.first_cluster))?).is_empty() {
            return Err("the folder isn't empty");
        }
        self.remove_entry(&mut state, &mut data, &entry)?;
        if let Some(with_it) = find_companion(&data, name) {
            let _ = self.remove_entry(&mut state, &mut data, &with_it);
        }
        Ok(())
    }

    /// Takes `entry` out of its folder, `data`, and frees what it held, once
    /// it's out for good (else it could come back with another's contents).
    fn remove_entry(&self, state: &mut State, data: &mut DirData, entry: &Entry) -> Result<()> {
        for slot in entry.slots.clone().step_by(ENTRY_SIZE) {
            data.bytes[slot] = DELETED;
        }
        self.save_dir(state, data, entry.slots.clone())?;
        self.device.flush()?;
        let chain = self.chain(state, entry.first_cluster)?;
        self.free_clusters(state, &chain)
    }

    /// Once a file (or folder) has moved from the directory `from` to `to`:
    /// its companion there, `with_it`, moves too, to the name it's to have
    /// (see `companion_to_move`), in place of one `left` there by a file
    /// that isn't any more. The file has moved whatever comes of this, so
    /// it comes last: the power going just then can part the two, but a
    /// file is never lost for its companion.
    ///
    /// Unlike a file (see `finish_move`), it's out of its old place for good
    /// before it's in the new one: the power going between the two loses it,
    /// rather than leaving it in both, where deleting one with its file
    /// would free what the other holds.
    fn bring_companion(&self, state: &mut State, (from, with_it): (Dir, Option<(Entry, String)>), (to, left): (Dir, Option<Entry>)) -> Result<()> {
        if let Some(left) = left {
            // (Gone for good before what it held can be another's.)
            self.drop_entry(state, to, &left.slots)?;
            self.device.flush()?;
            let chain = self.chain(state, left.first_cluster)?;
            self.free_clusters(state, &chain)?;
        }
        let Some((entry, name)) = with_it else { return Ok(()) };
        let was = self.load_dir(state, from)?.bytes[entry.slots.clone()].to_vec();
        let attributes = was[was.len() - ENTRY_SIZE + 11];
        let moved = self.drop_entry(state, from, &entry.slots).and_then(|()| self.device.flush()).and_then(|()| {
            let mut target = self.load_dir(state, to)?;
            self.add_entry(state, &mut target, &name, attributes, entry.first_cluster, entry.size, entry.modified)
        });
        if moved.is_err() {
            let _ = self.put_slots(state, from, entry.slots.start, &was);
        }
        moved.map(|_| ())
    }
}

impl Volume {
    /// Gives a file or folder a new name, in the same folder. Its contents
    /// stay where they are on the disk.
    pub fn rename(&self, path: &str, new_name: &str) -> Result<()> {
        if !valid_name(new_name) {
            return Err("that's not a valid name");
        }
        let (parent, name) = split_parent(path);
        let mut state = self.state.lock();
        let dir = self.find_dir(&mut state, parent)?;
        let mut data = self.load_dir(&mut state, dir)?;
        let entry = find_entry(&data, name).ok_or("no such file or folder")?;
        // (Changing only the case of the letters finds the entry itself.)
        if find_entry(&data, new_name).is_some_and(|other| other.slots != entry.slots) {
            return Err("something with that name already exists");
        }
        // (Its companion is found whatever the letters' case, so it keeps its
        // name if only that changes.)
        let same = name.eq_ignore_ascii_case(new_name);
        let with_it = companion_to_move(&data, name, new_name)?.filter(|_| !same);
        let left = if same { None } else { find_companion(&data, new_name) };
        // The new name first, then the old one goes: the entry keeps its
        // attributes, and its clusters (a folder's ".." still points at the
        // same parent).
        let attributes = data.bytes[entry.slots.end - ENTRY_SIZE + 11];
        let was = data.bytes[entry.slots.clone()].to_vec();
        // A new name doesn't change when it was last changed.
        let new = self.add_entry(&mut state, &mut data, new_name, attributes, entry.first_cluster, entry.size, entry.modified)?;
        self.finish_move(&mut state, (dir, &entry.slots, &was), (dir, &new))?;
        // (It's done, whatever comes of this: saying it isn't would send
        // whoever asked looking for it where it was.)
        let _ = self.bring_companion(&mut state, (dir, with_it), (dir, left));
        let _ = self.device.flush();
        Ok(())
    }

    /// Moves a file or folder to `to` (in another folder, or the same one
    /// under a new name). Its contents stay where they are on the disk:
    /// only its entry moves, and a folder's ".." is pointed at its new
    /// parent.
    pub fn move_entry(&self, from: &str, to: &str) -> Result<()> {
        let (from_parent, name) = split_parent(from);
        let (to_parent, new_name) = split_parent(to);
        if !valid_name(new_name) {
            return Err("that's not a valid name");
        }
        let mut state = self.state.lock();
        let source_dir = self.find_dir(&mut state, from_parent)?;
        let target_dirs = self.dirs_on_path(&mut state, to_parent)?;
        let target_dir = *target_dirs.last().unwrap();
        if source_dir == target_dir {
            drop(state);
            return self.rename(from, new_name);
        }
        let source = self.load_dir(&mut state, source_dir)?;
        let entry = find_entry(&source, name).ok_or("no such file or folder")?;
        // (Found by where folders are on the disk, not by their names: a
        // damaged disk can have two names for one folder.)
        if entry.is_dir && target_dirs.contains(&Dir::Chain(entry.first_cluster)) {
            return Err("a folder can't be moved into itself");
        }
        let mut target = self.load_dir(&mut state, target_dir)?;
        if find_entry(&target, new_name).is_some() {
            return Err("something with that name is already there");
        }
        let with_it = companion_to_move(&source, name, new_name)?;
        let left = find_companion(&target, new_name);
        // The new entry first, then the old one goes (as renaming does);
        // moving doesn't change when it was last changed.
        let attributes = source.bytes[entry.slots.end - ENTRY_SIZE + 11];
        let new = self.add_entry(&mut state, &mut target, new_name, attributes, entry.first_cluster, entry.size, entry.modified)?;
        self.finish_move(&mut state, (source_dir, &entry.slots, &source.bytes[entry.slots.clone()]), (target_dir, &new))?;
        // (It's moved. What's left can fail, but not undo that: Genesis
        // itself never goes by a folder's "..".)
        let _ = self.point_up(&mut state, &entry, target_dir);
        let _ = self.bring_companion(&mut state, (source_dir, with_it), (target_dir, left));
        let _ = self.device.flush();
        Ok(())
    }

    /// Points the ".." of the folder `entry`, just moved to `parent`, there.
    fn point_up(&self, state: &mut State, entry: &Entry, parent: Dir) -> Result<()> {
        if !entry.is_dir || entry.first_cluster == 0 {
            return Ok(());
        }
        let mut moved = self.load_dir(state, Dir::Chain(entry.first_cluster))?;
        let dot_dot = ENTRY_SIZE..2 * ENTRY_SIZE;
        if moved.bytes.get(dot_dot.start..dot_dot.start + 3) == Some(b".. ") {
            let parent_cluster = match parent {
                Dir::Chain(first) if first != self.root_cluster => first,
                _ => 0, // as `make_dir` does
            };
            set_entry_cluster(&mut moved.bytes[dot_dot.clone()], parent_cluster);
            self.save_dir(state, &moved, dot_dot)?;
        }
        Ok(())
    }

    /// Moves the file at `from` to `to` in place of the file there, which
    /// is deleted, or, given `aside` (a path nothing is at yet), is there
    /// from then on.
    ///
    /// Whatever fails on the way, or if the power goes, both files' contents
    /// are still somewhere, and there's always a whole file at `to`, the old
    /// one or the new: its entry, which says where on the disk its contents
    /// are, changes by writing one sector, which a drive does all of or none
    /// of. `from`'s entry goes only once that's on the disk, and the old
    /// file's contents only after that. An error means nothing has changed.
    /// (Each one's companion goes where it goes.)
    pub fn replace(&self, from: &str, to: &str, aside: Option<&str>) -> Result<()> {
        let (from_parent, from_name) = split_parent(from);
        let (to_parent, to_name) = split_parent(to);
        let mut state = self.state.lock();
        let source_dir = self.find_dir(&mut state, from_parent)?;
        let source_data = self.load_dir(&mut state, source_dir)?;
        let source = find_entry(&source_data, from_name).ok_or("no such file or folder")?;
        let target_dir = self.find_dir(&mut state, to_parent)?;
        let target_data = self.load_dir(&mut state, target_dir)?;
        let target = find_entry(&target_data, to_name).ok_or("no such file or folder")?;
        if source.is_dir || target.is_dir {
            return Err("that's a folder");
        }
        if source_dir == target_dir && source.slots == target.slots {
            return Ok(());
        }
        let with_it = companion_to_move(&source_data, from_name, to_name)?;
        let with_old = find_companion(&target_data, to_name);
        let aside_name = aside.map(|path| split_parent(path).1);
        // The old one gets its other name first.
        let aside = match aside {
            None => None,
            Some(path) => {
                let (parent, name) = split_parent(path);
                let dir = self.find_dir(&mut state, parent)?;
                let mut data = self.load_dir(&mut state, dir)?;
                if !valid_name(name) || find_entry(&data, name).is_some() {
                    return Err("something with that name is already there");
                }
                let attributes = target_data.bytes[target.slots.end - ENTRY_SIZE + 11];
                let slots = self.add_entry(&mut state, &mut data, name, attributes, target.first_cluster, target.size, target.modified)?;
                Some((dir, slots))
            }
        };
        // The entry at `to` keeps its name (the first 11 bytes, and the
        // letters' case in byte 12); all else is as in `from`'s.
        let at = target.slots.end - ENTRY_SIZE;
        let old = &target_data.bytes[at..at + ENTRY_SIZE];
        let mut new = source_data.bytes[source.slots.end - ENTRY_SIZE..source.slots.end].to_vec();
        new[..11].copy_from_slice(&old[..11]);
        new[12] = old[12];
        let was = &source_data.bytes[source.slots.clone()];
        let changed = (|| {
            if aside.is_some() {
                self.device.flush()?;
            }
            self.put_slots(&mut state, target_dir, at, &new)?;
            self.device.flush()?;
            self.drop_entry(&mut state, source_dir, &source.slots)
        })();
        if let Err(problem) = changed {
            // Back as it was. (The old one keeps its other name unless it's
            // sure to have this one.)
            let back = self.put_slots(&mut state, source_dir, source.slots.start, was).and_then(|()| self.put_slots(&mut state, target_dir, at, old));
            if back.is_ok()
                && let Some((dir, slots)) = &aside
            {
                let _ = self.drop_entry(&mut state, *dir, slots);
            }
            return Err(problem);
        }
        // It's done. (If the old one's room can't be freed, it's room lost,
        // no more. Two names for one file, which the power going in the
        // middle of this can leave: the room is the new one's.)
        let _ = self.device.flush();
        if aside.is_none()
            && target.first_cluster != 0
            && target.first_cluster != source.first_cluster
            && let Ok(chain) = self.chain(&mut state, target.first_cluster)
        {
            let _ = self.free_clusters(&mut state, &chain).and_then(|()| self.device.flush());
        }
        if with_it.is_some() || with_old.is_some() {
            if let (Some((dir, _)), Some(its_name)) = (&aside, aside_name.and_then(companion))
                && let Some(old) = with_old
            {
                let _ = self.bring_companion(&mut state, (target_dir, Some((old, its_name))), (*dir, None));
            }
            let _ = (|| {
                // (Still there: it's the new one's place all the same.)
                let left = find_companion(&self.load_dir(&mut state, target_dir)?, to_name);
                self.bring_companion(&mut state, (source_dir, with_it), (target_dir, left))?;
                self.device.flush()
            })();
        }
        Ok(())
    }
}

fn set_entry_cluster(slot: &mut [u8], cluster: u32) {
    put_u16(slot, 20, (cluster >> 16) as u16);
    put_u16(slot, 26, cluster as u16);
}

fn entry_cluster(slot: &[u8]) -> u32 {
    (u16_at(slot, 20) as u32) << 16 | u16_at(slot, 26) as u32
}

/// An entry's name as the directory keeps it: a long name's UTF-16 (to
/// its end), or the short entry ("README  TXT").
enum RawName<'a> {
    Long(&'a [u16]),
    Short(&'a [u8]),
}

impl RawName<'_> {
    fn to_string(&self) -> String {
        match self {
            RawName::Long(units) => String::from_utf16_lossy(units),
            RawName::Short(slot) => short_display_name(slot),
        }
    }

    /// A number made of it, the same for names `is` says are the same.
    fn number(&self) -> u32 {
        match self {
            RawName::Long(units) => name_number(char::decode_utf16(units.iter().copied()).map(|c| c.unwrap_or(char::REPLACEMENT_CHARACTER))),
            RawName::Short(slot) => name_number(short_display_name(slot).chars()),
        }
    }

    /// Whether it's `name`, case aside (as `str::eq_ignore_ascii_case`
    /// would say of `to_string`), without making it.
    fn is(&self, name: &str) -> bool {
        match self {
            RawName::Long(units) => {
                let mut wanted = name.chars();
                char::decode_utf16(units.iter().copied())
                    .map(|c| c.unwrap_or(char::REPLACEMENT_CHARACTER))
                    .all(|c| wanted.next().is_some_and(|w| w.eq_ignore_ascii_case(&c)))
                    && wanted.next().is_none()
            }
            RawName::Short(slot) => match short_ascii(slot) {
                Some((base, extension)) => {
                    let name = name.as_bytes();
                    if extension.is_empty() {
                        name.eq_ignore_ascii_case(base)
                    } else {
                        name.len() == base.len() + 1 + extension.len()
                            && name[..base.len()].eq_ignore_ascii_case(base)
                            && name[base.len()] == b'.'
                            && name[base.len() + 1..].eq_ignore_ascii_case(extension)
                    }
                }
                None => short_display_name(slot).eq_ignore_ascii_case(name),
            },
        }
    }
}

fn name_number(name: impl Iterator<Item = char>) -> u32 {
    name.fold(0x811C_9DC5, |number: u32, c| (number ^ c.to_ascii_lowercase() as u32).wrapping_mul(0x0100_0193))
}

/// A short entry's base and extension, without the spaces after them, if
/// they're ASCII (else None: see `short_display_name`).
fn short_ascii(slot: &[u8]) -> Option<(&[u8], &[u8])> {
    fn trim(bytes: &[u8]) -> &[u8] {
        let end = bytes.iter().rposition(|&b| !(b as char).is_whitespace()).map_or(0, |at| at + 1);
        &bytes[..end]
    }
    slot[..11].is_ascii().then(|| (trim(&slot[..8]), trim(&slot[8..11])))
}

/// Whether a short entry is "." or "..".
fn is_dot(slot: &[u8]) -> bool {
    match short_ascii(slot) {
        Some((base, extension)) => extension.is_empty() && (base == b"." || base == b".."),
        None => {
            let short = short_display_name(slot);
            short == "." || short == ".."
        }
    }
}

/// Goes through the files and folders in a directory's slots (skipping "."
/// and ".."), giving `visit` each one's name as kept, its short entry, and
/// its slots (see `Entry`); stops once `visit` says true.
fn each_entry(bytes: &[u8], mut visit: impl FnMut(RawName<'_>, &[u8], Range<usize>) -> bool) {
    // (One buffer for every long name: a fresh one for each made a lookup
    // in a big folder thousands of allocations.)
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
                long_name.clear();
                long_name.resize(part * CHARS_PER_LONG_ENTRY, 0);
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
        if attributes & VOLUME_LABEL != 0 || is_dot(slot) {
            continue;
        }
        let name = match start {
            Some(_) => {
                let len = long_name.iter().position(|&u| u == 0 || u == 0xFFFF).unwrap_or(long_name.len());
                RawName::Long(&long_name[..len])
            }
            None => RawName::Short(slot),
        };
        if visit(name, slot, start.unwrap_or(offset)..offset + ENTRY_SIZE) {
            return;
        }
    }
}

/// The entry for a short entry `slot` named `name`, unless the name is one
/// no file can really have ("..", "/data", empty): a crafted disk trying
/// to reach outside the folder.
fn make_entry(name: String, slot: &[u8], slots: Range<usize>) -> Option<Entry> {
    if !valid_name(&name) {
        return None;
    }
    let attributes = slot[11];
    Some(Entry {
        name,
        is_dir: attributes & DIRECTORY != 0,
        size: u32_at(slot, 28),
        modified: (u16_at(slot, 24), u16_at(slot, 22)),
        system: attributes & (SYSTEM | DIRECTORY) == SYSTEM,
        first_cluster: entry_cluster(slot),
        slots,
    })
}

/// Reads every file and folder in a directory, skipping "." and "..".
fn entries(data: &DirData) -> Vec<Entry> {
    entries_in(&data.bytes)
}

/// The same, from a directory's slots (also for tests/fat-lookup).
pub(crate) fn entries_in(bytes: &[u8]) -> Vec<Entry> {
    let mut found = Vec::new();
    each_entry(bytes, |name, slot, slots| {
        found.extend(make_entry(name.to_string(), slot, slots));
        false
    });
    found
}

/// What the name of a file's companion starts with, the file's own after
/// it: a file beside it that holds what FAT can't keep with it (a Linux
/// program's extended attributes: see linux/xattr.rs). It's moved, renamed
/// and deleted with the file, and not listed.
const COMPANION: &str = ".genesis-attributes.";

/// The name of the companion of the file `name` (none, if that's too long).
pub fn companion(name: &str) -> Option<String> {
    let its_name = alloc::format!("{COMPANION}{name}");
    valid_name(&its_name).then_some(its_name)
}

/// Whose companion `name` is, if it's named as one.
pub fn companion_of(name: &str) -> Option<&str> {
    let (start, rest) = name.split_at_checked(COMPANION.len())?;
    (start.eq_ignore_ascii_case(COMPANION) && !rest.is_empty()).then_some(rest)
}

/// The companion of the file `name` in `data`, if it has one, and what it's
/// to be called once the file is `new_name`.
fn companion_to_move(data: &DirData, name: &str, new_name: &str) -> Result<Option<(Entry, String)>> {
    let Some(found) = find_companion(data, name) else { return Ok(None) };
    Ok(Some((found, companion(new_name).ok_or("the name is too long for a file with attributes")?)))
}

fn find_companion(data: &DirData, name: &str) -> Option<Entry> {
    find_entry(data, &companion(name)?).filter(|e| !e.is_dir)
}

/// Names are compared without regard to case, as on Windows: where they
/// are, the entry made only for the one found (making every entry of a
/// folder to find one made Wine's new prefix half a billion allocations).
fn find_entry(data: &DirData, name: &str) -> Option<Entry> {
    find_in(&data.bytes, name)
}

/// The same, in a directory's slots (also for tests/fat-lookup).
pub(crate) fn find_in(bytes: &[u8], name: &str) -> Option<Entry> {
    let mut found = None;
    each_entry(bytes, |raw, slot, slots| {
        if !raw.is(name) {
            return false;
        }
        found = make_entry(raw.to_string(), slot, slots);
        found.is_some()
    });
    found
}

/// The number (`name_number`) of each name in a directory's slots, and where
/// its own start, in order.
pub(crate) fn numbered(bytes: &[u8]) -> Vec<(u32, u32)> {
    let mut names = Vec::new();
    each_entry(bytes, |raw, _, slots| {
        names.push((raw.number(), slots.start as u32));
        false
    });
    names.sort_unstable();
    names
}

/// What `find_in` says, with what `numbered` says of the same slots.
pub(crate) fn find_numbered(bytes: &[u8], names: &[(u32, u32)], name: &str) -> Option<Entry> {
    let mut found = None;
    each_numbered(bytes, names, name, |raw, slot, slots| {
        found = make_entry(raw.to_string(), slot, slots);
        found.is_some()
    });
    found
}

/// Gives `visit` each entry called `name` as `each_entry` does, till it says
/// true.
fn each_numbered(bytes: &[u8], names: &[(u32, u32)], name: &str, mut visit: impl FnMut(RawName<'_>, &[u8], Range<usize>) -> bool) {
    let number = name_number(name.chars());
    let first = names.partition_point(|&(other, _)| other < number);
    for start in names[first..].iter().take_while(|&&(other, _)| other == number).map(|&(_, start)| start as usize) {
        let mut done = false;
        // (Its own slots alone: the next entry's aren't looked at.)
        each_entry(&bytes[start..], |raw, slot, slots| {
            done = raw.is(name) && visit(raw, slot, start + slots.start..start + slots.end);
            true
        });
        if done {
            return;
        }
    }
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

/// A unique "NAME~1  EXT"-style short name for `name` in this directory.
fn short_name(data: &DirData, name: &str) -> Option<[u8; 11]> {
    let allowed = |c: char| c.is_ascii_alphanumeric() || "$%'-_@~`!(){}^#&".contains(c);
    let clean = |text: &str, len: usize| -> Vec<u8> {
        text.chars()
            .filter(|&c| c != ' ' && c != '.')
            .map(|c| if allowed(c) { c.to_ascii_uppercase() as u8 } else { b'_' })
            .take(len)
            .collect()
    };
    let (base, extension) = name.rsplit_once('.').unwrap_or((name, ""));
    let base = clean(base, 6);
    let extension = clean(extension, 3);
    let taken: alloc::collections::BTreeSet<[u8; 11]> = data
        .bytes
        .chunks(ENTRY_SIZE)
        .take_while(|slot| slot[0] != END_OF_DIRECTORY)
        .filter(|slot| slot[0] != DELETED && slot[11] != LONG_NAME)
        .map(|slot| slot[..11].try_into().unwrap())
        .collect();
    for n in 1..1_000_000u32 {
        let mut short = [b' '; 11];
        let suffix = alloc::format!("~{n}");
        let keep = base.len().min(8 - suffix.len());
        short[..keep].copy_from_slice(&base[..keep]);
        short[keep..keep + suffix.len()].copy_from_slice(suffix.as_bytes());
        short[8..8 + extension.len()].copy_from_slice(&extension);
        if !taken.contains(&short) {
            return Some(short);
        }
    }
    None
}

/// The first run of `count` unused slots in a directory, as a byte offset.
fn free_slots(data: &DirData, count: usize) -> Option<usize> {
    let mut run = 0;
    for (index, slot) in data.bytes.chunks(ENTRY_SIZE).enumerate() {
        if slot[0] == END_OF_DIRECTORY || slot[0] == DELETED {
            run += 1;
            if run == count {
                return Some((index + 1 - count) * ENTRY_SIZE);
            }
        } else {
            run = 0;
        }
    }
    None
}

/// Creates an empty FAT32 filesystem covering all of `device`.
pub fn format(device: &Arc<dyn BlockDevice>, label: &str) -> Result<()> {
    const RESERVED: u64 = 32;
    const FAT_COUNT: u64 = 2;
    const ROOT_CLUSTER: u32 = 2;
    let total = device.sectors();
    if total > u32::MAX as u64 {
        return Err("the disk is too big for FAT32");
    }
    // FAT32 needs at least 65,525 clusters; use the biggest cluster size
    // (up to 4 KiB) that still leaves room for that many, with a margin.
    let sectors_per_cluster = [8, 4, 2, 1]
        .into_iter()
        .find(|&spc| total / spc >= 66_000)
        .ok_or("the disk is too small for FAT32 (it needs at least 33 MiB)")?;
    // Microsoft's formula for the size of each FAT.
    let divisor = (256 * sectors_per_cluster + FAT_COUNT) / 2;
    let fat_sectors = (total - RESERVED + divisor - 1) / divisor;
    let data_start = RESERVED + FAT_COUNT * fat_sectors;

    let mut boot = [0u8; SECTOR_SIZE];
    boot[..3].copy_from_slice(&[0xEB, 0x58, 0x90]); // jump over the parameters
    boot[3..11].copy_from_slice(b"GENESIS ");
    put_u16(&mut boot, 11, SECTOR_SIZE as u16);
    boot[13] = sectors_per_cluster as u8;
    put_u16(&mut boot, 14, RESERVED as u16);
    boot[16] = FAT_COUNT as u8;
    boot[21] = 0xF8; // a fixed disk
    put_u16(&mut boot, 24, 63); // sectors per track and heads, for old tools
    put_u16(&mut boot, 26, 255);
    put_u32(&mut boot, 32, total as u32);
    put_u32(&mut boot, 36, fat_sectors as u32);
    put_u32(&mut boot, 44, ROOT_CLUSTER);
    put_u16(&mut boot, 48, 1); // the FSInfo sector
    put_u16(&mut boot, 50, 6); // the backup boot sector
    boot[64] = 0x80;
    boot[66] = 0x29; // the next three fields are present
    put_u32(&mut boot, 67, 0x2026_0101); // volume serial number
    let mut volume_label = [b' '; 11];
    for (slot, byte) in volume_label.iter_mut().zip(label.bytes()) {
        *slot = byte.to_ascii_uppercase();
    }
    boot[71..82].copy_from_slice(&volume_label);
    boot[82..90].copy_from_slice(b"FAT32   ");
    boot[510..512].copy_from_slice(&[0x55, 0xAA]);

    // FSInfo: free space hints. "Unknown" makes other systems recount.
    let mut info = [0u8; SECTOR_SIZE];
    put_u32(&mut info, 0, 0x4161_5252);
    put_u32(&mut info, 484, 0x6141_7272);
    put_u32(&mut info, 488, u32::MAX);
    put_u32(&mut info, 492, u32::MAX);
    put_u32(&mut info, 508, 0xAA55_0000);

    // Clear the FATs and the root directory's cluster, 256 KiB at a time.
    let zeros = vec![0; 512 * SECTOR_SIZE];
    let mut sector = RESERVED;
    let end = data_start + sectors_per_cluster;
    while sector < end {
        let count = (end - sector).min(512);
        device.write(sector, &zeros[..count as usize * SECTOR_SIZE])?;
        sector += count;
    }
    // Clusters 0 and 1 are reserved; cluster 2, the root, is one cluster long.
    let mut first_fat_sector = [0u8; SECTOR_SIZE];
    put_u32(&mut first_fat_sector, 0, 0x0FFF_FFF8);
    put_u32(&mut first_fat_sector, 4, 0x0FFF_FFFF);
    put_u32(&mut first_fat_sector, 8, 0x0FFF_FFFF);
    for copy in 0..FAT_COUNT {
        device.write(RESERVED + copy * fat_sectors, &first_fat_sector)?;
    }
    for (sector, bytes) in [(0, &boot), (6, &boot), (1, &info), (7, &info)] {
        device.write(sector, bytes)?;
    }
    device.flush()
}
