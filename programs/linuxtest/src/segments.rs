//! Segments as Linux has them, and 32-bit code, as Wine runs 32-bit
//! Windows programs: in the 64-bit process, in the 32-bit code segment at
//! 0x23, each thread reaching its 32-bit TEB through FS, a thread-local
//! segment it asks for with `int 0x80` (32-bit `set_thread_area`).
//!
//! The 32-bit code is a few bytes written into memory below 4 GiB: it
//! reads the thread's "TEB" through FS, faults once (ud2, a SIGILL whose
//! 64-bit handler sees the 32-bit segment and steps past it), checks FS
//! many times while other threads do the same with their own segments
//! (each switch has to put the right one back) and others keep clearing
//! DS and ES (which 32-bit code uses: each thread has its own), and goes
//! back to 64-bit code with a far return. Another piece makes a `syscall` from 32-bit
//! code, which mustn't reach the kernel's 64-bit entry.

use core::arch::asm;
use core::sync::atomic::AtomicU64;
use core::sync::atomic::Ordering::SeqCst;

use super::{ARCH_PRCTL, MMAP, RT_SIGACTION, SCHED_YIELD, check, fork_with, join, restorer, spawn, stack, sys, wait};

const SET_THREAD_AREA: u64 = 205;
const GET_THREAD_AREA: u64 = 211;
const ARCH_SET_FS: u64 = 0x1002;
const ARCH_GET_FS: u64 = 0x1003;
const SIGILL: u64 = 4;
const SIGSEGV: u32 = 11;
const ENOSYS: u32 = -38i32 as u32;
const SA_SIGINFO: u64 = 4;
const SA_RESTORER: u64 = 0x0400_0000;
const EINVAL: i64 = -22;
const MAP_32BIT: u64 = 0x40;
/// A user_desc's bits for a data segment: 32-bit and "useable", as Wine
/// asks; a code segment's contents (2); not present.
const DATA_32: u32 = 0x41;
const CODE: u32 = 2 << 1;
const NOT_PRESENT: u32 = 1 << 5;
/// The 32-bit code's loop: checks of FS.
const ROUNDS: u32 = 20_000_000;
/// Threads besides the first that run the 32-bit code at once.
const THREADS: u64 = 5;
/// Threads that keep clearing DS and ES meanwhile.
const CLEARERS: u64 = 3;

/// Where the code and each thread's block are, below 4 GiB: the code at
/// the start, then blocks of 8 KiB (the thread's "TEB": its magic word at
/// 0, the 64-bit stack pointer at 8, what FS gave at 16, the result at 20,
/// the segment its fault came in at 24, its user_desc at 0x40; its 32-bit
/// stack at the top); what a 32-bit `syscall` gave at 28.
static LOW: AtomicU64 = AtomicU64::new(0);
/// The thread-local segment's entry the first thread got.
static ENTRY: AtomicU64 = AtomicU64::new(0);
/// How many threads' 32-bit code saw only their own FS.
static GOOD: AtomicU64 = AtomicU64::new(0);
/// Set when the clearers should stop; how many times they cleared.
static STOP: AtomicU64 = AtomicU64::new(0);
static CLEARED: AtomicU64 = AtomicU64::new(0);

fn block(thread: u64) -> u64 {
    LOW.load(SeqCst) + 0x1000 + thread * 0x2000
}

fn read_fs() -> u16 {
    let selector: u16;
    unsafe { asm!("mov {0:x}, fs", out(reg) selector) };
    selector
}

fn word(address: u64) -> u32 {
    unsafe { core::ptr::read_volatile(address as *const u32) }
}

fn put(address: u64, value: u32) {
    unsafe { core::ptr::write_volatile(address as *mut u32, value) };
}

