//! The page cache: the pages of files on Genesis's drives that Linux
//! programs map into memory (`mmap`, as loaders do with libraries and Wine
//! with every Windows DLL, and the programs and loaders Genesis starts for
//! them), each read from the drive when it's first touched, then kept,
//! once for each file, however many programs map it. A program gets the
//! cache's own frame, read-only, and a copy of its own only once it writes
//! to the page (mapped private, as on Linux: see linux/memory.rs).
//!
//! A file is cached by where it is (its drive and path, as `use_key` makes
//! them), and the rest of fs.rs says when that changes:
//! - written (`while_changing`, around the moment the new contents become
//!   the file's: a writer finishing, an editor saving, `write`): what's
//!   cached is the new contents at once. Pages programs have mapped are
//!   read again where they are, so they see the change, as on Linux; the
//!   rest go, to be read again when touched.
//! - moved while programs have it open (`follow`): what's cached goes with
//!   it. What was cached where it went (a file it replaced) isn't that
//!   path's any more.
//! - deleted, or moved or copied over with nothing open (`forget`): it's no
//!   longer that path's. While programs have it mapped, it's in use (a
//!   claim of its own, `Use::Mapped`, as a reader's): deleting it moves it
//!   aside for them, so pages they haven't touched yet can still be read.
//!
//! Pages only the cache holds go back when memory runs short (`shrink`): a
//! program, or the kernel, asking for memory gets them first. They count
//! against a program only once it maps them. Encrypted files are cached
//! opened: the key is kept in memory from sign-in until Genesis stops, and
//! so are they (never written anywhere). Files sealed whole, from before
//! part 69, aren't cached.

use alloc::collections::BTreeMap;
use alloc::string::String;
use alloc::sync::{Arc, Weak};
use alloc::vec::Vec;
use core::sync::atomic::{AtomicU64, Ordering::{Relaxed, SeqCst}};

use common::layout::PAGE_SIZE;

use super::{Claim, FileReader, Mount, Use, reader_on, use_key};
use crate::memory;
use crate::sync::Mutex;

/// How much is read at a time, around the page touched: 64 KiB, an
/// encrypted file's piece (so each piece is opened once).
const WINDOW: u64 = 16;
/// What `shrink` frees at least, once it's asked to: a few megabytes, so
/// a program growing a page at a time doesn't ask again for each.
const SHRINK_BATCH: u64 = 1024;

/// The files cached, by where each is (see `use_key`).
static FILES: Mutex<BTreeMap<String, Arc<CachedFile>>> = Mutex::new(BTreeMap::new());
/// Files no longer at a path (deleted, or moved aside) that programs still
/// have mapped, or had: `shrink` goes through them too. (Held here, so
/// it's never `shrink` that lets go of the last of one.)
static ASIDE: Mutex<Vec<Arc<CachedFile>>> = Mutex::new(Vec::new());
/// Pages the cache holds, mapped or not (for `mem` and /proc/meminfo).
static PAGES: AtomicU64 = AtomicU64::new(0);

struct CachedFile {
    mount: Arc<Mount>,
    pages: Mutex<Pages>,
    /// Its handle while programs have it mapped (or a loader reads it).
    mapped: Mutex<Weak<Mapped>>,
}

struct Pages {
    /// The pages read so far: the cache's frame of each, by page.
    frames: Frames,
    size: u64,
    /// The file opened to read (kept, as it remembers where the file's
    /// clusters are), until its contents change.
    reader: Option<FileReader>,
}

/// A file's frames, by page: each one's number (0 for a page not read),
/// in one block of the kernel heap for the whole file, rather than a
/// tree's many small ones kept among the heap's short-lived blocks.
struct Frames {
    numbers: Vec<u32>,
    count: u64,
}

impl Frames {
    const fn new() -> Frames {
        Frames { numbers: Vec::new(), count: 0 }
    }

    fn get(&self, page: u64) -> Option<u64> {
        self.numbers.get(page as usize).filter(|&&number| number != 0).map(|&number| number as u64 * PAGE_SIZE)
    }

    fn contains(&self, page: u64) -> bool {
        self.get(page).is_some()
    }

