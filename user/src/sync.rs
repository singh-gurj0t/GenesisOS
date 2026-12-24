//! Waiting between a program's threads: futexes (a thread sleeps while a
//! word in memory holds a value, until another wakes it, both done by the
//! kernel), and a mutex and condition variable built on them, which only
//! ask the kernel for anything when a thread actually has to wait.

use core::cell::UnsafeCell;
use core::fmt;
use core::ops::{Deref, DerefMut};
use core::sync::atomic::{AtomicU32, Ordering::*};

use crate::{call, syscall};

/// How a `futex_wait` ended.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Wait {
    /// A `futex_wake` woke this thread.
    Woken,
    /// The word didn't hold the value, so the thread didn't wait.
    Changed,
    /// The time ran out (or the wait was interrupted).
    TimedOut,
}

/// Sleeps while `word` holds `expected`, until another thread calls
/// `futex_wake` on it, or `timeout` milliseconds pass. Checking the word
/// and starting to sleep happen together, in the kernel, so a wake that
/// comes after the word changed can't be missed. It may also return for
/// no reason, so callers check what they're waiting for in a loop.
pub fn futex_wait(word: &AtomicU32, expected: u32, timeout: Option<u64>) -> Wait {
    let result = unsafe { syscall(call::FUTEX_WAIT, word.as_ptr() as u64, expected as u64, timeout.unwrap_or(u64::MAX), 0) };
    match result {
        0 => Wait::Woken,
        1 => Wait::Changed,
        _ => Wait::TimedOut,
    }
}

/// Wakes up to `count` threads sleeping in `futex_wait` on `word`, and
/// returns how many it woke.
pub fn futex_wake(word: &AtomicU32, count: u32) -> u32 {
    unsafe { syscall(call::FUTEX_WAKE, word.as_ptr() as u64, count as u64, 0, 0) as u32 }
}

const UNLOCKED: u32 = 0;
const LOCKED: u32 = 1;
/// Locked, and other threads may be asleep waiting for it.
const CONTENDED: u32 = 2;

/// A lock with nothing inside: `Mutex` without the data (and the heap's).
pub(crate) struct RawMutex {
    state: AtomicU32,
}

impl RawMutex {
    pub(crate) const fn new() -> RawMutex {
        RawMutex { state: AtomicU32::new(UNLOCKED) }
    }

    pub(crate) fn lock(&self) {
        if self.state.compare_exchange(UNLOCKED, LOCKED, Acquire, Relaxed).is_err() {
            self.lock_contended();
        }
    }

    fn try_lock(&self) -> bool {
        self.state.compare_exchange(UNLOCKED, LOCKED, Acquire, Relaxed).is_ok()
    }

    #[cold]
    fn lock_contended(&self) {
        // The holder is likely running on another core and nearly done:
        // try for a moment before going to sleep.
        for _ in 0..100 {
            if self.state.load(Relaxed) == UNLOCKED && self.try_lock() {
                return;
            }
            core::hint::spin_loop();
        }
        // Marking it contended makes the holder wake someone on unlocking.
        while self.state.swap(CONTENDED, Acquire) != UNLOCKED {
            futex_wait(&self.state, CONTENDED, None);
        }
    }

    pub(crate) fn unlock(&self) {
        if self.state.swap(UNLOCKED, Release) == CONTENDED {
            futex_wake(&self.state, 1);
        }
    }
}

/// Data only one thread at a time may use: `lock` waits until no other
/// thread has it, and the guard it returns gives it back when dropped.
pub struct Mutex<T: ?Sized> {
    raw: RawMutex,
    data: UnsafeCell<T>,
}

// SAFETY: the lock hands the data to one thread at a time.
unsafe impl<T: ?Sized + Send> Send for Mutex<T> {}
unsafe impl<T: ?Sized + Send> Sync for Mutex<T> {}

impl<T> Mutex<T> {
    pub const fn new(value: T) -> Mutex<T> {
        Mutex { raw: RawMutex::new(), data: UnsafeCell::new(value) }
    }

    pub fn into_inner(self) -> T {
        self.data.into_inner()
    }
}

