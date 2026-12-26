//! Locks. `Mutex` is `spin`'s, but whoever waits for one lets other threads
//! run: a thread can lose its turn while it has a lock, and if those waiting
//! then spend whole turns looking at it again and again, it takes as many
//! turns as there are of them till it's let go of. (With the hundred threads
//! of a big program that was most of what the processors did.)
//!
//! They're for what takes a moment: who waits stays ready to run.

use crate::scheduler;

pub type Mutex<T> = spin::mutex::Mutex<T, LetOthersRun>;
pub type MutexGuard<'a, T> = spin::mutex::MutexGuard<'a, T, LetOthersRun>;
/// For what's nearly always only looked at: those who do don't wait for each
/// other.
pub type RwLock<T> = spin::rwlock::RwLock<T, LetOthersRun>;

/// What `Mutex` does each time it finds its lock taken.
pub struct LetOthersRun;

/// How often a thread looks before it lets others run: whoever has the lock
/// is on another core, most often, and done with it in a microsecond.
const LOOKS: u32 = 64;

impl spin::RelaxStrategy for LetOthersRun {
    fn relax() {
        for _ in 0..LOOKS {
            core::hint::spin_loop();
        }
        scheduler::let_others_run();
    }
}
