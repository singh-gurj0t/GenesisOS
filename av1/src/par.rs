//! Running work on the decoder's `Pool`.
//!
//! The parallel parts of decoding (tiles, bands of deblocking, rows of
//! CDEF blocks, restoration stripes) each write a disjoint part of the
//! frame they share; `Shared` hands the frame to them. That disjointness is
//! what makes it sound, and each use states why it holds.

use crate::Pool;
use core::cell::UnsafeCell;

/// A pointer to data that several pool jobs write, each its own part.
pub(crate) struct Shared<T>(*mut T);

// SAFETY: jobs only touch disjoint parts of the pointee (see each use), and
// `run` doesn't return until all of them have finished.
unsafe impl<T> Send for Shared<T> {}
unsafe impl<T> Sync for Shared<T> {}

impl<T> Shared<T> {
    pub fn new(v: &mut T) -> Shared<T> {
        Shared(v as *mut T)
    }

    /// # Safety
    /// Callers must only touch parts of the data no other job touches while
    /// the pool runs.
    #[allow(clippy::mut_from_ref)]
    pub unsafe fn get(&self) -> &mut T {
        unsafe { &mut *self.0 }
    }
}

/// One result slot per job.
pub(crate) struct Slots<T>(alloc::vec::Vec<UnsafeCell<Option<T>>>);

// SAFETY: job i writes only slot i, and slots are read after `run`.
unsafe impl<T: Send> Sync for Slots<T> {}

impl<T> Slots<T> {
    pub fn new(n: usize) -> Slots<T> {
        Slots((0..n).map(|_| UnsafeCell::new(None)).collect())
    }

    /// # Safety
    /// Only job `i` may call this, once.
    pub unsafe fn set(&self, i: usize, v: T) {
        unsafe { *self.0[i].get() = Some(v) };
    }

    /// Slots holding `v`'s values (job i takes value i).
    pub fn from_vec(v: alloc::vec::Vec<T>) -> Slots<T> {
        Slots(v.into_iter().map(|x| UnsafeCell::new(Some(x))).collect())
    }

    /// # Safety
    /// Only job `i` may call this, before it sets slot i.
    pub unsafe fn take(&self, i: usize) -> Option<T> {
        unsafe { (*self.0[i].get()).take() }
    }

    pub fn into_vec(self) -> alloc::vec::Vec<Option<T>> {
        self.0.into_iter().map(|c| c.into_inner()).collect()
    }
}

/// Runs `job(i)` for i in 0..count, on the pool if there is one.
pub(crate) fn run(pool: Option<&dyn Pool>, count: usize, job: &(dyn Fn(usize) + Sync)) {
    match pool {
        Some(p) if count > 1 => p.run(count, job),
        _ => {
            for i in 0..count {
                job(i);
            }
        }
    }
}