    /// Room for a file of `pages` pages: false if there's no memory for it.
    fn make_room(&mut self, pages: u64) -> bool {
        let wanted = pages as usize;
        if self.numbers.len() < wanted {
            if self.numbers.try_reserve_exact(wanted - self.numbers.len()).is_err() {
                return false;
            }
            self.numbers.resize(wanted, 0);
        }
        true
    }

    /// Notes `frame` as page `page`'s (which `make_room` made room for).
    fn insert(&mut self, page: u64, frame: u64) {
        let number = &mut self.numbers[page as usize];
        if *number == 0 {
            self.count += 1;
        }
        *number = (frame / PAGE_SIZE) as u32;
    }

    fn len(&self) -> u64 {
        self.count
    }

    fn is_empty(&self) -> bool {
        self.count == 0
    }

    /// Takes every page's frame out: (page, frame) for each.
    fn take(&mut self) -> impl Iterator<Item = (u64, u64)> {
        self.count = 0;
        core::mem::take(&mut self.numbers)
            .into_iter()
            .enumerate()
            .filter(|&(_, number)| number != 0)
            .map(|(page, number)| (page as u64, number as u64 * PAGE_SIZE))
    }

    fn frames(&self) -> impl Iterator<Item = u64> + '_ {
        self.numbers.iter().filter(|&&number| number != 0).map(|&number| number as u64 * PAGE_SIZE)
    }

    /// Frees the frames no program has mapped (at most `most`): how many.
    fn free_unmapped(&mut self, most: u64) -> u64 {
        let mut freed = 0;
        for number in self.numbers.iter_mut().filter(|number| **number != 0) {
            if freed >= most {
                break;
            }
            let frame = *number as u64 * PAGE_SIZE;
            if !memory::is_shared(frame) {
                memory::free_frame(frame);
                *number = 0;
                freed += 1;
            }
        }
        self.count -= freed;
        freed
    }
}

/// A cached file while programs have it mapped: what their mappings read
/// its pages from (see `linux::Pages`). It keeps the file in use
/// (`Use::Mapped`), so it can't go from under them.
pub struct Mapped {
    file: Arc<CachedFile>,
    claim: Claim,
}

impl CachedFile {
    fn new(mount: Arc<Mount>, size: u64) -> CachedFile {
        CachedFile { mount, pages: Mutex::new(Pages { frames: Frames::new(), size, reader: None }), mapped: Mutex::new(Weak::new()) }
    }

    /// Page `page`'s frame, with a share taken for whoever maps it, if it's
    /// been read (never waits for the drive).
    fn share(&self, page: u64) -> Option<u64> {
        let pages = self.pages.lock();
        let frame = pages.frames.get(page)?;
        memory::share_frame(frame);
        Some(frame)
    }

    /// The same, reading it (and those around it) from the drive first if
    /// need be, from where `claim` says the file is. None past its end.
    fn load(&self, page: u64, claim: &Claim) -> Option<u64> {
        let mut pages = self.pages.lock();
        if page >= pages.size.div_ceil(PAGE_SIZE) {
            return None;
        }
        if !pages.frames.contains(page) {
            self.read_window(&mut pages, page, claim);
        }
        let frame = pages.frames.get(page)?;
        memory::share_frame(frame);
        Some(frame)
    }

    /// Reads the pages around `page` that aren't here yet (the 64 KiB it's
    /// in, up to the file's end). Those it can't (no memory left) stay out.
    fn read_window(&self, pages: &mut Pages, page: u64, claim: &Claim) {
        let count = pages.size.div_ceil(PAGE_SIZE);
        let first = page / WINDOW * WINDOW;
        let end = (first + WINDOW).min(count);
        // (From the first page missing to the last, in one read.)
        let Some(from) = (first..end).find(|&at| !pages.frames.contains(at)) else { return };
        let to = (from..end).rev().find(|&at| !pages.frames.contains(at)).unwrap_or(from) + 1;
        let wanted = to - from;
        if !pages.frames.make_room(count) || !memory::room_for_program(wanted) {
            return;
        }
        // Read straight into a run of frames, which become the pages; or,
        // with no run that long free, a page at a time.
        match memory::allocate_contiguous_unzeroed(wanted) {
            Some(run) => {
                self.take_in(pages, from, run, wanted, claim);
            }
            None => {
                for at in from..to {
                    if pages.frames.contains(at) {
                        continue;
                    }
                    let Some(frame) = memory::allocate_frame() else { return };
                    if !self.take_in(pages, at, frame, 1, claim) {
                        return;
                    }
                }
            }
        }
    }

