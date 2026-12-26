//! Locks on files (`flock`, and `fcntl`'s): what a program asks of the
//! others that lock the same file, not of the file (writing to a locked
//! one isn't stopped), as on Linux. A database's programs take turns by
//! them, and Wine's server knows by one that it's the only one.
//!
//! Three kinds, as Linux has them, each for a part of the file (`flock`'s
//! for all of it), read (many may hold one) or write (one alone):
//! - `fcntl`'s F_SETLK are a process's: let go of when it closes any
//!   descriptor for the file, or ends; its children don't have them;
//! - `fcntl`'s F_OFD_SETLK are an opening's (`files::Cell`), shared by the
//!   descriptors `dup` and `fork` made of it, let go of when the last is
//!   closed;
//! - `flock`'s are an opening's too, and see only each other.
//!
//! A program waiting for a lock (F_SETLKW, `flock`) that waits for one it
//! holds itself is not told (EDEADLK): it waits.

use alloc::vec::Vec;
use core::sync::atomic::{AtomicUsize, Ordering::SeqCst};

use crate::sync::Mutex;
use super::{EAGAIN, EBADF, EINTR, EINVAL, ERESTART, Errno, get, pipes, put};
use crate::files::{Cell, OpenFile, Shared};
use crate::scheduler::{self, ThreadId};

#[derive(Clone, Copy, PartialEq, Eq)]
enum Owner {
    /// A process, by its number.
    Process(u32),
    /// An opening, by where its `Cell` is: `fcntl`'s, and `flock`'s.
    Opening(usize),
    Flock(usize),
}

impl Owner {
    fn is_flock(self) -> bool {
        matches!(self, Owner::Flock(_))
    }
}

/// What's locked: a file, by the number it keeps wherever it's moved while
/// it's open (see `fs::number`), or shared memory, by where it is.
#[derive(Clone, Copy, PartialEq, Eq)]
enum What {
    File(u64),
    Memory(usize),
}

struct Held {
    file: What,
    owner: Owner,
    /// From this byte up to (not with) that one (`u64::MAX`: to its end,
    /// wherever that is).
    start: u64,
    end: u64,
    write: bool,
}

static HELD: Mutex<Vec<Held>> = Mutex::new(Vec::new());
/// How many there are, so closing a file needn't look while there are none.
static COUNT: AtomicUsize = AtomicUsize::new(0);
/// The threads waiting for one to be let go of.
static WAITING: Mutex<Vec<ThreadId>> = Mutex::new(Vec::new());

/// What the open file `file` is. None for what's never locked.
fn what(file: &OpenFile) -> Option<What> {
    match file {
        OpenFile::Memory { memory, .. } => Some(What::Memory(alloc::sync::Arc::as_ptr(memory) as usize)),
        _ => file.number().map(What::File),
    }
}

/// A lock on `file` that's in the way of `owner` having one there.
fn in_the_way(held: &[Held], file: What, owner: Owner, start: u64, end: u64, write: bool) -> Option<&Held> {
    held.iter().find(|h| h.owner != owner && h.owner.is_flock() == owner.is_flock() && (write || h.write) && h.start < end && start < h.end && h.file == file)
}

/// Makes the part of `file` from `start` to `end` locked as `lock` says (to
/// write?) by `owner`, or not locked by it (None): what it held there
/// before is replaced, and what's left of it on either side stays.
fn set(held: &mut Vec<Held>, file: What, owner: Owner, start: u64, end: u64, lock: Option<bool>) {
    let mut kept = Vec::new();
    held.retain(|h| {
        if h.owner != owner || h.file != file || h.start >= end || start >= h.end {
            return true;
        }
        for (from, to) in [(h.start, start), (end, h.end)] {
            if from < to {
                kept.push(Held { file, owner, start: from, end: to, write: h.write });
            }
        }
        false
    });
    held.append(&mut kept);
    if let Some(write) = lock {
        // Next to one like it: one with it (a program locking byte after
        // byte has one lock, not thousands).
        let (mut start, mut end) = (start, end);
        held.retain(|h| {
            let joins = h.owner == owner && h.write == write && (h.end == start || end == h.start) && h.file == file;
            if joins {
                start = start.min(h.start);
                end = end.max(h.end);
            }
            !joins
        });
        held.push(Held { file, owner, start, end, write });
    }
    COUNT.store(held.len(), SeqCst);
}

