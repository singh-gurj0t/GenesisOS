//! A Linux program's memory: the areas it has, each with what may be done
//! with it (read, write, run), made and changed by `mmap`, `munmap`,
//! `mprotect`, `mremap` and `brk`. Memory is given a page at a time, when
//! the program (or a system call for it) first touches it: Linux programs
//! often ask for far more than they use. A file on a drive shows its pages
//! in the page cache (see fs/cache.rs), read from the drive as they're
//! first touched and shared with every program that maps the file: mapped
//! private, a page is the cache's until the program writes to it and gets
//! a copy of its own, as on Linux. Shared memory (`memfd_create`) mapped
//! MAP_SHARED is its very pages, which whoever else maps them sees change.
//! (A file open to change, which isn't on the drive as it is, is copied
//! when it's mapped.)
//!
//! The pages themselves are the process's (see `Process::linux_install`
//! and the rest); this keeps the areas. Pages are only given back with the
//! areas' lock let go, as cores are asked to forget them then.

use alloc::collections::BTreeMap;
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::ops::Range;

use common::layout::PAGE_SIZE;
use common::paging::{COPY_ON_WRITE, USER, WRITABLE};

use crate::sync::Mutex;
use super::{EACCES, EBADF, EEXIST, EFAULT, EINVAL, ENODEV, ENOMEM, EPERM, Errno};
use super::SharedMemory;
use crate::files::{Edit, OpenFile, Shared};
use crate::fs;
use crate::memory;
use crate::process::{self, Process};
use crate::scheduler;

pub const PROT_READ: u64 = 1;
pub const PROT_WRITE: u64 = 2;
pub const PROT_EXEC: u64 = 4;
const PROT_GROWS: u64 = 0x0300_0000;

const MAP_TYPE: u64 = 0x0F;
const MAP_PRIVATE: u64 = 0x02;
const MAP_FIXED: u64 = 0x10;
const MAP_ANONYMOUS: u64 = 0x20;
const MAP_32BIT: u64 = 0x40;
const MAP_FIXED_NOREPLACE: u64 = 0x10_0000;

/// Where a Linux program may have memory: up to just below its stack
/// (Genesis's own programs keep windows and threads' stacks up there;
/// Linux programs have neither).
const ROOM: Range<u64> = 0x1_0000..process::STACK_TOP - process::LINUX_STACK - PAGE_SIZE;
/// Where its blocks go when it doesn't say.
const BLOCKS: Range<u64> = process::MAP_AREA..process::MAP_AREA_END;
/// Where they go for MAP_32BIT: the second gigabyte, as on Linux.
const LOW_BLOCKS: Range<u64> = 0x4000_0000..0x8000_0000;
/// Where its heap (`brk`) may be.
const HEAP: Range<u64> = process::HEAP_AREA..process::HEAP_AREA + (1 << 30);
/// Linux's own limit on how many areas a program may have.
const MAX_AREAS: usize = 65_530;
/// How much of a file is read at a time into the memory it's mapped to.
const PIECE: usize = 256 * 1024;
/// How many pages of a file are read at once, at most, to have one (see
/// fs/cache.rs).
const READ_AT_ONCE: u64 = 16;

/// What a mapping shows (see `Areas::mappings`): shared memory, or a
/// file's pages in the page cache (fs/cache.rs).
pub trait Pages: Send + Sync {
    /// Page `page`'s frame, with a share taken for whoever maps it (given
    /// back with `memory::release_frame`), if it's there to have at once.
    /// None past its end, or if it must be read first.
    fn share_page(&self, page: u64) -> Option<u64>;

    /// The same, reading it first if need be: from a drive, so it's called
    /// with no locks held. None past its end, or if it can't be read.
    fn load_page(&self, page: u64) -> Option<u64> {
        self.share_page(page)
    }

    /// How many bytes there are.
    fn size(&self) -> u64;

    /// Whether it may never be written through a mapping (a file opened
    /// only to read): mapped shared, it can't be made writable.
    fn read_only(&self) -> bool {
        false
    }
}

impl Pages for SharedMemory {
    fn share_page(&self, page: u64) -> Option<u64> {
        SharedMemory::share_page(self, page)
    }

    fn size(&self) -> u64 {
        SharedMemory::size(self)
    }
}

/// How memory with no page there yet, or only one to read, was touched.
#[derive(Clone, Copy)]
pub struct Touch {
    pub write: bool,
    /// To run it.
    pub fetch: bool,
}