impl<T: ?Sized> Mutex<T> {
    /// Waits for the data, and holds it until the guard is dropped.
    pub fn lock(&self) -> MutexGuard<'_, T> {
        self.raw.lock();
        MutexGuard { mutex: self }
    }

    /// The data, if no other thread has it now.
    pub fn try_lock(&self) -> Option<MutexGuard<'_, T>> {
        self.raw.try_lock().then_some(MutexGuard { mutex: self })
    }

    /// The data, without locking: nothing else can have it.
    pub fn get_mut(&mut self) -> &mut T {
        self.data.get_mut()
    }
}

impl<T: Default> Default for Mutex<T> {
    fn default() -> Mutex<T> {
        Mutex::new(T::default())
    }
}

impl<T: ?Sized> fmt::Debug for Mutex<T> {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str("Mutex { .. }")
    }
}

/// A `Mutex`'s data, held until this is dropped.
pub struct MutexGuard<'a, T: ?Sized> {
    mutex: &'a Mutex<T>,
}

// SAFETY: sharing the guard shares only `&T`.
unsafe impl<T: ?Sized + Sync> Sync for MutexGuard<'_, T> {}

impl<T: ?Sized> Deref for MutexGuard<'_, T> {
    type Target = T;
    fn deref(&self) -> &T {
        // SAFETY: the lock is held.
        unsafe { &*self.mutex.data.get() }
    }
}

impl<T: ?Sized> DerefMut for MutexGuard<'_, T> {
    fn deref_mut(&mut self) -> &mut T {
        // SAFETY: the lock is held, by this guard alone.
        unsafe { &mut *self.mutex.data.get() }
    }
}

impl<T: ?Sized> Drop for MutexGuard<'_, T> {
    fn drop(&mut self) {
        self.mutex.raw.unlock();
    }
}

/// Lets threads sleep until something about a `Mutex`'s data changes: a
/// thread waits with the lock held (it's let go while it sleeps), and
/// another wakes it after changing the data.
pub struct Condvar {
    /// Counts notifications: a waiter sleeps only while it's unchanged.
    sequence: AtomicU32,
}

impl Condvar {
    pub const fn new() -> Condvar {
        Condvar { sequence: AtomicU32::new(0) }
    }

    /// Lets go of the lock, sleeps until notified, and takes the lock back.
    /// It may wake for no reason: check the data again (`wait_while` does).
    pub fn wait<'a, T: ?Sized>(&self, guard: MutexGuard<'a, T>) -> MutexGuard<'a, T> {
        self.wait_for(guard, None).0
    }

    /// The same, giving up after `milliseconds`; also says whether the
    /// time ran out.
    pub fn wait_timeout<'a, T: ?Sized>(&self, guard: MutexGuard<'a, T>, milliseconds: u64) -> (MutexGuard<'a, T>, bool) {
        self.wait_for(guard, Some(milliseconds))
    }

    fn wait_for<'a, T: ?Sized>(&self, guard: MutexGuard<'a, T>, timeout: Option<u64>) -> (MutexGuard<'a, T>, bool) {
        // Read while still holding the lock: a notification after this
        // changes the number, so the futex won't sleep through it.
        let sequence = self.sequence.load(Relaxed);
        let mutex = guard.mutex;
        drop(guard);
        let timed_out = futex_wait(&self.sequence, sequence, timeout) == Wait::TimedOut;
        (mutex.lock(), timed_out)
    }

    /// Sleeps (as `wait`) for as long as `condition` holds for the data.
    pub fn wait_while<'a, T: ?Sized>(&self, mut guard: MutexGuard<'a, T>, mut condition: impl FnMut(&mut T) -> bool) -> MutexGuard<'a, T> {
        while condition(&mut *guard) {
            guard = self.wait(guard);
        }
        guard
    }

    /// Wakes one waiting thread.
    pub fn notify_one(&self) {
        self.sequence.fetch_add(1, Release);
        futex_wake(&self.sequence, 1);
    }

    /// Wakes every waiting thread.
    pub fn notify_all(&self) {
        self.sequence.fetch_add(1, Release);
        futex_wake(&self.sequence, u32::MAX);
    }
}

impl Default for Condvar {
    fn default() -> Condvar {
        Condvar::new()
    }
}