/// Some lock was let go of: those waiting look again.
fn wake_waiting() {
    let waiting = core::mem::take(&mut *WAITING.lock());
    for thread in waiting {
        scheduler::wake(thread);
    }
}

/// Lets go of the locks `gone` picks.
fn let_go(gone: impl Fn(&Held) -> bool) {
    if COUNT.load(SeqCst) == 0 {
        return;
    }
    let any = {
        let mut held = HELD.lock();
        let before = held.len();
        held.retain(|h| !gone(h));
        COUNT.store(held.len(), SeqCst);
        held.len() != before
    };
    if any {
        wake_waiting();
    }
}

/// Process `pid` has closed a descriptor for `file`: its own locks on that
/// file go, whichever descriptor it locked it by, as Linux has it.
pub fn closed(pid: u32, file: &Shared) {
    if COUNT.load(SeqCst) == 0 || !HELD.lock().iter().any(|h| h.owner == Owner::Process(pid)) {
        return;
    }
    let Some(file) = what(&file.lock()) else { return };
    let_go(|h| h.owner == Owner::Process(pid) && h.file == file);
}

/// Process `pid` has ended.
pub fn ended(pid: u32) {
    let_go(|h| h.owner == Owner::Process(pid));
}

/// The last descriptor for `opening` is closed.
pub fn opening_closed(opening: &Cell) {
    let at = opening as *const Cell as usize;
    let_go(|h| h.owner == Owner::Opening(at) || h.owner == Owner::Flock(at));
}

/// Takes (or lets go of) a lock, waiting for one in the way if `wait`.
#[allow(clippy::too_many_arguments)]
fn take(slot: usize, file: What, owner: Owner, start: u64, end: u64, lock: Option<bool>, wait: bool) -> Result<u64, Errno> {
    let attempt = || {
        let mut held = HELD.lock();
        // (A program that's ending gets none: what it had may have been let
        // go of already, while this thread of its waited (see `ended`), and
        // its parent told that it's gone.)
        if let Some(write) = lock
            && (scheduler::should_stop() || in_the_way(&held, file, owner, start, end, write).is_some())
        {
            return false;
        }
        set(&mut held, file, owner, start, end, lock);
        true
    };
    if attempt() {
        // (Less may be locked than before: a read lock for a write one.)
        wake_waiting();
        return Ok(0);
    }
    if owner.is_flock() {
        // What it has goes first, and isn't got back if this fails, as
        // Linux has it: two that read, both to write, would wait for each
        // other for good.
        let_go(|h| h.owner == owner);
    }
    if !wait {
        return Err(EAGAIN);
    }
    let waited = pipes::wait_for(slot, None, |waiting| {
        if waiting.is_some() {
            let me = scheduler::current();
            let mut all = WAITING.lock();
            if !all.contains(&me) {
                all.push(me);
            }
            return Ok(0);
        }
        Ok(attempt() as u64)
    });
    match waited {
        Ok(_) => {
            wake_waiting();
            Ok(0)
        }
        // (Asked again after the signal's handler, if that's to be.)
        Err(EINTR) => Err(ERESTART),
        Err(code) => Err(code),
    }
}