/// What came of it (see `fill`).
#[derive(Clone, Copy, PartialEq)]
pub enum Filled {
    /// There's a page there now.
    Yes,
    /// It may not be used so.
    No,
    /// It may, but there's no memory left for its page.
    NoMemory,
}

impl From<bool> for Filled {
    fn from(yes: bool) -> Filled {
        if yes { Filled::Yes } else { Filled::No }
    }
}

/// An area a program starts with (a segment of it or of its loader, its
/// stack): where it starts and ends, what may be done with it, and, if it
/// shows a file's pages (mapped private), the file and the place in it
/// that `start` shows.
pub struct InitialArea {
    pub start: u64,
    pub end: u64,
    pub prot: u64,
    pub file: Option<(Arc<dyn Pages>, u64)>,
}

#[derive(Clone, Copy)]
struct Area {
    end: u64,
    prot: u64,
    /// Holds a file's part, so its pages can't go back and come back as
    /// zeros (`madvise`).
    from_file: bool,
    /// The pages of shared memory, or of a file, it shows: which (see
    /// `Areas::mappings`). Past their end, touching one is a fault, as on
    /// Linux. Mapped private, its pages are theirs too, until the program
    /// writes to one and gets a copy of its own.
    shared: Option<u32>,
    /// Being changed: it can't be used, or changed again, meanwhile.
    busy: bool,
}

/// A program's areas of memory (by where each starts), and its break.
#[derive(Clone)]
pub struct Areas {
    map: BTreeMap<u64, Area>,
    brk: u64,
    /// The shared memory and files areas show, by number.
    mappings: BTreeMap<u32, Mapping>,
    next_mapping: u32,
    /// Mappings that areas taken out (`claim`) showed, which may show in
    /// none now (see `unused_mappings`).
    dropped: Vec<u32>,
}

/// Shared memory, or a file, that areas show.
#[derive(Clone)]
struct Mapping {
    pages: Arc<dyn Pages>,
    /// Where its start would be: an address minus this is the place in it.
    origin: u64,
    /// Mapped private: copied page by page as it's written.
    private: bool,
    /// The file it's the memory of, open as long as it's mapped. Letting go
    /// of it may save it: never with the areas locked. (The page cache's
    /// pages keep their file in use themselves; the last to let go of one
    /// that's been deleted takes it off the drive, so that's never done with
    /// the areas locked either.)
    file: Option<Arc<Edit>>,
}

impl Areas {
    /// The areas a program starts with (its segments, its stack).
    pub fn new(initial: &[InitialArea]) -> Areas {
        let mut areas = Areas { map: BTreeMap::new(), brk: HEAP.start, mappings: BTreeMap::new(), next_mapping: 0, dropped: Vec::new() };
        for area in initial {
            let shared = area.file.as_ref().map(|(pages, offset)| {
                areas.add_mapping(Mapping { pages: pages.clone(), origin: area.start.wrapping_sub(*offset), private: true, file: None })
            });
            areas.map.insert(area.start, Area { end: area.end, prot: area.prot, from_file: true, shared, busy: false });
        }
        areas
    }

    /// The area `address` is in.
    fn at(&self, address: u64) -> Option<(u64, Area)> {
        let (&start, &area) = self.map.range(..=address).next_back()?;
        (address < area.end).then_some((start, area))
    }

    /// Whether no area is anywhere between `start` and `end`.
    fn is_free(&self, start: u64, end: u64) -> bool {
        self.map.range(..end).next_back().is_none_or(|(_, area)| area.end <= start)
    }

    /// Whether areas cover everything from `start` to `end`, none busy.
    fn covers(&self, start: u64, end: u64) -> bool {
        let mut at = start;
        while at < end {
            match self.at(at) {
                Some((_, area)) if !area.busy => at = area.end,
                _ => return false,
            }
        }
        true
    }

    /// Whether any area between `start` and `end` is busy.
    fn busy(&self, start: u64, end: u64) -> bool {
        self.at(start).is_some_and(|(_, area)| area.busy) || self.map.range(start..end).any(|(_, area)| area.busy)
    }

    /// Makes sure no area spans `at`: one that does becomes two.
    fn split(&mut self, at: u64) {
        if let Some((start, area)) = self.at(at)
            && start < at
        {
            self.map.insert(start, Area { end: at, ..area });
            self.map.insert(at, area);
        }
    }

