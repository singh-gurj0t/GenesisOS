//! A Linux program's threads: what each has of its own (Linux keeps these
//! per thread, not per process): its number (TID; the first thread's is
//! the process's), the signals it blocks, the signals sent to it alone
//! (`tgkill`), and the word to clear when it ends (`set_tid_address`, so a
//! thread waiting to join it wakes).
//!
//! Kept by the scheduler's thread number, in atomics, so a signal can be
//! sent to a thread from anywhere, as to a process (see `processes`).

use core::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering::SeqCst};

use crate::scheduler::{self, MAX_THREADS, ThreadId};

pub struct Thread {
    /// Its Linux number (0: the scheduler's thread runs no Linux program).
    pub tid: AtomicU32,
    /// The place of its process in the table of processes, plus one.
    slot: AtomicUsize,
    /// The signals it blocks, and those sent to it alone.
    pub blocked: AtomicU64,
    pub pending: AtomicU64,
    /// Where to write 0 (and wake a futex waiter) when it ends.
    pub clear_tid: AtomicU64,
    /// The mask `sigsuspend` put aside, to put back after the handler.
    pub saved_mask: AtomicU64,
    pub has_saved_mask: AtomicBool,
    /// Another thread of its process runs another program (`execve`), or
    /// ends the process: it's to end, at its next chance.
    pub must_end: AtomicBool,
    /// Its alternate stack for signal handlers (`sigaltstack`): where it
    /// starts and how big (0: none).
    pub alt_stack: AtomicU64,
    pub alt_size: AtomicU64,
    /// Every register to go back to the program with, by `iretq` (after
    /// `rt_sigreturn`, which `sysret` couldn't give back RCX and R11 for):
    /// in `crate::process::drop_to_user`'s order.
    pub full_return: crate::sync::Mutex<Option<[u64; 20]>>,
}

pub static THREADS: [Thread; MAX_THREADS] = [const {
    Thread {
        tid: AtomicU32::new(0),
        slot: AtomicUsize::new(0),
        blocked: AtomicU64::new(0),
        pending: AtomicU64::new(0),
        clear_tid: AtomicU64::new(0),
        saved_mask: AtomicU64::new(0),
        has_saved_mask: AtomicBool::new(false),
        must_end: AtomicBool::new(false),
        alt_stack: AtomicU64::new(0),
        alt_size: AtomicU64::new(0),
        full_return: crate::sync::Mutex::new(None),
    }
}; MAX_THREADS];

/// Notes scheduler thread `thread` as Linux thread `tid` of the process at
/// `slot`, blocking `blocked`, clearing `clear_tid` (if not 0) when it ends.
pub fn register(thread: ThreadId, tid: u32, slot: usize, blocked: u64, clear_tid: u64) {
    let entry = &THREADS[thread];
    entry.slot.store(slot + 1, SeqCst);
    entry.blocked.store(blocked, SeqCst);
    entry.pending.store(0, SeqCst);
    entry.clear_tid.store(clear_tid, SeqCst);
    entry.has_saved_mask.store(false, SeqCst);
    entry.must_end.store(false, SeqCst);
    // (A new thread has no alternate stack, as Linux's.)
    entry.alt_stack.store(0, SeqCst);
    entry.alt_size.store(0, SeqCst);
    *entry.full_return.lock() = None;
    entry.tid.store(tid, SeqCst);
}

/// Forgets scheduler thread `thread` (it has ended): the next thread with
/// its number starts with nothing of it.
pub fn forget(thread: ThreadId) {
    let entry = &THREADS[thread];
    entry.tid.store(0, SeqCst);
    entry.slot.store(0, SeqCst);
    entry.pending.store(0, SeqCst);
    entry.blocked.store(0, SeqCst);
    entry.clear_tid.store(0, SeqCst);
    entry.has_saved_mask.store(false, SeqCst);
    entry.must_end.store(false, SeqCst);
    entry.alt_stack.store(0, SeqCst);
    entry.alt_size.store(0, SeqCst);
    *entry.full_return.lock() = None;
}

/// The running thread's.
pub fn current() -> &'static Thread {
    &THREADS[scheduler::current()]
}

/// The place in the table of processes of the process `thread` is in, if
/// it's a Linux thread.
pub fn slot_of(thread: ThreadId) -> Option<usize> {
    THREADS[thread].slot.load(SeqCst).checked_sub(1)
}

/// The scheduler's thread for Linux thread `tid`.
pub fn find(tid: u32) -> Option<ThreadId> {
    (tid != 0).then(|| THREADS.iter().position(|t| t.tid.load(SeqCst) == tid)).flatten()
}

/// The scheduler's threads of the process at `slot`, each passed to `f`.
pub fn each_of(slot: usize, mut f: impl FnMut(ThreadId)) {
    for (thread, entry) in THREADS.iter().enumerate() {
        if entry.slot.load(SeqCst) == slot + 1 && entry.tid.load(SeqCst) != 0 {
            f(thread);
        }
    }
}

/// How many threads the process at `slot` has.
pub fn count(slot: usize) -> usize {
    let mut count = 0;
    each_of(slot, |_| count += 1);
    count
}

/// Whether Linux thread number `tid` is taken.
pub fn tid_taken(tid: u32) -> bool {
    THREADS.iter().any(|t| t.tid.load(SeqCst) == tid)
}