/// `flock`: locks all of the file, for whoever shares this opening of it.
pub fn flock(slot: usize, file: &Shared, operation: u64) -> Result<u64, Errno> {
    const LOCK_SH: u64 = 1;
    const LOCK_EX: u64 = 2;
    const LOCK_NB: u64 = 4;
    const LOCK_UN: u64 = 8;
    let lock = match operation & !LOCK_NB {
        LOCK_SH => Some(false),
        LOCK_EX => Some(true),
        LOCK_UN => None,
        _ => return Err(EINVAL),
    };
    // (What has no place, a pipe say, no one else can lock: it's theirs.)
    let Some(what) = what(&file.lock()) else { return Ok(0) };
    let owner = Owner::Flock(alloc::sync::Arc::as_ptr(file) as usize);
    take(slot, what, owner, 0, u64::MAX, lock, operation & LOCK_NB == 0)
}

/// `fcntl`'s locks: `command` with the `struct flock` at `address`, by
/// process `pid`, which may read and write the file as `access` says.
pub fn fcntl(slot: usize, pid: u32, file: &Shared, access: (bool, bool), command: u64, address: u64) -> Result<u64, Errno> {
    const F_GETLK: u64 = 5;
    const F_SETLKW: u64 = 7;
    const F_OFD_GETLK: u64 = 36;
    const F_OFD_SETLK: u64 = 37;
    const F_OFD_SETLKW: u64 = 38;
    const F_RDLCK: i16 = 0;
    const F_WRLCK: i16 = 1;
    const F_UNLCK: i16 = 2;
    // `struct flock`: l_type and l_whence (16 bits each), then l_start,
    // l_len and l_pid from byte 8 on.
    let [kind, whence]: [i16; 2] = get(address)?;
    let [from, len, holder]: [i64; 3] = get(address + 8)?;
    let of_opening = matches!(command, F_OFD_GETLK | F_OFD_SETLK | F_OFD_SETLKW);
    if of_opening && holder as i32 != 0 {
        return Err(EINVAL);
    }
    let (what, base) = {
        let opened = file.lock();
        let base = match whence {
            0 => 0,
            1 => opened.position().unwrap_or(0),
            2 => opened.size().unwrap_or(0),
            _ => return Err(EINVAL),
        };
        (what(&opened).ok_or(EINVAL)?, base)
    };
    // From `from` on for `len` bytes (0: to the end, wherever that is; less
    // than 0: those before it).
    let from = (base as i64).checked_add(from).filter(|&from| from >= 0).ok_or(EINVAL)?;
    let (start, end) = match len {
        0 => (from as u64, u64::MAX),
        len if len > 0 => (from as u64, (from as u64).saturating_add(len as u64)),
        len => (from.checked_add(len).filter(|&start| start >= 0).ok_or(EINVAL)? as u64, from as u64),
    };
    let lock = match kind {
        F_RDLCK => Some(false),
        F_WRLCK => Some(true),
        F_UNLCK => None,
        _ => return Err(EINVAL),
    };
    let owner = if of_opening { Owner::Opening(alloc::sync::Arc::as_ptr(file) as usize) } else { Owner::Process(pid) };
    if matches!(command, F_GETLK | F_OFD_GETLK) {
        let write = lock.ok_or(EINVAL)?;
        let found = in_the_way(&HELD.lock(), what, owner, start, end, write).map(|h| (h.write, h.start, h.end, h.owner));
        let Some((write, start, end, owner)) = found else {
            // (None is: only l_type changes.)
            return put(address, &F_UNLCK).map(|()| 0);
        };
        put(address, &[if write { F_WRLCK } else { F_RDLCK }, 0])?;
        let len = if end == u64::MAX { 0 } else { end - start };
        let holder = match owner {
            Owner::Process(pid) => pid as i32,
            _ => -1,
        };
        put(address + 8, &[start, len])?;
        return put(address + 24, &holder).map(|()| 0);
    }
    // (A lock to read asks for a file open to read, one to write for one
    // open to write.)
    if lock == Some(false) && !access.0 || lock == Some(true) && !access.1 {
        return Err(EBADF);
    }
    take(slot, what, owner, start, end, lock, matches!(command, F_SETLKW | F_OFD_SETLKW))
}
