//! Bells: how a thread that serves others waits for work. Whoever has some
//! rings; the thread wakes at once, does it, and waits again. Between rings
//! it needn't look whether anything's come, so an idle computer's processor
//! can stay asleep, which is most of what makes a battery last.
//!
//! A wait has a time limit all the same, for what nobody rings for: things
//! only looking tells (a card that can't interrupt), and things due later.
//! The limits are lined up with each other (see [`scheduler::step`]), so one
//! waking of the processor does for every thread that looks now and then.

use crate::{interrupts, scheduler};
use core::sync::atomic::{AtomicBool, AtomicUsize, Ordering::SeqCst};

/// No thread is waiting.
const NOBODY: usize = usize::MAX;

/// One thread waits by it; any may ring it, and so may interrupts.
pub struct Bell {
    waiter: AtomicUsize,
    rung: AtomicBool,
}

impl Bell {
    pub const fn new() -> Bell {
        Bell { waiter: AtomicUsize::new(NOBODY), rung: AtomicBool::new(false) }
    }

    /// Wakes the thread waiting by it. Rung while that's busy, its next wait
    /// is over at once: no ring is lost, and any number count as one.
    pub fn ring(&self) {
        if !self.rung.swap(true, SeqCst) {
            let waiter = self.waiter.load(SeqCst);
            if waiter != NOBODY {
                scheduler::wake(waiter);
            }
        }
    }

    /// What it rang for so far is about to be seen to. Whether it had rung.
    pub fn answer(&self) -> bool {
        self.rung.swap(false, SeqCst)
    }

    /// Waits for a ring, for `milliseconds` at most (or somewhat less: see
    /// [`scheduler::step`]). Whether it rang.
    pub fn wait(&self, milliseconds: u64) -> bool {
        // (The thread is known before the bell is looked at: a ring between
        // the two makes the wait return at once. See `scheduler::block`.)
        self.waiter.store(scheduler::current(), SeqCst);
        if !self.rung.load(SeqCst) {
            scheduler::block_for(Some(scheduler::step(interrupts::ticks(), milliseconds)));
        }
        self.waiter.store(NOBODY, SeqCst);
        self.answer()
    }
}
