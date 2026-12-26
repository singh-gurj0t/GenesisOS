//! Another program's memory, read and written: `process_vm_readv` and
//! `process_vm_writev`. A debugger or a crash reporter looks into another
//! program so, and Wine's server does it for Windows programs
//! (ReadProcessMemory and WriteProcessMemory: a browser sets up its
//! sandboxed processes so).
//!
//! The memory is reached through the kernel's own map of all memory, a
//! page at a time, each made there first if the program hasn't touched it
//! yet (see `memory::copy`). What the program itself couldn't read, or
//! write, isn't copied. Any Linux program may do it to any other, as they
//! all run as the one user (Linux asks for the same user too, and may be
//! set to ask for more); Genesis's own programs aren't theirs to see.

use alloc::vec;
use alloc::vec::Vec;

use common::layout::PAGE_SIZE;

use super::{EFAULT, EINVAL, ESRCH, Errno, get, memory, threads};
use crate::{scheduler, usercopy};

/// The most pieces each side may be in (Linux's UIO_MAXIOV).
const MOST_PIECES: u64 = 1024;
/// The most copied in one call, as on Linux.
const MOST_BYTES: u64 = 0x7FFF_F000;

/// Copies memory from the program numbered `pid` (or to it, if `write`):
/// `theirs` is its side and `ours` the caller's, each where a list of
/// pieces is and how many it has. The pieces of each side are filled one
/// after another. Returns how much was copied, which is less than asked if
/// part of it can't be.
pub fn copy(pid: u64, ours: (u64, u64), theirs: (u64, u64), flags: u64, write: bool) -> Result<u64, Errno> {
    if flags != 0 {
        return Err(EINVAL);
    }
    let ours = pieces(ours)?;
    if ours.is_empty() {
        return Ok(0);
    }
    let theirs = pieces(theirs)?;
    if theirs.is_empty() {
        return Ok(0);
    }
    let target = threads::find(pid as u32).and_then(scheduler::process_of).ok_or(ESRCH)?;
    let state = target.linux.as_ref().ok_or(ESRCH)?;

    let mut buffer = vec![0u8; PAGE_SIZE as usize];
    let mut done = 0;
    let (mut ours, mut theirs) = (ours.into_iter(), theirs.into_iter());
    let (mut our, mut their) = (ours.next(), theirs.next());
    while let (Some((here, here_left)), Some((there, there_left))) = (our, their) {
        // Up to the end of their page, so it's all there or none of it.
        let size = here_left.min(there_left).min(PAGE_SIZE - there % PAGE_SIZE).min(MOST_BYTES - done);
        if size == 0 {
            break;
        }
        let bytes = &mut buffer[..size as usize];
        let copied = if write {
            usercopy::read(here, bytes).is_ok() && memory::copy(&target, &state.memory, there, bytes, true)
        } else {
            memory::copy(&target, &state.memory, there, bytes, false) && usercopy::write(here, bytes).is_ok()
        };
        if !copied {
            return if done > 0 { Ok(done) } else { Err(EFAULT) };
        }
        done += size;
        our = if here_left > size { Some((here + size, here_left - size)) } else { ours.next() };
        their = if there_left > size { Some((there + size, there_left - size)) } else { theirs.next() };
    }
    Ok(done)
}

/// The pieces of a list in the caller's memory (where each is, and its
/// size), but for empty ones.
fn pieces((address, count): (u64, u64)) -> Result<Vec<(u64, u64)>, Errno> {
    if count > MOST_PIECES {
        return Err(EINVAL);
    }
    let mut pieces = Vec::with_capacity(count as usize);
    for i in 0..count {
        let [start, size]: [u64; 2] = get(address.wrapping_add(i * 16))?;
        if size > i64::MAX as u64 {
            return Err(EINVAL);
        }
        if size > 0 {
            pieces.push((start, size));
        }
    }
    Ok(pieces)
}