    /// Takes out whatever is between `start` and `end`, and puts a busy
    /// area there instead, for the caller to change the pages of.
    fn claim(&mut self, start: u64, end: u64) -> Result<(), Errno> {
        if self.map.len() + 3 > MAX_AREAS || self.busy(start, end) {
            return Err(ENOMEM);
        }
        self.split(start);
        self.split(end);
        let inside: Vec<u64> = self.map.range(start..end).map(|(&at, _)| at).collect();
        for at in inside {
            if let Some(Area { shared: Some(id), .. }) = self.map.remove(&at)
                && !self.dropped.contains(&id)
            {
                self.dropped.push(id);
            }
        }
        self.map.insert(start, Area { end, prot: 0, from_file: false, shared: None, busy: true });
        Ok(())
    }

    fn add_mapping(&mut self, mapping: Mapping) -> u32 {
        let id = self.next_mapping;
        self.next_mapping = self.next_mapping.wrapping_add(1);
        self.mappings.insert(id, mapping);
        id
    }

    /// Takes out the shared memory and files no area shows any more, for the
    /// caller to let go of once the areas aren't locked (see
    /// `Mapping::file`): of those that areas taken out showed (with files
    /// mapped through the page cache, a program has a mapping for each, and
    /// looking at every area for each `munmap` made it twenty times slower).
    #[must_use]
    fn unused_mappings(&mut self) -> Vec<Mapping> {
        let mut unused = Vec::new();
        for id in core::mem::take(&mut self.dropped) {
            if !self.map.values().any(|area| area.shared == Some(id)) {
                unused.extend(self.mappings.remove(&id));
            }
        }
        unused
    }

    /// Takes out the program's hold on the files it has mapped shared, for
    /// the caller to let go of: it's ending.
    pub fn take_files(&mut self) -> Vec<Arc<Edit>> {
        self.mappings.values_mut().filter_map(|mapping| mapping.file.take()).collect()
    }

    /// A free place within `room` for `size` bytes, with an unused page
    /// either side of it (so running off a block's end faults).
    fn gap(&self, size: u64, room: Range<u64>) -> Option<u64> {
        let mut start = room.start;
        for (&at, area) in self.map.range(..room.end) {
            if area.end + PAGE_SIZE <= start {
                continue;
            }
            if at >= start.checked_add(size)? + PAGE_SIZE {
                break;
            }
            start = area.end + PAGE_SIZE;
        }
        (start.checked_add(size)? <= room.end).then_some(start)
    }
}

/// What a page may be used for, in its flags: a page the program may do
/// nothing with is kept out of its reach (not USER), its contents kept.
fn flags_for(prot: u64) -> u64 {
    let mut flags = if prot == 0 { 0 } else { USER };
    if prot & PROT_WRITE != 0 {
        flags |= WRITABLE;
    }
    if prot & PROT_EXEC == 0 {
        flags |= memory::no_execute();
    }
    flags
}

/// What a program segment's flags (ELF's: 1 run, 2 write, 4 read) say may
/// be done with its memory (it may always be read).
pub fn prot_of_segment(flags: u32) -> u64 {
    let mut prot = PROT_READ;
    if flags & 2 != 0 {
        prot |= PROT_WRITE;
    }
    if flags & 1 != 0 {
        prot |= PROT_EXEC;
    }
    prot
}

fn whole_pages(len: u64) -> Result<u64, Errno> {
    len.checked_next_multiple_of(PAGE_SIZE).ok_or(ENOMEM)
}

fn in_room(start: u64, end: u64) -> bool {
    ROOM.start <= start && start < end && end <= ROOM.end
}