    /// Reads `length` pages from page `at` into the frames from `start` on,
    /// which become those pages (where one is there already, it stays, and
    /// the frame for it here goes back). False, the frames freed, if the
    /// file can't be read.
    fn take_in(&self, pages: &mut Pages, at: u64, start: u64, length: u64, claim: &Claim) -> bool {
        let buffer = unsafe { core::slice::from_raw_parts_mut(memory::phys_to_virt(start) as *mut u8, (length * PAGE_SIZE) as usize) };
        if !self.open(pages, claim) || !CachedFile::read(pages, at * PAGE_SIZE, buffer) {
            memory::free_contiguous(start, length);
            return false;
        }
        for i in 0..length {
            let frame = start + i * PAGE_SIZE;
            if pages.frames.contains(at + i) {
                memory::free_frame(frame);
            } else {
                pages.frames.insert(at + i, frame);
                PAGES.fetch_add(1, Relaxed);
            }
        }
        true
    }

    /// Opens the file where `claim` says it is, if it isn't open already.
    /// False if it can't be.
    fn open(&self, pages: &mut Pages, claim: &Claim) -> bool {
        if pages.reader.is_none() {
            pages.reader = reader_at(&self.mount, claim);
        }
        pages.reader.is_some()
    }

    /// Reads from `offset` into `buffer` (zeros past the file's end), from
    /// the file as it's open. False if it can't be.
    fn read(pages: &mut Pages, offset: u64, buffer: &mut [u8]) -> bool {
        let Some(reader) = &mut pages.reader else { return false };
        let mut done = 0;
        while done < buffer.len() {
            match reader.read_at(offset + done as u64, &mut buffer[done..]) {
                Ok(0) => break,
                Ok(count) => done += count,
                Err(_) => {
                    pages.reader = None;
                    return false;
                }
            }
        }
        buffer[done..].fill(0);
        true
    }

    /// Its contents changed (the file at `inner` is them): what programs
    /// have mapped is read again where it is; the rest goes. A page past
    /// the new end goes too (what's mapped of it stays the program's as it
    /// was).
    fn refresh(&self, pages: &mut Pages, inner: &str) {
        pages.reader = reader_on(&self.mount, inner).ok().filter(FileReader::cacheable);
        pages.size = pages.reader.as_ref().map_or(0, FileReader::size);
        let count = pages.size.div_ceil(PAGE_SIZE);
        let mut old = core::mem::replace(&mut pages.frames, Frames::new());
        let room = pages.frames.make_room(count);
        for (page, frame) in old.take() {
            if room && page < count && memory::is_shared(frame) {
                let contents = unsafe { core::slice::from_raw_parts_mut(memory::phys_to_virt(frame) as *mut u8, PAGE_SIZE as usize) };
                if CachedFile::read(pages, page * PAGE_SIZE, contents) {
                    pages.frames.insert(page, frame);
                    continue;
                }
            }
            memory::release_frame(frame);
            PAGES.fetch_sub(1, Relaxed);
        }
    }

    /// Lets go of the pages no program has mapped (at most `most`): how
    /// many. Nothing if its pages are busy (it may be called while they're
    /// held, short of memory); and it allocates nothing.
    fn shrink(&self, most: u64) -> u64 {
        let Some(mut pages) = self.pages.try_lock() else { return 0 };
        let freed = pages.frames.free_unmapped(most);
        if pages.frames.is_empty() {
            pages.reader = None;
            // (Its index goes too: `shrink` frees, never allocates.)
            pages.frames = Frames::new();
        }
        PAGES.fetch_sub(freed, Relaxed);
        freed
    }

    /// Whether it holds nothing and nothing has it mapped: it may go.
    fn idle(&self) -> bool {
        self.mapped.try_lock().is_some_and(|mapped| mapped.strong_count() == 0) && self.pages.try_lock().is_some_and(|pages| pages.frames.is_empty())
    }
}

impl Drop for CachedFile {
    fn drop(&mut self) {
        let pages = self.pages.get_mut();
        PAGES.fetch_sub(pages.frames.len(), Relaxed);
        for frame in pages.frames.frames() {
            memory::release_frame(frame);
        }
    }
}