/// A system call through `int 0x80`, as 32-bit code (and Wine) makes one:
/// the number in EAX, the argument in EBX (which Rust's asm won't name).
fn int80(number: u32, argument: u32) -> i64 {
    let result: i64;
    unsafe {
        asm!(
            "xchg rbx, {argument}",
            "int 0x80",
            "xchg rbx, {argument}",
            argument = inout(reg) argument as u64 => _,
            inlateout("rax") number as u64 => result,
        );
    }
    result
}

/// Writes a user_desc at `at`: entry, base, limit, bits.
fn user_desc(at: u64, entry: u32, base: u32, bits: u32) {
    for (i, value) in [entry, base, 0xF_FFFF, bits].iter().enumerate() {
        put(at + i as u64 * 4, *value);
    }
}

/// Where the pieces of code are, from the start of the memory below 4 GiB.
const ENTRY64: u64 = 0;
const CODE32: u64 = 0x40;
const BACK64: u64 = 0x100;
const SYSCALL_ENTRY64: u64 = 0x180;
const SYSCALL32: u64 = 0x200;

/// 64-bit code that loads FS, and DS and ES with the data segment (as
/// Wine does), and goes to the 32-bit code at `code32` (far return).
fn entry64(code32: u64) -> [u8; 32] {
    let mut entry64: [u8; 32] = [
        0x48, 0x89, 0x67, 0x08, // mov [rdi+8], rsp
        0x8E, 0xE6, // mov fs, si
        0xB8, 0x2B, 0, 0, 0, // mov eax, 0x2b
        0x8E, 0xD8, // mov ds, eax
        0x8E, 0xC0, // mov es, eax
        0x48, 0x8D, 0xA7, 0xF0, 0x1F, 0x00, 0x00, // lea rsp, [rdi+0x1FF0]
        0x6A, 0x23, // push 0x23 (32-bit code's segment)
        0xB8, 0, 0, 0, 0, // mov eax, code32
        0x50, // push rax
        0x48, 0xCB, // retfq
    ];
    entry64[25..29].copy_from_slice(&(code32 as u32).to_le_bytes());
    entry64
}

/// The test's code, below 4 GiB: 64-bit code that loads FS and goes to
/// 32-bit code (far return), the 32-bit code, and 64-bit code it comes
/// back to; and the same for the 32-bit `syscall`.
fn write_code(low: u64) {
    let (code32, back64) = (low + CODE32, low + BACK64);
    let mut thirty_two: [u8; 0x35] = [
        0x64, 0xA1, 0, 0, 0, 0, // 0x40: mov eax, fs:[0]
        0x89, 0x47, 0x10, // mov [edi+16], eax
        0x0F, 0x0B, // ud2 (SIGILL; the handler steps past)
        0xB9, 0, 0, 0, 0, // mov ecx, ROUNDS
        0x64, 0xA1, 0, 0, 0, 0, // 0x50: mov eax, fs:[0]
        0x3B, 0x07, // cmp eax, [edi]
        0x75, 0x0C, // jne bad
        0x49, // dec ecx (in 64-bit code, a REX prefix)
        0x75, 0xF3, // jnz 0x50
        0xC7, 0x47, 0x14, 1, 0, 0, 0, // mov dword [edi+20], 1
        0xEB, 0x07, // jmp out
        0xC7, 0x47, 0x14, 2, 0, 0, 0, // bad: mov dword [edi+20], 2
        0x6A, 0x33, // out: push 0x33 (64-bit code's segment)
        0x68, 0, 0, 0, 0, // push back64
        0xCB, // retf (32-bit: EIP, then CS)
    ];
    thirty_two[12..16].copy_from_slice(&ROUNDS.to_le_bytes());
    thirty_two[0x30..0x34].copy_from_slice(&(back64 as u32).to_le_bytes());
    let back: [u8; 5] = [
        0x48, 0x8B, 0x67, 0x08, // mov rsp, [rdi+8]
        0xC3, // ret
    ];
    let mut syscall32: [u8; 0x12] = [
        0xB8, 39, 0, 0, 0, // mov eax, 39 (getpid, as 64-bit code's)
        0x0F, 0x05, // syscall
        0x89, 0x47, 0x1C, // mov [edi+28], eax
        0x6A, 0x33, // push 0x33
        0x68, 0, 0, 0, 0, // push back64
        0xCB, // retf
    ];
    syscall32[13..17].copy_from_slice(&(back64 as u32).to_le_bytes());
    let copy = |at: u64, bytes: &[u8]| unsafe { core::ptr::copy_nonoverlapping(bytes.as_ptr(), at as *mut u8, bytes.len()) };
    copy(low + ENTRY64, &entry64(code32));
    copy(code32, &thirty_two);
    copy(back64, &back);
    copy(low + SYSCALL_ENTRY64, &entry64(low + SYSCALL32));
    copy(low + SYSCALL32, &syscall32);
}