/// A block of memory: zero-filled, or holding a part of a file (`offset`
/// on, in the file open as `descriptor`). Where the program asks
/// (`MAP_FIXED`, replacing what's there), or anywhere (where it hints, if
/// that's free). Zero-filled and MAP_SHARED, it's the program's and the
/// copies' that `fork` makes of it, together.
#[allow(clippy::too_many_arguments)]
pub fn mmap(process: &Process, areas: &Mutex<Areas>, hint: u64, len: u64, prot: u64, flags: u64, descriptor: i64, offset: u64) -> Result<u64, Errno> {
    if len == 0 || !offset.is_multiple_of(PAGE_SIZE) || prot & !(PROT_READ | PROT_WRITE | PROT_EXEC) != 0 || !(1..=3).contains(&(flags & MAP_TYPE)) {
        return Err(EINVAL);
    }
    let size = whole_pages(len)?;
    let mut shared: Option<Arc<dyn Pages>> = None;
    // The file it's the memory of, if it is.
    let mut of_file = None;
    // Shared memory mapped private: its pages, until written. Linux shows
    // a file mapped private as it is (changed by others too) until the
    // program writes to a page, and Wine counts on that: its programs read
    // what wineserver writes in the session's memory so.
    let mut private = false;
    let offset = if flags & MAP_ANONYMOUS != 0 { 0 } else { offset };
    if flags & MAP_ANONYMOUS != 0 && flags & MAP_TYPE != MAP_PRIVATE {
        shared = Some(SharedMemory::unnamed(size) as Arc<dyn Pages>);
    }
    let file = if flags & MAP_ANONYMOUS == 0 {
        let file = super::file(process, u64::try_from(descriptor).map_err(|_| EBADF)?)?;
        // (Mapped, it can be read, so it has to be open to read.)
        if file.status() & super::WRITES_ONLY != 0 {
            return Err(EACCES);
        }
        let sharing = flags & MAP_TYPE != MAP_PRIVATE;
        let mut opened = file.lock();
        // (Opened to read and write, written as it goes: made whole first.)
        if matches!(*opened, OpenFile::Writing(_)) && file.status() & super::READS_TOO != 0 {
            opened.make_editable().map_err(super::errno)?;
        }
        match &mut *opened {
            // Opened to read only: not to be written (as on Linux).
            OpenFile::Reading { .. } if sharing && prot & PROT_WRITE != 0 => return Err(EACCES),
            OpenFile::Editing { file: edit, .. } if sharing && prot & PROT_WRITE != 0 && !edit.writes() => return Err(EACCES),
            // A file someone writes to, mapped shared, is memory every
            // program mapping it shares, its changes going to the file (see
            // memfd.rs); mapped private while it is, it shows that too.
            OpenFile::Editing { file: edit, .. } if sharing || edit.memory().is_some() => {
                shared = Some(edit.map().map_err(|_| ENOMEM)? as Arc<dyn Pages>);
                of_file = Some(Arc::new(edit.mapped(sharing)));
                private = !sharing;
            }
            // The file's pages in the page cache, as they're touched.
            OpenFile::Reading { file: reader, .. } if let Some(cached) = fs::cache::map(reader) => {
                (shared, private) = (Some(cached as Arc<dyn Pages>), !sharing);
            }
            // (Not cached, or someone's writing to it: a copy, read in now.)
            OpenFile::Reading { .. } | OpenFile::Editing { .. } => {}
            OpenFile::Memory { memory, .. } if flags & MAP_TYPE != MAP_PRIVATE => {
                if prot & PROT_WRITE != 0 && !memory.writable() {
                    return Err(EPERM);
                }
                shared = Some(memory.clone() as Arc<dyn Pages>);
            }
            OpenFile::Memory { memory, .. } => (shared, private) = (Some(memory.clone() as Arc<dyn Pages>), true),
            // A sound stream's buffer, to write into (see sound.rs).
            OpenFile::SoundPcm(pcm) => shared = Some(pcm.mapping(offset, len)? as Arc<dyn Pages>),
            // A buffer of the graphics chip's (see drm.rs).
            OpenFile::RenderNode(client) => shared = Some(super::drm::mapping(client, offset, len)? as Arc<dyn Pages>),
            OpenFile::Writing(_) => return Err(EACCES),
            _ => return Err(ENODEV),
        }
        drop(opened);
        Some(file)
    } else {
        None
    };

    let start = {
        let mut areas = areas.lock();
        let start = if flags & (MAP_FIXED | MAP_FIXED_NOREPLACE) != 0 {
            let end = hint.checked_add(size).ok_or(ENOMEM)?;
            if !hint.is_multiple_of(PAGE_SIZE) {
                return Err(EINVAL);
            }
            if !in_room(hint, end) {
                return Err(ENOMEM);
            }
            if flags & MAP_FIXED == 0 && !areas.is_free(hint, end) {
                return Err(EEXIST);
            }
            hint
        } else {
            let wanted = hint / PAGE_SIZE * PAGE_SIZE;
            let free = |end: u64| in_room(wanted - PAGE_SIZE, end + PAGE_SIZE) && areas.is_free(wanted - PAGE_SIZE, end + PAGE_SIZE);
            match wanted.checked_add(size) {
                Some(end) if wanted > ROOM.start && free(end) => wanted,
                _ => areas.gap(size, if flags & MAP_32BIT != 0 { LOW_BLOCKS } else { BLOCKS }).ok_or(ENOMEM)?,
            }
        };
        areas.claim(start, start + size)?;
        start
    };
    let pages = size / PAGE_SIZE;
    // What was there goes (it's MAP_FIXED's to replace).
    process.linux_drop(start, pages);
    let filled = match (&shared, &file) {
        // Its pages themselves, each as it's touched.
        (Some(_), _) => Ok(()),
        (None, Some(file)) => read_in(process, file, start, size, offset, flags_for(prot)),
        (None, None) => Ok(()),
    };
    if let Err(code) = filled {
        process.linux_drop(start, pages);
        areas.lock().map.remove(&start);
        return Err(code);
    }
    let mut held = areas.lock();
    let mapping = shared.map(|pages| held.add_mapping(Mapping { pages, origin: start.wrapping_sub(offset), private, file: of_file }));
    held.map.insert(start, Area { end: start + size, prot, from_file: file.is_some(), shared: mapping, busy: false });
    // (What MAP_FIXED replaced may have been the last to show some.)
    let unused = held.unused_mappings();
    drop(held);
    drop(unused);
    Ok(start)
}

