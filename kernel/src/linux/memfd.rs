//! Memory a Linux program shares, by its descriptor (`memfd_create`): with
//! itself mapped twice, with another program it passes the descriptor to,
//! or with the kernel. A Wayland program draws its windows into such
//! memory and passes it to the desktop, which reads the pixels from there.
//!
//! It's pages, kept here as long as a descriptor for it is open (or it's
//! mapped: each program mapping a page has a share of it, see
//! `memory::share_frame`); it's read and written as a file too, and grows
//! and shrinks as one (`ftruncate`).

use alloc::sync::Arc;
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
}

struct Pages {
    /// A frame per page, as far as its size reaches.
    frames: Vec<u64>,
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
        Arc::new(SharedMemory { inner: Mutex::new(Pages { frames: Vec::new(), size: 0, seals: 0, sealable }) })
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
        let pages = size.div_ceil(PAGE_SIZE) as usize;
        let mut inner = self.inner.lock();
        if (size < inner.size && inner.seals & F_SEAL_SHRINK != 0) || (size > inner.size && inner.seals & F_SEAL_GROW != 0) {
            return Err(Refused::Sealed);
        }
        while inner.frames.len() < pages {
            let frame = memory::allocate_zeroed_frame().ok_or(Refused::NoMemory)?;
            inner.frames.push(frame);
        }
        let gone = inner.frames.split_off(pages);
        // The rest of the last page is zeros, if it grows again.
        if size < inner.size && !size.is_multiple_of(PAGE_SIZE) {
            let frame = inner.frames[pages - 1];
            let within = (size % PAGE_SIZE) as usize;
            unsafe { core::ptr::write_bytes((memory::phys_to_virt(frame) as *mut u8).add(within), 0, PAGE_SIZE as usize - within) };
        }
        inner.size = size;
        drop(inner);
        gone.into_iter().for_each(memory::release_frame);
        Ok(())
    }

    /// Copies what's at `offset` on into `buffer`: as much as there is.
    pub fn read_at(&self, offset: u64, buffer: &mut [u8]) -> usize {
        let inner = self.inner.lock();
        let count = (inner.size.saturating_sub(offset) as usize).min(buffer.len());
        copy(&inner.frames, offset, count, |page, within, done, piece| unsafe {
            core::ptr::copy_nonoverlapping(page.add(within), buffer[done..].as_mut_ptr(), piece);
        });
        count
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
        let inner = self.inner.lock();
        let count = (inner.size.saturating_sub(offset) as usize).min(data.len());
        copy(&inner.frames, offset, count, |page, within, done, piece| unsafe {
            core::ptr::copy_nonoverlapping(data[done..].as_ptr(), page.add(within), piece);
        });
        Ok(count)
    }

    /// The frames of `count` pages from page `first` on (as many of them as
    /// it has), each with a share taken for whoever maps them, who gives
    /// it back with `memory::release_frame`.
    pub fn share_frames(&self, first: u64, count: u64) -> Vec<u64> {
        let inner = self.inner.lock();
        let first = (first as usize).min(inner.frames.len());
        let last = first.saturating_add(count as usize).min(inner.frames.len());
        let frames = inner.frames[first..last].to_vec();
        for &frame in &frames {
            memory::share_frame(frame);
        }
        frames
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

/// Goes over `count` bytes of `frames` from `offset` on, a page's piece at
/// a time: `f(page, where in it, how far along, how many)`.
fn copy(frames: &[u64], offset: u64, count: usize, mut f: impl FnMut(*mut u8, usize, usize, usize)) {
    let mut done = 0;
    while done < count {
        let at = offset + done as u64;
        let within = (at % PAGE_SIZE) as usize;
        let piece = (PAGE_SIZE as usize - within).min(count - done);
        let page = memory::phys_to_virt(frames[(at / PAGE_SIZE) as usize]) as *mut u8;
        f(page, within, done, piece);
        done += piece;
    }
}

impl Drop for SharedMemory {
    fn drop(&mut self) {
        for &frame in &self.inner.get_mut().frames {
            memory::release_frame(frame);
        }
    }
}