/// Runs the 32-bit code for the thread whose block is at `block`, FS
/// holding `selector`.
fn run_32bit(block: u64, selector: u16) {
    run_at(ENTRY64, block, selector);
}

/// Runs the 64-bit code at `offset`, which goes to 32-bit code and back.
fn run_at(offset: u64, block: u64, selector: u16) {
    let entry = LOW.load(SeqCst) + offset;
    unsafe {
        asm!(
            // (Whatever 32-bit code leaves in the upper halves of these.)
            "push rbx",
            "push rbp",
            "push r12",
            "push r13",
            "push r14",
            "push r15",
            "call {entry}",
            "pop r15",
            "pop r14",
            "pop r13",
            "pop r12",
            "pop rbp",
            "pop rbx",
            entry = in(reg) entry,
            inout("rdi") block => _,
            inout("rsi") selector as u64 => _,
            out("rax") _,
            out("rcx") _,
            out("rdx") _,
            out("r8") _,
            out("r9") _,
            out("r10") _,
            out("r11") _,
        );
    }
}

/// SIGILL from the 32-bit code's ud2: notes the segment it came in (in the
/// thread's block, EDI's) and steps past it.
extern "C" fn stepped_over(_signal: i32, _info: *const u8, context: *mut u8) {
    unsafe {
        let greg = |i: usize| context.add(40 + i * 8) as *mut u64;
        let block = *greg(8);
        put(block + 24, (*greg(18) & 0xFFFF) as u32);
        *greg(16) += 2;
    }
}

/// A thread that keeps clearing DS and ES, and giving way, until told to
/// stop: a thread switched in after it must get its own back.
extern "C" fn clearer(_: u64) {
    while STOP.load(SeqCst) == 0 {
        unsafe { asm!("mov ds, {0:x}", "mov es, {0:x}", in(reg) 0u16) };
        CLEARED.fetch_add(1, SeqCst);
        sys(SCHED_YIELD, &[]);
    }
}

/// A thread besides the first: its own segment at the same entry (as Wine
/// sets one for each thread), then the 32-bit code.
extern "C" fn worker(thread: u64) {
    let block = block(thread);
    let entry = ENTRY.load(SeqCst) as u32;
    user_desc(block + 0x40, entry, block as u32, DATA_32);
    if int80(243, (block + 0x40) as u32) != 0 {
        return;
    }
    run_32bit(block, (entry << 3 | 3) as u16);
    if word(block + 20) == 1 && word(block + 16) == word(block) && word(block + 24) == 0x23 {
        GOOD.fetch_add(1, SeqCst);
    }
}