/// Reads the file's part (`offset` on) into the memory from `start` on, of
/// `size` bytes: as much as the file has (the rest stays zero, a page at a
/// time as it's touched).
fn read_in(process: &Process, file: &Shared, start: u64, size: u64, offset: u64, flags: u64) -> Result<(), Errno> {
    let mut file = file.lock();
    if let OpenFile::Memory { memory, .. } = &*file {
        // A private copy of shared memory.
        let length = memory.size().saturating_sub(offset).min(size) as usize;
        let mut copy = Vec::new();
        copy.try_reserve_exact(length).map_err(|_| ENOMEM)?;
        copy.resize(length, 0);
        memory.read_at(offset, &mut copy);
        return process.linux_install(start, &copy, flags).map_err(|_| ENOMEM);
    }
    if let OpenFile::Editing { file: editor, .. } = &*file {
        // (A copy of it as it is now, changes and all.)
        let length = editor.size().saturating_sub(offset).min(size) as usize;
        let mut copy = Vec::new();
        copy.try_reserve_exact(length).map_err(|_| ENOMEM)?;
        copy.resize(length, 0);
        editor.read_at(offset, &mut copy);
        return process.linux_install(start, &copy, flags).map_err(|_| ENOMEM);
    }
    let OpenFile::Reading { file: reader, .. } = &mut *file else {
        return Err(EACCES);
    };
    let length = reader.size().saturating_sub(offset).min(size);
    let mut piece = Vec::new();
    piece.try_reserve_exact(PIECE).map_err(|_| ENOMEM)?;
    piece.resize(PIECE.min(length as usize), 0);
    let mut done = 0;
    while done < length {
        let want = (length - done).min(PIECE as u64) as usize;
        let mut got = 0;
        while got < want {
            match reader.read_at(offset + done + got as u64, &mut piece[got..want]).map_err(super::errno)? {
                0 => break,
                count => got += count,
            }
        }
        if got == 0 {
            break;
        }
        process.linux_install(start + done, &piece[..got], flags).map_err(|_| ENOMEM)?;
        done += got as u64;
        if got < want {
            break;
        }
    }
    Ok(())
}

/// Gives back the memory between `address` and `len` on (what of it the
/// program has).
pub fn munmap(process: &Process, areas: &Mutex<Areas>, address: u64, len: u64) -> Result<u64, Errno> {
    let end = address.checked_add(whole_pages(len)?).ok_or(EINVAL)?;
    if !address.is_multiple_of(PAGE_SIZE) || len == 0 || end > ROOM.end + process::LINUX_STACK + PAGE_SIZE {
        return Err(EINVAL);
    }
    release(process, areas, address, end)?;
    Ok(0)
}

/// Takes the areas between `start` and `end` out, and gives their pages back.
fn release(process: &Process, areas: &Mutex<Areas>, start: u64, end: u64) -> Result<(), Errno> {
    areas.lock().claim(start, end)?;
    process.linux_drop(start, (end - start) / PAGE_SIZE);
    let mut held = areas.lock();
    held.map.remove(&start);
    let unused = held.unused_mappings();
    drop(held);
    drop(unused);
    Ok(())
}

