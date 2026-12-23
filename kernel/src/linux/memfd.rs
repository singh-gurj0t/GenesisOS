//! Memory a Linux program shares, by its descriptor (`memfd_create`), or by
//! a name in /dev/shm (`shm_open`, which opens /dev/shm/NAME: Linux keeps
//! that folder in memory, and so does Genesis, here): with
//! itself mapped twice, with another program it passes the descriptor to,
//! or with the kernel. A Wayland program draws its windows into such
//! memory and passes it to the desktop, which reads the pixels from there.
//!
//! It's pages, kept here as long as a descriptor for it is open (or it's
//! mapped: each program mapping a page has a share of it, see
//! `memory::share_frame`); it's read and written as a file too, and grows
//! and shrinks as one (`ftruncate`). As on Linux, a page is only there once
//! it's touched: a program may make it far bigger than it uses (a terminal
//! reserves room to scroll through), and what's not been written is zeros.
//!
//! A file on a drive mapped shared and writable (MAP_SHARED, PROT_WRITE)
//! is such memory too, filled with the file: every program that maps that
//! file shared while it is gets the same memory (wineserver writes its
//! session's state where the Windows programs read it), and what was
//! written goes back to the file when the last lets go of it. Whoever has
//! the file open to change reads and writes that memory meanwhile, and has
//! what it held afterwards (see `files::Edited`), as on Linux.

use alloc::collections::BTreeMap;
use alloc::string::String;
use alloc::sync::{Arc, Weak};
use alloc::vec::Vec;

use common::layout::PAGE_SIZE;
use spin::Mutex;

use crate::memory;

/// The most one may hold.
const MAX_SIZE: u64 = 1 << 30;

// Seals (`fcntl`'s F_ADD_SEALS): what may no longer be done to it.
const F_SEAL_SEAL: u32 = 1;
const F_SEAL_SHRINK: u32 = 2;
const F_SEAL_GROW: u32 = 4;
const F_SEAL_WRITE: u32 = 8;
const F_SEAL_FUTURE_WRITE: u32 = 16;

pub struct SharedMemory {
    inner: Mutex<Pages>,
    /// The file it's the memory of (a file mapped shared and writable),
    /// where what's in it goes when it's let go of.
    backing: Mutex<Option<String>>,
}

struct Pages {
    /// The frames of the pages touched so far, by page.
    frames: BTreeMap<u64, u64>,
    size: u64,
    seals: u32,
    /// Seals may be added (MFD_ALLOW_SEALING).
    sealable: bool,
}

/// Why it couldn't change: sealed against it (EPERM), or no memory.
#[derive(Debug)]
pub enum Refused {
    Sealed,
    NoMemory,
    TooBig,
}

impl SharedMemory {
    pub fn new(sealable: bool) -> Arc<SharedMemory> {
        Arc::new(SharedMemory { inner: Mutex::new(Pages { frames: BTreeMap::new(), size: 0, seals: 0, sealable }), backing: Mutex::new(None) })
    }

    pub fn size(&self) -> u64 {
        self.inner.lock().size
    }

    /// Makes it `size` bytes: new pages are zeros; what's cut off is gone
    /// (pages a program still has mapped stay its, as they were).
    pub fn resize(&self, size: u64) -> Result<(), Refused> {
        if size > MAX_SIZE {
            return Err(Refused::TooBig);
        }
        let pages = size.div_ceil(PAGE_SIZE);
        let mut inner = self.inner.lock();
        if (size < inner.size && inner.seals & F_SEAL_SHRINK != 0) || (size > inner.size && inner.seals & F_SEAL_GROW != 0) {
            return Err(Refused::Sealed);
        }
        let gone = inner.frames.split_off(&pages);
        // The rest of the last page is zeros, if it grows again.
        if size < inner.size
            && !size.is_multiple_of(PAGE_SIZE)
            && let Some(&frame) = inner.frames.get(&(pages - 1))
        {
            let within = (size % PAGE_SIZE) as usize;
            unsafe { core::ptr::write_bytes((memory::phys_to_virt(frame) as *mut u8).add(within), 0, PAGE_SIZE as usize - within) };
        }
        inner.size = size;
        drop(inner);
        gone.into_values().for_each(memory::release_frame);
        Ok(())
    }