pub fn run() {
    let (cs, ss): (u16, u16);
    unsafe { asm!("mov {0:x}, cs", "mov {1:x}, ss", out(reg) cs, out(reg) ss) };
    check(cs == 0x33 && ss == 0x2B, format_args!("segments where Linux has them: CS {cs:#x}, SS {ss:#x}"));

    let low = sys(MMAP, &[0, 0x10000, 7, 0x22 | MAP_32BIT, u64::MAX, 0]) as u64;
    if low == 0 || low >> 32 != 0 {
        check(false, format_args!("memory below 4 GiB for 32-bit code (MAP_32BIT): {low:#x}"));
        return;
    }
    LOW.store(low, SeqCst);
    write_code(low);
    for thread in 0..=THREADS {
        put(block(thread), 0x7EB0_0000 + thread as u32);
    }

    // Wine's way: `int 0x80` from 64-bit code, the first free entry.
    let first = block(0);
    user_desc(first + 0x40, u32::MAX, first as u32, DATA_32);
    let set = int80(243, (first + 0x40) as u32);
    let entry = word(first + 0x40);
    ENTRY.store(entry as u64, SeqCst);
    let mut got = [entry, 0, 0, 0];
    let read = sys(GET_THREAD_AREA, &[got.as_mut_ptr() as u64]);
    check(set == 0 && (12..=14).contains(&entry) && read == 0 && got[1] == first as u32 && got[3] & 0x7F == DATA_32, format_args!("int 0x80 set_thread_area: entry {entry}, and get_thread_area gives it back (base {:#x}, bits {:#x})", got[1], got[3]));

    // Refused, as on Linux: a code segment, one not present, an entry
    // that isn't one of the three.
    let refused = |entry: u32, bits: u32| {
        let desc = [entry, first as u32, 0xF_FFFF, bits];
        sys(SET_THREAD_AREA, &[desc.as_ptr() as u64])
    };
    let (code, absent, elsewhere) = (refused(entry, DATA_32 | CODE), refused(entry, DATA_32 | NOT_PRESENT), refused(5, DATA_32));
    check(code == EINVAL && absent == EINVAL && elsewhere == EINVAL, format_args!("set_thread_area refuses a code segment ({code}), one not present ({absent}), entry 5 ({elsewhere})"));

    // `int 0x80` answers only those two: i386's getpid (20, a 64-bit
    // writev), modify_ldt (123) and a number of no call say ENOSYS.
    let unknown = [20, 123, 0x7FFF].map(|number| int80(number, 0));
    check(unknown == [-38; 3], format_args!("int 0x80 with other numbers: ENOSYS ({unknown:?})"));

    // 64-bit code may load it too; ARCH_SET_FS puts FS back as it was.
    let mut tls = 0u64;
    sys(ARCH_PRCTL, &[ARCH_GET_FS, &raw mut tls as u64]);
    let selector = (entry << 3 | 3) as u16;
    let through: u32;
    unsafe { asm!("mov fs, {0:x}", "mov {1:e}, dword ptr fs:[0]", in(reg) selector, out(reg) through) };
    sys(ARCH_PRCTL, &[ARCH_SET_FS, tls]);
    let (fs, mut back) = (read_fs(), 0u64);
    sys(ARCH_PRCTL, &[ARCH_GET_FS, &raw mut back as u64]);
    check(through == word(first) && fs == 0 && back == tls, format_args!("FS loaded with it in 64-bit code reads its base ({through:#x}); ARCH_SET_FS puts back FS {fs} and its base"));

    // 32-bit code: FS, a fault to a 64-bit handler and back, and FS
    // checked many times while other threads run theirs.
    let action = [stepped_over as *const () as u64, SA_SIGINFO | SA_RESTORER, restorer as *const () as u64, 0];
    sys(RT_SIGACTION, &[SIGILL, action.as_ptr() as u64, 0, 8]);
    let mut clearers = [0u32; CLEARERS as usize];
    for tid in clearers.iter_mut() {
        spawn(clearer, 0, stack(), tid);
    }
    let mut tids = [0u32; THREADS as usize];
    for (i, tid) in tids.iter_mut().enumerate() {
        spawn(worker, i as u64 + 1, stack(), tid);
    }
    run_32bit(first, selector);
    sys(ARCH_PRCTL, &[ARCH_SET_FS, tls]);
    for tid in tids.iter_mut() {
        join(tid);
    }
    STOP.store(1, SeqCst);
    for tid in clearers.iter_mut() {
        join(tid);
    }
    let cleared = CLEARED.load(SeqCst);
    let (result, seen, cs) = (word(first + 20), word(first + 16), word(first + 24));
    check(result == 1 && seen == word(first) && cs == 0x23, format_args!("32-bit code (segment {cs:#x}): FS reads its TEB ({seen:#x}), a ud2 goes to a 64-bit handler and back, {ROUNDS} checks of FS ({result})"));
    let good = GOOD.load(SeqCst);
    check(good == THREADS && cleared > 0, format_args!("{THREADS} more threads in 32-bit code at once, each its own segment at entry {entry}, while {CLEARERS} cleared DS and ES {cleared} times: {good} kept theirs through every switch"));
    sys(RT_SIGACTION, &[SIGILL, [0u64, 0, 0, 0].as_ptr() as u64, 0, 8]);

    // A handler can't send the program anywhere with the 32-bit segment:
    // not above 4 GiB (it ends, SIGSEGV), and not into a kernel segment
    // (that's taken as 64-bit code's).
    let far = fork_with(|| {
        let action = [to_far as *const () as u64, SA_SIGINFO | SA_RESTORER, restorer as *const () as u64, 0];
        sys(RT_SIGACTION, &[SIGILL, action.as_ptr() as u64, 0, 8]);
        unsafe { asm!("ud2") };
        99
    });
    let (_, far_status) = wait(far);
    let kernel = fork_with(|| {
        let action = [to_kernel as *const () as u64, SA_SIGINFO | SA_RESTORER, restorer as *const () as u64, 0];
        sys(RT_SIGACTION, &[SIGILL, action.as_ptr() as u64, 0, 8]);
        unsafe { asm!("ud2") };
        7
    });
    let (_, kernel_status) = wait(kernel);
    check(far_status & 0x7F == SIGSEGV && kernel_status == 7 << 8, format_args!("rt_sigreturn to 32-bit code above 4 GiB ends it ({far_status:#x}); to a kernel segment, 64-bit code it is ({kernel_status:#x})"));

    // Nor do 32-bit ways into the kernel lead anywhere: `syscall` from
    // 32-bit code says ENOSYS (AMD's processors) or is a bad instruction
    // (Intel's), and `sysenter` is a fault (Intel's: no segment for it) or
    // a bad instruction (AMD's, in 64-bit mode).
    let compat = fork_with(|| {
        let block = block(0);
        put(block + 28, 0);
        run_at(SYSCALL_ENTRY64, block, 0);
        if word(block + 28) == ENOSYS { 7 } else { 9 }
    });
    let (_, compat_status) = wait(compat);
    let sysenter = fork_with(|| {
        unsafe { asm!(".byte 0x0f, 0x34") };
        99
    });
    let (_, sysenter_status) = wait(sysenter);
    let compat_ok = compat_status == 7 << 8 || compat_status & 0x7F == SIGILL as u32;
    let sysenter_ok = matches!(sysenter_status & 0x7F, SIGSEGV | 4) && sysenter_status >> 8 & 0xFF == 0;
    check(compat_ok && sysenter_ok, format_args!("syscall from 32-bit code: ENOSYS or a bad instruction ({compat_status:#x}); sysenter: a fault or a bad instruction ({sysenter_status:#x})"));
}

/// Back to the 32-bit segment, at an address it can't have.
extern "C" fn to_far(_signal: i32, _info: *const u8, context: *mut u8) {
    unsafe {
        let greg = |i: usize| context.add(40 + i * 8) as *mut u64;
        *greg(18) = (*greg(18) & !0xFFFF) | 0x23;
        *greg(16) = 0x1_0000_0000;
    }
}

/// Back to the kernel's code segment (with ring 3 asked for), past the ud2.
extern "C" fn to_kernel(_signal: i32, _info: *const u8, context: *mut u8) {
    unsafe {
        let greg = |i: usize| context.add(40 + i * 8) as *mut u64;
        *greg(18) = (*greg(18) & !0xFFFF) | 0x0B;
        *greg(16) += 2;
    }
}