impl Mapped {
    /// The file's size (as it is now).
    pub fn size(&self) -> u64 {
        self.file.pages.lock().size
    }

    /// Reads from `offset` into `buffer` through the cache: how much (0 at
    /// the end). For a program's loader, which then maps its pages.
    pub fn read_at(&self, offset: u64, buffer: &mut [u8]) -> super::Result<usize> {
        let mut pages = self.file.pages.lock();
        let count = (pages.size.saturating_sub(offset) as usize).min(buffer.len());
        let mut done = 0;
        while done < count {
            let at = offset + done as u64;
            let (page, within) = (at / PAGE_SIZE, (at % PAGE_SIZE) as usize);
            let piece = (PAGE_SIZE as usize - within).min(count - done);
            if !pages.frames.contains(page) {
                self.file.read_window(&mut pages, page, &self.claim);
            }
            match pages.frames.get(page) {
                Some(frame) => unsafe {
                    core::ptr::copy_nonoverlapping((memory::phys_to_virt(frame) as *const u8).add(within), buffer[done..].as_mut_ptr(), piece);
                },
                // (No memory for the cache: straight from the drive.)
                None => {
                    self.file.open(&mut pages, &self.claim);
                    let Some(reader) = &mut pages.reader else { return Err("that file couldn't be read") };
                    if reader.read_at(at, &mut buffer[done..done + piece])? != piece {
                        return Err("the filesystem is damaged (a file is shorter than it says)");
                    }
                }
            }
            done += piece;
        }
        Ok(count)
    }
}

impl crate::linux::Pages for Mapped {
    fn share_page(&self, page: u64) -> Option<u64> {
        self.file.share(page)
    }

    fn load_page(&self, page: u64) -> Option<u64> {
        self.file.load(page, &self.claim)
    }

    fn size(&self) -> u64 {
        Mapped::size(self)
    }

    fn read_only(&self) -> bool {
        true
    }
}

/// Opens the file `claim` is of, where it is now, if it can be cached.
/// (Moved between asking where that is and looking there, where another may
/// be by now: again.)
fn reader_at(mount: &Mount, claim: &Claim) -> Option<FileReader> {
    loop {
        let inner = claim.inner()?;
        let found = reader_on(mount, &inner);
        if claim.inner()? == inner {
            return found.ok().filter(FileReader::cacheable);
        }
    }
}

/// The cache's handle on the file `reader` reads, for a mapping of it: None
/// if it can't be cached (sealed whole, not opened by path, or open to
/// change by now).
pub fn map(reader: &FileReader) -> Option<Arc<Mapped>> {
    if !reader.cacheable() {
        return None;
    }
    let (claim, mount, gate) = reader.open.as_ref()?;
    let mount = mount.clone();
    // In use as the reader's file is (made beside its claim, so it's the
    // same file even if it's being moved or replaced meanwhile).
    let beside = super::claim_beside(claim, Use::Mapped).ok()?;
    // (Someone may open it to change now, and save it: then either that
    // waits, and finds it here to be read again, or this does, and finds it
    // changed.)
    let here = beside.gate()?;
    let _busy = here.pass();
    let size = if gate.stale.load(SeqCst) || here.stale.load(SeqCst) {
        reader_at(&mount, &beside)?.size()
    } else {
        reader.size()
    };
    // (With what's in use held, so it isn't moved between asking where it is
    // and noting it as there. `follow` takes the two in this order too.)
    let in_use = super::IN_USE.lock();
    let key = in_use.iter().find(|u| u.id == beside.id)?.key.clone();
    let mut files = FILES.lock();
    let file = files.entry(key).or_insert_with(|| Arc::new(CachedFile::new(mount, size))).clone();
    let mut mapped = file.mapped.lock();
    if let Some(handle) = mapped.upgrade() {
        // (The claim not needed goes once the locks are let go: dropping
        // one may delete a file, which comes back here.)
        return Some(handle);
    }
    let handle = Arc::new(Mapped { file: file.clone(), claim: beside });
    *mapped = Arc::downgrade(&handle);
    Some(handle)
}

