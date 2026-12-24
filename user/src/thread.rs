//! Threads: running code on several processor cores at once. A program's
//! threads share its memory; each has its own stack and registers (its
//! vector registers too, so each can use SIMD freely).
//!
//! ```ignore
//! let handle = genesis::thread::spawn(|| 6 * 7);
//! assert_eq!(handle.join(), 42);
//! ```
//!
//! A panic, or `genesis::exit`, in any thread ends the whole program.

use alloc::boxed::Box;
use alloc::sync::Arc;
use core::cell::UnsafeCell;
use core::mem::ManuallyDrop;

use crate::{Result, call, check, syscall};

pub use crate::{sleep, yield_now};

/// The stack a thread gets unless its `Builder` says otherwise.
pub const DEFAULT_STACK_SIZE: usize = 256 * 1024;

/// Where a thread leaves what it returned, for `join`.
struct Packet<T> {
    result: UnsafeCell<Option<T>>,
}

// SAFETY: the thread writes the result before it exits, and `join` reads
// it only after the thread has exited.
unsafe impl<T: Send> Sync for Packet<T> {}

/// Starts a thread running `f`. Panics if it can't (a program can start
/// at most 32 threads of its own at a time); `Builder::spawn` says why
/// instead.
pub fn spawn<F, T>(f: F) -> JoinHandle<T>
where
    F: FnOnce() -> T + Send + 'static,
    T: Send + 'static,
{
    Builder::new().spawn(f).expect("couldn't start a thread")
}

/// How to start a thread: its stack size.
pub struct Builder {
    stack_size: usize,
}

impl Builder {
    pub fn new() -> Builder {
        Builder { stack_size: DEFAULT_STACK_SIZE }
    }

    /// The thread's stack, in bytes (16 KiB to 8 MiB; the kernel leaves
    /// unmapped memory below it, so overflowing it crashes the program
    /// rather than corrupting it).
    pub fn stack_size(self, bytes: usize) -> Builder {
        Builder { stack_size: bytes }
    }

    pub fn spawn<F, T>(self, f: F) -> Result<JoinHandle<T>>
    where
        F: FnOnce() -> T + Send + 'static,
        T: Send + 'static,
    {
        let packet = Arc::new(Packet { result: UnsafeCell::new(None) });
        let theirs = packet.clone();
        let main: Box<dyn FnOnce()> = Box::new(move || {
            let result = f();
            // SAFETY: only this thread touches it until it exits.
            unsafe { *theirs.result.get() = Some(result) };
        });
        let start = Box::into_raw(Box::new(main));
        let call = unsafe { syscall(call::THREAD_START, thread_start as *const () as u64, start as u64, self.stack_size as u64, 0) };
        match check(call) {
            Ok(id) => Ok(JoinHandle { id, packet }),
            Err(error) => {
                // SAFETY: the thread never started, so this is still ours.
                drop(unsafe { Box::from_raw(start) });
                Err(error)
            }
        }
    }
}

impl Default for Builder {
    fn default() -> Builder {
        Builder::new()
    }
}

/// Where every thread starts: the kernel calls it with the closure, then
/// the thread ends (it has nothing to return to).
extern "sysv64" fn thread_start(start: *mut Box<dyn FnOnce()>) -> ! {
    // SAFETY: `Builder::spawn` passed a box it gave up.
    let main = unsafe { Box::from_raw(start) };
    main();
    unsafe { syscall(call::THREAD_EXIT, 0, 0, 0, 0) };
    unreachable!("the kernel returned from THREAD_EXIT");
}

/// A running thread: `join` waits for it and gives what it returned.
/// Dropping it lets the thread run on by itself.
pub struct JoinHandle<T> {
    id: u64,
    packet: Arc<Packet<T>>,
}

impl<T> JoinHandle<T> {
    /// The thread's id (as the `ps` command shows it).
    pub fn id(&self) -> u64 {
        self.id
    }

    /// Waits for the thread to finish, and returns what it returned.
    pub fn join(self) -> T {
        let this = ManuallyDrop::new(self);
        let mut code = 0i64;
        let call = unsafe { syscall(call::THREAD_JOIN, this.id, &raw mut code as u64, 0, 0) };
        check(call).expect("couldn't wait for a thread");
        // SAFETY: `this` is never used or dropped again.
        let packet = unsafe { core::ptr::read(&this.packet) };
        // SAFETY: the thread has exited, so nothing else touches it.
        unsafe { (*packet.result.get()).take() }.expect("a thread ended without finishing")
    }
}

impl<T> Drop for JoinHandle<T> {
    fn drop(&mut self) {
        unsafe { syscall(call::THREAD_DETACH, self.id, 0, 0, 0) };
    }
}

/// How many processor cores the computer has running: about how many
/// threads can usefully work at once.
pub fn cores() -> usize {
    crate::system_info().lines().find_map(|line| line.strip_prefix("cores=")?.parse().ok()).unwrap_or(1).max(1)
}