    /// Copies what's at `offset` on into `buffer`: as much as there is
    /// (zeros where nothing's been written).
    pub fn read_at(&self, offset: u64, buffer: &mut [u8]) -> usize {
        let inner = self.inner.lock();
        let count = (inner.size.saturating_sub(offset) as usize).min(buffer.len());
        copy(&inner.frames, offset, count, |page, within, done, piece| match page {
            Some(page) => unsafe { core::ptr::copy_nonoverlapping(page.add(within), buffer[done..].as_mut_ptr(), piece) },
            None => buffer[done..done + piece].fill(0),
        });
        count
    }

    /// The frame of page `page`, made (zeros) if it's not been touched yet;
    /// none past its end, or with no memory left.
    fn frame(inner: &mut Pages, page: u64) -> Option<u64> {
        if page >= inner.size.div_ceil(PAGE_SIZE) {
            return None;
        }
        if let Some(&frame) = inner.frames.get(&page) {
            return Some(frame);
        }
        let frame = memory::allocate_zeroed_frame()?;
        inner.frames.insert(page, frame);
        Some(frame)
    }

    /// Puts `data` at `offset`, growing it to reach that far if need be.
    pub fn write_at(&self, offset: u64, data: &[u8]) -> Result<usize, Refused> {
        let end = offset.checked_add(data.len() as u64).ok_or(Refused::TooBig)?;
        if self.inner.lock().seals & (F_SEAL_WRITE | F_SEAL_FUTURE_WRITE) != 0 {
            return Err(Refused::Sealed);
        }
        if end > self.size() {
            self.resize(end)?;
        }
        let mut inner = self.inner.lock();
        let count = (inner.size.saturating_sub(offset) as usize).min(data.len());
        // (Each page touched is made first.)
        for page in offset / PAGE_SIZE..(offset + count as u64).div_ceil(PAGE_SIZE) {
            Self::frame(&mut inner, page).ok_or(Refused::NoMemory)?;
        }
        copy(&inner.frames, offset, count, |page, within, done, piece| {
            if let Some(page) = page {
                unsafe { core::ptr::copy_nonoverlapping(data[done..].as_ptr(), page.add(within), piece) };
            }
        });
        Ok(count)
    }

    /// The frame of page `page` (made if it's not been touched yet), with a
    /// share taken for whoever maps it, who gives it back with
    /// `memory::release_frame`. None past its end.
    pub fn share_page(&self, page: u64) -> Option<u64> {
        let mut inner = self.inner.lock();
        let frame = Self::frame(&mut inner, page)?;
        memory::share_frame(frame);
        Some(frame)
    }

    /// All that's in it (None if there's no memory for a copy).
    pub fn contents(&self) -> Option<Vec<u8>> {
        let size = self.size() as usize;
        let mut data = Vec::new();
        data.try_reserve_exact(size).ok()?;
        data.resize(size, 0);
        self.read_at(0, &mut data);
        Some(data)
    }

    /// Whether a program may map it to write to it (not sealed against
    /// writing).
    pub fn writable(&self) -> bool {
        self.inner.lock().seals & (F_SEAL_WRITE | F_SEAL_FUTURE_WRITE) == 0
    }

    /// `fcntl`'s F_ADD_SEALS: false if it can't be sealed (or no more).
    pub fn add_seals(&self, seals: u32) -> bool {
        let mut inner = self.inner.lock();
        if !inner.sealable || inner.seals & F_SEAL_SEAL != 0 {
            return false;
        }
        inner.seals |= seals & (F_SEAL_SEAL | F_SEAL_SHRINK | F_SEAL_GROW | F_SEAL_WRITE | F_SEAL_FUTURE_WRITE);
        true
    }

    /// `fcntl`'s F_GET_SEALS (F_SEAL_SEAL alone, if it can't be sealed).
    pub fn seals(&self) -> u32 {
        let inner = self.inner.lock();
        if inner.sealable { inner.seals } else { F_SEAL_SEAL }
    }
}

/// Shared memory by name: /dev/shm's files.
static NAMED: Mutex<BTreeMap<String, Arc<SharedMemory>>> = Mutex::new(BTreeMap::new());
/// The most names /dev/shm holds.
const MAX_NAMED: usize = 1024;

/// Why /dev/shm/NAME couldn't be opened.
pub enum NotOpened {
    /// It isn't there (and wasn't to be made).
    Missing,
    /// It's there, and was to be made new (O_EXCL).
    Exists,
    /// There are too many already.
    Full,
}

