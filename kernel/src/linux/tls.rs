//! Thread-local segments (`set_thread_area`, `get_thread_area`): up to
//! three segments of a thread's own in the processor's table, at Linux's
//! places (entries 12 to 14), which its 32-bit code reaches through a
//! segment register. Wine asks for one for each thread (with `int 0x80`,
//! as a 32-bit program would), whose base is the thread's 32-bit TEB:
//! Windows' 32-bit code finds it through FS.
//!
//! As on Linux, only data segments, present and 32-bit, may be set; the
//! kernel makes them ring 3 itself. Their base and limit are 32-bit, so no
//! segment a program sets reaches past its own low 4 GiB (and its page
//! tables still decide what it may touch there).

use super::{EFAULT, EINVAL, ESRCH, Errno};
use crate::{gdt, scheduler, usercopy};

/// `struct user_desc`'s bits after its first three words.
const SEG_32BIT: u32 = 1 << 0;
const CONTENTS: u32 = 3 << 1;
const READ_EXEC_ONLY: u32 = 1 << 3;
const LIMIT_IN_PAGES: u32 = 1 << 4;
const NOT_PRESENT: u32 = 1 << 5;
const USEABLE: u32 = 1 << 6;
/// All of them (and "lm", which Linux keeps clear).
const ALL: u32 = 0xFF;

/// Linux's `struct user_desc`: the entry, the base, the limit, the bits.
#[derive(Clone, Copy)]
struct UserDesc {
    entry: u32,
    base: u32,
    limit: u32,
    bits: u32,
}

fn read(address: u64) -> Result<UserDesc, Errno> {
    let mut bytes = [0u8; 16];
    usercopy::read(address, &mut bytes).map_err(|_| EFAULT)?;
    let word = |i: usize| u32::from_le_bytes([bytes[i * 4], bytes[i * 4 + 1], bytes[i * 4 + 2], bytes[i * 4 + 3]]);
    Ok(UserDesc { entry: word(0), base: word(1), limit: word(2), bits: word(3) })
}

/// "No segment": the way Linux documents (read_exec_only and
/// seg_not_present, the rest 0), or all 0, which programs use too.
fn is_none(desc: &UserDesc) -> bool {
    desc.base == 0 && desc.limit == 0 && matches!(desc.bits & ALL, 0 | 0x28)
}

/// Whether Linux would set it: none, or a present 32-bit data segment.
fn allowed(desc: &UserDesc) -> bool {
    is_none(desc) || (desc.bits & SEG_32BIT != 0 && (desc.bits & CONTENTS) >> 1 <= 1 && desc.bits & NOT_PRESENT == 0)
}

/// The descriptor for the processor's table: ring 3 always, never 64-bit
/// code (0 for none).
fn descriptor(desc: &UserDesc) -> u64 {
    if is_none(desc) {
        return 0;
    }
    let (base, limit) = (desc.base as u64, desc.limit as u64 & 0xF_FFFF);
    // Accessed, writable unless read-only, its contents (expand-down),
    // a code or data segment, ring 3, present.
    let mut access = 1 | ((desc.bits & READ_EXEC_ONLY == 0) as u64) << 1 | ((desc.bits & CONTENTS) as u64 >> 1) << 2 | 1 << 4 | 3 << 5;
    if desc.bits & NOT_PRESENT == 0 {
        access |= 1 << 7;
    }
    // Available to software, 32-bit, in pages.
    let flags = (desc.bits & USEABLE != 0) as u64 | ((desc.bits & SEG_32BIT != 0) as u64) << 2 | ((desc.bits & LIMIT_IN_PAGES != 0) as u64) << 3;
    (limit & 0xFFFF) | (base & 0xFF_FFFF) << 16 | access << 40 | (limit >> 16) << 48 | flags << 52 | (base >> 24) << 56
}

/// The other way: a descriptor as `get_thread_area` gives it back.
fn user_desc(entry: u32, descriptor: u64) -> [u8; 16] {
    let (base, limit, bits) = if descriptor == 0 {
        (0, 0, READ_EXEC_ONLY | NOT_PRESENT)
    } else {
        let base = (descriptor >> 16 & 0xFF_FFFF | (descriptor >> 56) << 24) as u32;
        let limit = (descriptor & 0xFFFF | (descriptor >> 48 & 0xF) << 16) as u32;
        let (access, flags) = ((descriptor >> 40) as u32 & 0xFF, (descriptor >> 52) as u32 & 0xF);
        let bits = (flags >> 2 & 1) * SEG_32BIT
            | (access >> 2 & 3) << 1
            | (access >> 1 & 1 ^ 1) * READ_EXEC_ONLY
            | (flags >> 3 & 1) * LIMIT_IN_PAGES
            | (access >> 7 & 1 ^ 1) * NOT_PRESENT
            | (flags & 1) * USEABLE;
        (base, limit, bits)
    };
    let mut bytes = [0u8; 16];
    for (i, word) in [entry, base, limit, bits].iter().enumerate() {
        bytes[i * 4..i * 4 + 4].copy_from_slice(&word.to_le_bytes());
    }
    bytes
}

/// The thread-local segment an entry number names (its index among them).
fn index_of(entry: u32) -> Result<usize, Errno> {
    let entry = entry as usize;
    match entry.checked_sub(gdt::TLS_FIRST) {
        Some(index) if index < gdt::TLS_ENTRIES => Ok(index),
        _ => Err(EINVAL),
    }
}

/// `set_thread_area`: sets the running thread's segment the user_desc at
/// `address` names, or (entry -1) the first free one, whose number is
/// written back there.
pub fn set_thread_area(address: u64) -> Result<u64, Errno> {
    let mut desc = read(address)?;
    if !allowed(&desc) {
        return Err(EINVAL);
    }
    let index = if desc.entry == u32::MAX {
        let free = scheduler::tls().iter().position(|&segment| segment == 0).ok_or(ESRCH)?;
        desc.entry = (gdt::TLS_FIRST + free) as u32;
        usercopy::write(address, &desc.entry.to_le_bytes()).map_err(|_| EFAULT)?;
        free
    } else {
        index_of(desc.entry)?
    };
    scheduler::set_tls(index, descriptor(&desc));
    Ok(0)
}

/// `get_thread_area`: the running thread's segment the user_desc at
/// `address` names, written there.
pub fn get_thread_area(address: u64) -> Result<u64, Errno> {
    let desc = read(address)?;
    let index = index_of(desc.entry)?;
    usercopy::write(address, &user_desc(desc.entry, scheduler::tls()[index])).map_err(|_| EFAULT)?;
    Ok(0)
}