/// Changes what may be done with the memory between `address` and `len`
/// on, all of which the program must have.
pub fn mprotect(process: &Process, areas: &Mutex<Areas>, address: u64, len: u64, prot: u64) -> Result<u64, Errno> {
    let prot = prot & !PROT_GROWS;
    if !address.is_multiple_of(PAGE_SIZE) || prot & !(PROT_READ | PROT_WRITE | PROT_EXEC) != 0 {
        return Err(EINVAL);
    }
    let end = address.checked_add(whole_pages(len)?).ok_or(ENOMEM)?;
    if len == 0 {
        return Ok(0);
    }
    {
        let mut areas = areas.lock();
        if !areas.covers(address, end) || areas.map.len() + 2 > MAX_AREAS {
            return Err(ENOMEM);
        }
        // (A file opened only to read, mapped shared: its pages are the
        // page cache's, which no program may write, as on Linux.)
        let first = areas.at(address).map_or(address, |(start, _)| start);
        let read_only = |id: &u32| areas.mappings.get(id).is_some_and(|mapping| !mapping.private && mapping.pages.read_only());
        if prot & PROT_WRITE != 0 && areas.map.range(first..end).any(|(_, area)| area.shared.as_ref().is_some_and(read_only)) {
            return Err(EACCES);
        }
        areas.split(address);
        areas.split(end);
        for (_, area) in areas.map.range_mut(address..end) {
            area.prot = prot;
        }
    }
    process.linux_protect(address, (end - address) / PAGE_SIZE, flags_for(prot));
    Ok(0)
}

/// Makes the block at `old` (`old_len` bytes, in one area) `new_len`
/// bytes: where it is if there's room (or it's smaller), else (with
/// MREMAP_MAYMOVE) somewhere else, its pages moved (not copied).
pub fn mremap(process: &Process, areas: &Mutex<Areas>, old: u64, old_len: u64, new_len: u64, flags: u64) -> Result<u64, Errno> {
    const MAYMOVE: u64 = 1;
    if !old.is_multiple_of(PAGE_SIZE) || old_len == 0 || new_len == 0 || flags & !MAYMOVE != 0 {
        return Err(EINVAL);
    }
    let (old_size, new_size) = (whole_pages(old_len)?, whole_pages(new_len)?);
    let old_end = old.checked_add(old_size).ok_or(EFAULT)?;
    let mut held = areas.lock();
    let (_, area) = held.at(old).filter(|(_, area)| !area.busy && area.end >= old_end).ok_or(EFAULT)?;
    if new_size <= old_size {
        drop(held);
        if new_size < old_size {
            release(process, areas, old + new_size, old_end)?;
        }
        return Ok(old);
    }
    let grown_end = old.checked_add(new_size).ok_or(ENOMEM)?;
    if area.end == old_end && in_room(old, grown_end) && held.is_free(old_end, grown_end) && held.map.len() < MAX_AREAS {
        held.map.insert(old_end, Area { end: grown_end, ..area });
        return Ok(old);
    }
    if flags & MAYMOVE == 0 {
        return Err(ENOMEM);
    }
    // (Kept here: while its pages move, no area shows it.)
    let mapping = area.shared.and_then(|id| held.mappings.get(&id).cloned());
    let to = held.gap(new_size, BLOCKS).ok_or(ENOMEM)?;
    held.claim(to, to + new_size)?;
    if let Err(code) = held.claim(old, old_end) {
        held.map.remove(&to);
        return Err(code);
    }
    drop(held);
    let moved = process.linux_move(old, to, old_size / PAGE_SIZE);
    let mut held = areas.lock();
    held.map.remove(&old);
    held.map.remove(&to);
    match moved {
        Ok(()) => {
            // Shared memory moved shows the same places in it.
            let shared = mapping.map(|mapping| {
                let offset = old.wrapping_sub(mapping.origin);
                held.add_mapping(Mapping { origin: to.wrapping_sub(offset), ..mapping })
            });
            held.map.insert(to, Area { end: to + new_size, busy: false, shared, ..area });
            let unused = held.unused_mappings();
            drop(held);
            drop(unused);
            Ok(to)
        }
        Err(_) => {
            let shared = mapping.map(|mapping| held.add_mapping(mapping));
            held.map.insert(old, Area { end: old_end, busy: false, shared, ..area });
            Err(ENOMEM)
        }
    }
}

