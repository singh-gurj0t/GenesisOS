//! The kernel's only way into a program's memory: copies to it and from
//! it, and one atomic change of a word (for `futex`).
//!
//! A system call checks the program's memory before using it
//! (`syscall::check_user_memory`), but another thread of the program may
//! take that memory away a moment later (`munmap`, `mprotect`), while the
//! call is still using it, perhaps waiting. So the kernel never keeps a
//! reference into a program's memory: it copies, and only with the few
//! instructions here. A page fault at one of them, on an address in the
//! program's half, doesn't stop the kernel. The fault handler (see
//! `interrupts`) first fills the page as the program's own fault would be
//! filled (a Linux program's page given as it's first touched, or one
//! shared after `fork`); failing that, the instruction is sent to its way
//! out, and the copy says how much it didn't do. The call then fails
//! ("bad memory address", which a Linux program sees as EFAULT), as on
//! Linux, where every copy works this way too.

use alloc::vec;
use alloc::vec::Vec;
use core::arch::global_asm;
use core::sync::atomic::AtomicU64;

use crate::syscall::check_user_memory;

/// What a copy that met memory the program doesn't have says.
pub const BAD_ADDRESS: &str = "the program passed a bad memory address";

/// How many copies stopped short at memory taken away after the check
/// (for `mem`).
pub static STOPPED: AtomicU64 = AtomicU64::new(0);

type Result<T> = core::result::Result<T, &'static str>;

// `user_copy(to, from, count)` copies `count` bytes and returns how many it
// didn't (0 when all went). `rep movsb` keeps RCX, RSI and RDI up to date
// as it goes, so after a fault RCX holds what's left.
//
// `user_exchange(address, expected, new)` swaps the 32-bit word at
// `address` for `new` if it's `expected`, and returns the word it found;
// or `u64::MAX` (no word's value) if it couldn't reach it.
global_asm!(
    ".global user_copy",
    ".global user_copy_access",
    ".global user_copy_out",
    "user_copy:",
    "mov rcx, rdx",
    "user_copy_access:",
    "rep movsb",
    "user_copy_out:",
    "mov rax, rcx",
    "ret",
    "",
    ".global user_exchange",
    ".global user_exchange_access",
    ".global user_exchange_out",
    "user_exchange:",
    "mov eax, esi",
    "user_exchange_access:",
    "lock cmpxchg dword ptr [rdi], edx",
    "ret",
    "user_exchange_out:",
    "mov rax, -1",
    "ret",
);

unsafe extern "sysv64" {
    fn user_copy(to: *mut u8, from: *const u8, count: usize) -> usize;
    fn user_exchange(address: *mut u32, expected: u32, new: u32) -> u64;
}

unsafe extern "C" {
    // The instructions that may fault, and where each goes then.
    fn user_copy_access();
    fn user_copy_out();
    fn user_exchange_access();
    fn user_exchange_out();
}

/// Where a page fault at `rip` goes on, if `rip` is one of the
/// instructions here (the caller has checked the fault was at an address
/// in the program's half).
pub fn way_out(rip: u64) -> Option<u64> {
    let table = [(user_copy_access as *const (), user_copy_out as *const ()), (user_exchange_access as *const (), user_exchange_out as *const ())];
    table.iter().find(|(at, _)| *at as u64 == rip).map(|(_, out)| *out as u64)
}

/// Copies the program's memory at `address` into `into`.
pub fn read(address: u64, into: &mut [u8]) -> Result<()> {
    if into.is_empty() {
        return Ok(());
    }
    check_user_memory(address, into.len() as u64, false)?;
    match unsafe { user_copy(into.as_mut_ptr(), address as *const u8, into.len()) } {
        0 => Ok(()),
        _ => Err(BAD_ADDRESS),
    }
}

/// The program's memory at `address..address + len`, copied.
pub fn vec(address: u64, len: u64) -> Result<Vec<u8>> {
    if len == 0 {
        return Ok(Vec::new());
    }
    // (Checked before the buffer is made: `len` is the program's to choose.)
    check_user_memory(address, len, false)?;
    let mut copy = vec![0; len as usize];
    read(address, &mut copy)?;
    Ok(copy)
}

/// Copies `from` into the program's memory at `address`.
pub fn write(address: u64, from: &[u8]) -> Result<()> {
    if from.is_empty() {
        return Ok(());
    }
    check_user_memory(address, from.len() as u64, true)?;
    match unsafe { user_copy(address as *mut u8, from.as_ptr(), from.len()) } {
        0 => Ok(()),
        _ => Err(BAD_ADDRESS),
    }
}

/// Fills `len` bytes of the program's memory at `address` with zeros.
pub fn zero(address: u64, len: u64) -> Result<()> {
    const ZEROS: [u8; 256] = [0; 256];
    check_user_memory(address, len, true)?;
    let mut done = 0;
    while done < len {
        let piece = (len - done).min(ZEROS.len() as u64);
        write(address + done, &ZEROS[..piece as usize])?;
        done += piece;
    }
    Ok(())
}

/// Swaps the 32-bit word at `address` (aligned) for `new` if it's
/// `expected`; returns the word found there (`expected` if it swapped).
pub fn exchange(address: u64, expected: u32, new: u32) -> Result<u32> {
    if !address.is_multiple_of(4) {
        return Err(BAD_ADDRESS);
    }
    check_user_memory(address, 4, true)?;
    u32::try_from(unsafe { user_exchange(address as *mut u32, expected, new) }).map_err(|_| BAD_ADDRESS)
}