/// Does `change` (which makes new contents the file's) with the file at
/// `inner` on `mount` kept from being read meanwhile, then caches the new
/// contents (see the module's notes).
pub fn while_changing<T>(mount: &Mount, inner: &str, change: impl FnOnce() -> T) -> T {
    let file = FILES.lock().get(&use_key(mount, inner)).cloned();
    let Some(file) = file else { return change() };
    let mut pages = file.pages.lock();
    let done = change();
    file.refresh(&mut pages, inner);
    drop(pages);
    done
}

/// The file or folder at `inner` on `mount` was deleted or moved (or is
/// being, by `replace`): what's cached of it (everything in it, for a
/// folder) is no longer that path's. Programs that have it mapped keep
/// what they have, and read the rest from where it went.
pub fn forget(mount: &Mount, inner: &str) {
    let key = use_key(mount, inner);
    forget_where(|at| at == key || at.strip_prefix(key.as_str()).is_some_and(|rest| rest.starts_with('/')));
}

/// The drive `source` was taken away: nothing of it stays cached.
pub fn forget_drive(source: &str) {
    forget_where(|at| at.split('/').next() == Some(source));
}

fn forget_where(gone: impl Fn(&str) -> bool) {
    let going: Vec<Arc<CachedFile>> = {
        let mut files = FILES.lock();
        let keys: Vec<String> = files.keys().filter(|key| gone(key)).cloned().collect();
        keys.into_iter().filter_map(|key| files.remove(&key)).collect()
    };
    set_aside(going);
}

/// The file (or folder) kept as `from` (a key: see `use_key`) has been moved
/// to `to` while programs have it open (see fs.rs's `follow`): what's cached
/// of it, and of everything in it, goes with it, so the cache follows the
/// file, not its name. What was cached as `to` (a file it replaced) is no
/// longer that path's.
pub fn follow(from: &str, to: &str) {
    if from == to {
        return;
    }
    let under = |key: &str, top: &str| key == top || key.strip_prefix(top).is_some_and(|rest| rest.starts_with('/'));
    let replaced: Vec<Arc<CachedFile>> = {
        let mut files = FILES.lock();
        let there: Vec<String> = files.keys().filter(|key| under(key, to)).cloned().collect();
        let replaced = there.into_iter().filter_map(|key| files.remove(&key)).collect();
        let moving: Vec<String> = files.keys().filter(|key| under(key, from)).cloned().collect();
        for key in moving {
            if let Some(file) = files.remove(&key) {
                files.insert(alloc::format!("{to}{}", &key[from.len()..]), file);
            }
        }
        replaced
    };
    set_aside(replaced);
}

/// Files no longer at any path: those programs still have mapped are kept
/// aside (see `ASIDE`), their pages nobody has mapped let go of now.
fn set_aside(going: Vec<Arc<CachedFile>>) {
    let mut aside = ASIDE.lock();
    // (Those let go of meanwhile go: what's left of them was only cached.)
    aside.retain(|file| Arc::strong_count(file) > 1 || file.mapped.lock().strong_count() > 0);
    for file in going {
        // Mapped still: what's not goes now; the rest with the last mapping.
        if file.mapped.lock().strong_count() > 0 {
            file.shrink(u64::MAX);
            aside.push(file);
        }
    }
}

/// Memory is short: gives back pages only the cache holds, at least
/// `wanted` (and a few megabytes) if it has them. Returns how many it gave.
/// Safe to call while holding the cache's locks, or memory's (it passes
/// over what's busy), but not the kernel heap's.
pub fn shrink(wanted: u64) -> u64 {
    let wanted = wanted.max(SHRINK_BATCH);
    let mut freed = 0;
    if let Some(mut aside) = ASIDE.try_lock() {
        for file in aside.iter() {
            freed += file.shrink(wanted.saturating_sub(freed));
        }
        // (One nothing has mapped any more, and that holds nothing, goes.)
        aside.retain(|file| Arc::strong_count(file) > 1 || !file.idle());
    }
    let Some(mut files) = FILES.try_lock() else { return freed };
    for file in files.values() {
        if freed >= wanted {
            break;
        }
        freed += file.shrink(wanted - freed);
    }
    files.retain(|_, file| !file.idle());
    freed
}

/// How many pages the cache holds (mapped or not).
pub fn pages() -> u64 {
    PAGES.load(Relaxed)
}