/// Moves the program's break (where its heap ends), its memory given as
/// it's touched. Linux answers with the break, which stays where it was if
/// it can't move.
pub fn brk(process: &Process, areas: &Mutex<Areas>, wanted: u64) -> u64 {
    let mut held = areas.lock();
    let now = held.brk;
    if !(HEAP.start..=HEAP.end).contains(&wanted) {
        return now;
    }
    let (end, new_end) = (now.next_multiple_of(PAGE_SIZE), wanted.next_multiple_of(PAGE_SIZE));
    if new_end > end {
        if !held.is_free(end, new_end) || held.map.len() >= MAX_AREAS {
            return now;
        }
        // The heap's area grows, if the last piece is its.
        let start = match held.map.range(..end).next_back() {
            Some((&at, area)) if area.end == end && at >= HEAP.start && !area.busy && !area.from_file => at,
            _ => end,
        };
        held.map.insert(start, Area { end: new_end, prot: PROT_READ | PROT_WRITE, from_file: false, shared: None, busy: false });
    } else if new_end < end {
        drop(held);
        if release(process, areas, new_end, end).is_err() {
            return now;
        }
        held = areas.lock();
    }
    held.brk = wanted;
    wanted
}

/// Advice about memory: what isn't a file's may go back (MADV_DONTNEED,
/// MADV_FREE), coming back as zeros when it's next touched, as on Linux.
/// Memory others may have the same in (MADV_MERGEABLE) is looked at soon
/// (all memory is in time: see process/merge.rs). Other advice is taken
/// and changes nothing.
pub fn madvise(process: &Process, areas: &Mutex<Areas>, address: u64, len: u64, advice: u64) -> Result<u64, Errno> {
    const DONTNEED: u64 = 4;
    const FREE: u64 = 8;
    const MERGEABLE: u64 = 12;
    if !address.is_multiple_of(PAGE_SIZE) {
        return Err(EINVAL);
    }
    let end = address.checked_add(whole_pages(len)?).ok_or(EINVAL)?;
    if advice != DONTNEED && advice != FREE {
        if advice == MERGEABLE {
            crate::process::merge::asked();
        }
        return Ok(0);
    }
    let going: Vec<(u64, u64)> = {
        let held = areas.lock();
        if !held.covers(address, end) {
            return Err(ENOMEM);
        }
        let first = held.at(address).map_or(address, |(start, _)| start);
        held.map
            .range(first..end)
            .filter(|(_, area)| !area.from_file && area.shared.is_none())
            .map(|(&start, area)| (start.max(address), area.end.min(end)))
            .collect()
    };
    for (start, end) in going {
        process.linux_drop(start, (end - start) / PAGE_SIZE);
    }
    Ok(0)
}

/// Makes sure what the program wrote to files through the memory they're
/// mapped as there is on their drives for good (`msync`). (Only if it's to
/// wait for that: as on Linux, MS_ASYNC does nothing.)
pub fn msync(areas: &Mutex<Areas>, address: u64, len: u64, flags: u64) -> Result<u64, Errno> {
    const ASYNC: u64 = 1;
    const INVALIDATE: u64 = 2;
    const SYNC: u64 = 4;
    if !address.is_multiple_of(PAGE_SIZE) || flags & !(ASYNC | INVALIDATE | SYNC) != 0 || flags & (ASYNC | SYNC) == ASYNC | SYNC {
        return Err(EINVAL);
    }
    let end = address.checked_add(whole_pages(len)?).ok_or(ENOMEM)?;
    let (mut files, mut mapped): (Vec<Arc<Edit>>, u64) = (Vec::new(), address);
    {
        let held = areas.lock();
        while let Some((_, area)) = held.at(mapped).filter(|_| mapped < end) {
            mapped = area.end;
            let file = area.shared.and_then(|id| held.mappings.get(&id)).filter(|mapping| !mapping.private).and_then(|mapping| mapping.file.clone());
            files.extend(file.filter(|file| !files.iter().any(|other| Arc::ptr_eq(other, file))));
        }
    }
    if flags & SYNC != 0 {
        files.iter().try_for_each(|file| file.save_for_good()).map_err(super::errno)?;
    }
    if mapped < end { Err(ENOMEM) } else { Ok(0) }
}