/// The shared memory named `name` in /dev/shm: made if it isn't there and
/// `create`; `exclusive`, only if it isn't there.
pub fn open_named(name: &str, create: bool, exclusive: bool) -> Result<Arc<SharedMemory>, NotOpened> {
    let mut named = NAMED.lock();
    match named.get(name) {
        Some(_) if create && exclusive => Err(NotOpened::Exists),
        Some(memory) => Ok(memory.clone()),
        None if !create => Err(NotOpened::Missing),
        None if named.len() >= MAX_NAMED => Err(NotOpened::Full),
        None => {
            let memory = SharedMemory::new(false);
            named.insert(String::from(name), memory.clone());
            Ok(memory)
        }
    }
}

/// Takes the name `name` away (what has it open or mapped keeps it).
pub fn unlink_named(name: &str) -> bool {
    let gone = NAMED.lock().remove(name);
    gone.is_some()
}

/// The size of the shared memory named `name`, if it's there.
pub fn named_size(name: &str) -> Option<u64> {
    let memory = NAMED.lock().get(name).cloned();
    memory.map(|memory| memory.size())
}

/// /dev/shm's names, and their sizes.
pub fn names() -> Vec<(String, u64)> {
    let named: Vec<(String, Arc<SharedMemory>)> = NAMED.lock().iter().map(|(name, memory)| (name.clone(), memory.clone())).collect();
    named.into_iter().map(|(name, memory)| (name, memory.size())).collect()
}

/// Goes over `count` bytes of `frames` from `offset` on, a page's piece at
/// a time: `f(page, where in it, how far along, how many)` (no page: not
/// touched yet).
fn copy(frames: &BTreeMap<u64, u64>, offset: u64, count: usize, mut f: impl FnMut(Option<*mut u8>, usize, usize, usize)) {
    let mut done = 0;
    while done < count {
        let at = offset + done as u64;
        let within = (at % PAGE_SIZE) as usize;
        let piece = (PAGE_SIZE as usize - within).min(count - done);
        let page = frames.get(&(at / PAGE_SIZE)).map(|&frame| memory::phys_to_virt(frame) as *mut u8);
        f(page, within, done, piece);
        done += piece;
    }
}

impl Drop for SharedMemory {
    fn drop(&mut self) {
        // A file's memory: what's in it goes back to the file, if it's
        // still there (a file deleted while mapped, as wineserver's
        // session, has nowhere to go). Only then is it off the list, so
        // whoever maps or reads the file next has it as it was here.
        if let Some(place) = self.backing.get_mut().take() {
            if crate::fs::exists(&place)
                && let Some(data) = self.contents()
            {
                crate::fs::write_back(&place, data);
            }
            let this: *const SharedMemory = self;
            FILE_MEMORY.lock().retain(|(_, memory)| memory.as_ptr() != this);
        }
        for &frame in self.inner.get_mut().frames.values() {
            memory::release_frame(frame);
        }
    }
}

/// Files mapped shared and writable: where each is (in lowercase: FAT
/// ignores case), and its memory, until that's gone back to the file.
static FILE_MEMORY: Mutex<Vec<(String, Weak<SharedMemory>)>> = Mutex::new(Vec::new());

/// The memory the file at `place` is mapped shared as, if it is.
pub fn file_memory(place: &str) -> Option<Arc<SharedMemory>> {
    if FILE_MEMORY.lock().is_empty() {
        return None;
    }
    let key = place.to_ascii_lowercase();
    loop {
        match FILE_MEMORY.lock().iter().find(|(at, _)| *at == key) {
            None => return None,
            Some((_, memory)) => {
                if let Some(memory) = memory.upgrade() {
                    return Some(memory);
                }
            }
        }
        // Another thread has just let go of it, and is giving it back to
        // the file (see `Drop`): the file has it in a moment.
        crate::scheduler::yield_now();
    }
}

/// New memory for the file at `place`, mapped shared and writable, holding
/// `contents` (its changes go back there: see `Drop`).
pub fn new_file_memory(place: &str, contents: &[u8]) -> Result<Arc<SharedMemory>, Refused> {
    let memory = SharedMemory::new(false);
    memory.resize(contents.len() as u64)?;
    memory.write_at(0, contents)?;
    *memory.backing.lock() = Some(String::from(place));
    FILE_MEMORY.lock().push((place.to_ascii_lowercase(), Arc::downgrade(&memory)));
    Ok(memory)
}