/// Which pages from `address` are in memory (`mincore`): a byte for each,
/// 1 if it is, handed to `put` a page of them at a time (with where they
/// go). Pages are given as they're first touched, so one not yet touched
/// says 0, as one swapped out would on Linux (a file's too, though the page
/// cache may have it: Linux says 1 then).
pub fn mincore(process: &Process, areas: &Mutex<Areas>, address: u64, len: u64, mut put: impl FnMut(u64, &[u8]) -> Result<(), Errno>) -> Result<u64, Errno> {
    if !address.is_multiple_of(PAGE_SIZE) {
        return Err(EINVAL);
    }
    let end = address.checked_add(whole_pages(len)?).ok_or(EINVAL)?;
    if !areas.lock().covers(address, end) {
        return Err(ENOMEM);
    }
    let pages = (end - address) / PAGE_SIZE;
    for first in (0..pages).step_by(PAGE_SIZE as usize) {
        let last = (first + PAGE_SIZE).min(pages);
        let bytes: Vec<u8> = (first..last).map(|n| process.linux_page(address + n * PAGE_SIZE).is_some() as u8).collect();
        put(first, &bytes)?;
    }
    Ok(0)
}

/// The program or a system call for it touched memory at `address` that has
/// no page: if it's in an area that may be used so, a page goes there
/// (zero-filled, or shared memory's or a file's). A file's page that has to
/// be read from its drive first (`may_read`) is read with the areas' lock let
/// go, as that may take a while. `reserve`: with some of the memory that's
/// left for the kernel, if there's no other.
pub fn fill(process: &Process, areas: &Mutex<Areas>, address: u64, touch: Touch, may_read: bool, reserve: bool) -> Filled {
    let page = address / PAGE_SIZE * PAGE_SIZE;
    // A page read for the mapping (by number): its frame, with a share.
    let mut read: Option<(u32, u64)> = None;
    let mut reads = 0;
    let filled = loop {
        let held = areas.lock();
        let Some((_, area)) = held.at(page) else { break Filled::No };
        if area.busy || area.prot == 0 || (touch.write && area.prot & PROT_WRITE == 0) || (touch.fetch && area.prot & PROT_EXEC == 0) {
            break Filled::No;
        }
        // Shared memory's page or a file's, unless that's past its end.
        if let Some(id) = area.shared
            && process.linux_page(page).is_none()
        {
            let Some(mapping) = held.mappings.get(&id) else { break Filled::No };
            let index = page.wrapping_sub(mapping.origin) / PAGE_SIZE;
            let frame = match read.take() {
                Some((from, frame)) if from == id => Some(frame),
                other => {
                    // (Another mapping is there now.)
                    if let Some((_, frame)) = other {
                        memory::release_frame(frame);
                    }
                    mapping.pages.share_page(index)
                }
            };
            let Some(frame) = frame else {
                reads += 1;
                if !may_read || reads > 3 {
                    break Filled::No;
                }
                // Read, with the lock let go; then all again, the area
                // perhaps changed meanwhile.
                let pages = mapping.pages.clone();
                drop(held);
                match pages.load_page(index) {
                    Some(frame) => {
                        read = Some((id, frame));
                        continue;
                    }
                    None if index >= pages.size().div_ceil(PAGE_SIZE) => break Filled::No,
                    // (It would be there, but for memory to read it into.)
                    None if !memory::room_for_program(READ_AT_ONCE) => break Filled::NoMemory,
                    // Memory came free only just now, or it can't be read:
                    // tried again, to know.
                    None => continue,
                }
            };
            if !mapping.private {
                break process.linux_share(page, &[frame], flags_for(area.prot), reserve);
            }
            // Mapped private: their page, read-only, until it's written
            // (then copied: see `Process::linux_fill`, below).
            let shared = process.linux_share(page, &[frame], (flags_for(area.prot) & !WRITABLE) | COPY_ON_WRITE, reserve);
            if shared != Filled::Yes {
                break shared;
            }
        }
        // (The lock stays held, so the area can't go meanwhile.)
        break process.linux_fill(page, flags_for(area.prot), touch.write, reserve);
    };
    if let Some((_, frame)) = read {
        memory::release_frame(frame);
    }
    filled
}

/// Copies `bytes`, all in one page of a program's memory at `address`, from
/// there (or there, if `write`), for another program: as `fill` says, only
/// what that program could read (or write) itself. Returns whether it was
/// copied.
pub fn copy(process: &Process, areas: &Mutex<Areas>, address: u64, bytes: &mut [u8], write: bool) -> bool {
    // (Once more if its own threads change the page between the two.)
    for _ in 0..4 {
        if fill(process, areas, address, Touch { write, fetch: false }, true, true) != Filled::Yes {
            // Being changed just now, or nothing to use there.
            if !areas.lock().at(address).is_some_and(|(_, area)| area.busy) {
                return false;
            }
        } else if process.linux_copy(address, bytes, write) {
            return true;
        }
        scheduler::yield_now();
    }
    false
}
