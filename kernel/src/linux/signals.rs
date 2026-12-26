//! Linux's signals: what each program does with each one (`sigaction`),
//! which it blocks for now (`sigprocmask`), and handing them over as Linux
//! does: when a system call returns, when an interrupt finds the program
//! busy (`deliver_to_busy`: the timer's, or the one `scheduler::nudge`
//! sends the core it runs on), and at once for a fault of its own
//! (SIGSEGV, SIGILL, SIGFPE, SIGTRAP, SIGBUS: Wine makes Windows'
//! exceptions of them). A handler runs on the program's stack, or its
//! alternate one (`sigaltstack`, SA_ONSTACK), with what the program was
//! doing saved in a frame below it (Linux's `rt_sigframe`: every
//! register, the fault, and the vector registers, AVX's too: it may have
//! been anywhere); returning from the handler goes through `rt_sigreturn`,
//! which puts it all back, every register (by `iretq`). A signal the program does nothing about does
//! what Linux does: ends it, or nothing.
//!
//! Sent signals are kept in the process table (see `processes`), and
//! those sent to one thread, and those each thread blocks, in the table of
//! threads (`threads`), so they can be sent from anywhere; what's done
//! with each, here. A signal sent to a process is taken by whichever of
//! its threads doesn't block it, first.

use core::sync::atomic::Ordering::SeqCst;

use super::processes::{self, SIGNALS};
use super::threads;
use super::{EFAULT, EINVAL, ERESTART, Errno, State, get, put};
use crate::process::USER_FLAGS_KEPT;
use crate::syscall::Registers;
use crate::usercopy;
use crate::vectors::{self, VectorState};

pub const SIGINT: u32 = 2;
pub const SIGQUIT: u32 = 3;
pub const SIGILL: u32 = 4;
pub const SIGTRAP: u32 = 5;
pub const SIGBUS: u32 = 7;
pub const SIGFPE: u32 = 8;
pub const SIGKILL: u32 = 9;
pub const SIGSEGV: u32 = 11;
pub const SIGPIPE: u32 = 13;
pub const SIGALRM: u32 = 14;
pub const SIGCHLD: u32 = 17;
pub const SIGCONT: u32 = 18;
pub const SIGSTOP: u32 = 19;
pub const SIGTSTP: u32 = 20;
pub const SIGTTIN: u32 = 21;
pub const SIGTTOU: u32 = 22;
pub const SIGURG: u32 = 23;
pub const SIGWINCH: u32 = 28;
/// Linux has 64 (32 on are "real-time" ones).
pub const SIGNAL_COUNT: u32 = 64;

/// A signal's bit in a set of them.
pub const fn bit(signal: u32) -> u64 {
    1 << (signal - 1)
}

/// What Linux does with these if the program says nothing: nothing.
/// (Those that stop a program do nothing here: Genesis doesn't stop them.)
pub const DEFAULT_IGNORED: u64 =
    bit(SIGCHLD) | bit(SIGCONT) | bit(SIGSTOP) | bit(SIGTSTP) | bit(SIGTTIN) | bit(SIGTTOU) | bit(SIGURG) | bit(SIGWINCH);
/// Signals no program can block, catch or ignore.
const UNBLOCKABLE: u64 = bit(SIGKILL) | bit(SIGSTOP);

pub const SIG_DFL: u64 = 0;
pub const SIG_IGN: u64 = 1;
const SA_NOCLDWAIT: u64 = 2;
const SA_ONSTACK: u64 = 0x0800_0000;
const SA_RESTART: u64 = 0x1000_0000;
const SA_NODEFER: u64 = 0x4000_0000;
const SA_RESETHAND: u64 = 0x8000_0000;

/// What a program does with a signal (Linux's `struct k_sigaction`).
#[derive(Clone, Copy, Default)]
#[repr(C)]
pub struct Action {
    pub handler: u64,
    pub flags: u64,
    /// Where the handler returns to: the C library's call of rt_sigreturn.
    pub restorer: u64,
    /// More signals blocked while the handler runs.
    pub mask: u64,
}

/// A program's actions, one per signal (its threads share them).
#[derive(Clone)]
pub struct Handlers {
    actions: [Action; SIGNAL_COUNT as usize],
}

impl Handlers {
    pub fn new() -> Handlers {
        Handlers { actions: [Action::default(); SIGNAL_COUNT as usize] }
    }

    /// As a program that runs another (`execve`) leaves them: handlers are
    /// gone (their code is), what was ignored stays ignored.
    pub fn for_exec(&self, slot: usize) -> Handlers {
        let mut handlers = Handlers::new();
        for (new, old) in handlers.actions.iter_mut().zip(&self.actions) {
            if old.handler == SIG_IGN {
                new.handler = SIG_IGN;
            }
        }
        SIGNALS[slot].caught.store(0, SeqCst);
        handlers
    }
}

/// `rt_sigaction`: sets what's done with `signal` (from the action at
/// `new`, if given), and tells what was (at `old`, if given).
pub fn sigaction(state: &State, signal: u64, new: u64, old: u64, size: u64) -> Result<u64, Errno> {
    if !(1..=SIGNAL_COUNT as u64).contains(&signal) || size != 8 {
        return Err(EINVAL);
    }
    let signal = signal as u32;
    let mut handlers = state.signals.lock();
    let index = signal as usize - 1;
    if old != 0 {
        put(old, &handlers.actions[index])?;
    }
    if new == 0 {
        return Ok(0);
    }
    if UNBLOCKABLE & bit(signal) != 0 {
        return Err(EINVAL);
    }
    let mut action: Action = get(new)?;
    action.mask &= !UNBLOCKABLE;
    handlers.actions[index] = action;
    let these = &SIGNALS[state.slot];
    match action.handler {
        SIG_DFL => {
            these.caught.fetch_and(!bit(signal), SeqCst);
            these.ignored.fetch_and(!bit(signal), SeqCst);
        }
        SIG_IGN => {
            these.caught.fetch_and(!bit(signal), SeqCst);
            these.ignored.fetch_or(bit(signal), SeqCst);
            // One already sent is dropped.
            these.pending.fetch_and(!bit(signal), SeqCst);
        }
        _ => {
            these.caught.fetch_or(bit(signal), SeqCst);
            these.ignored.fetch_and(!bit(signal), SeqCst);
        }
    }
    if signal == SIGCHLD {
        processes::set_reaps(state.slot, action.handler == SIG_IGN || action.flags & SA_NOCLDWAIT != 0);
    }
    Ok(0)
}

/// `rt_sigprocmask`: blocks (`how` 0), unblocks (1) or sets (2) the
/// signals in the set at `set` (if given), for the calling thread, and
/// tells what it blocked.
pub fn sigprocmask(_state: &State, how: u64, set: u64, old: u64, size: u64) -> Result<u64, Errno> {
    if size != 8 {
        return Err(EINVAL);
    }
    let blocked = &threads::current().blocked;
    let was = blocked.load(SeqCst);
    if set != 0 {
        let set: u64 = get::<u64>(set)? & !UNBLOCKABLE;
        match how {
            0 => blocked.fetch_or(set, SeqCst),
            1 => blocked.fetch_and(!set, SeqCst),
            2 => blocked.swap(set, SeqCst),
            _ => return Err(EINVAL),
        };
    }
    if old != 0 {
        put(old, &was)?;
    }
    Ok(0)
}

/// Signals sent to the process at `slot`, or to the calling thread, that
/// are waiting while it blocks them.
pub fn pending(slot: usize) -> u64 {
    let me = threads::current();
    (SIGNALS[slot].pending.load(SeqCst) | me.pending.load(SeqCst)) & me.blocked.load(SeqCst)
}

/// The signals waiting that the calling thread (of the process at `slot`)
/// may take: sent to it or to its process, and not blocked (SIGKILL never
/// is).
fn waiting(slot: usize) -> u64 {
    let me = threads::current();
    (SIGNALS[slot].pending.load(SeqCst) | me.pending.load(SeqCst)) & (!me.blocked.load(SeqCst) | bit(SIGKILL))
}

/// Whether a signal waits to be handled by the calling thread (of the
/// process at `slot`): a wait it's in should stop, for it. (Or its process
/// is ending, or running another program.)
pub fn interrupted(slot: usize) -> bool {
    waiting(slot) != 0 || threads::current().must_end.load(SeqCst)
}

/// A signal that will end the process at `slot` (it neither catches nor
/// ignores it) is waiting for the calling thread, if any.
pub fn fatal(slot: usize) -> Option<u32> {
    let these = &SIGNALS[slot];
    let waiting = waiting(slot);
    if waiting & bit(SIGKILL) != 0 {
        return Some(SIGKILL);
    }
    let fatal = waiting & !these.caught.load(SeqCst) & !these.ignored.load(SeqCst) & !DEFAULT_IGNORED;
    (fatal != 0).then(|| fatal.trailing_zeros() + 1)
}

/// `rt_sigsuspend`: blocks just the signals in the set at `set` until one
/// that isn't comes; the old mask comes back when its handler returns.
pub fn suspend_mask(_state: &State, set: u64) -> Result<(), Errno> {
    let mask = get::<u64>(set)? & !UNBLOCKABLE;
    let me = threads::current();
    let was = me.blocked.swap(mask, SeqCst);
    me.saved_mask.store(was, SeqCst);
    me.has_saved_mask.store(true, SeqCst);
    Ok(())
}

/// A call that blocked other signals while it waited (`suspend_mask`) and
/// ran no handler (which puts the old ones back as it returns): the old
/// ones come back now.
pub fn restore_suspended() {
    let me = threads::current();
    if me.has_saved_mask.swap(false, SeqCst) {
        me.blocked.store(me.saved_mask.load(SeqCst), SeqCst);
    }
}

/// What happens as a system call returns, once signals are seen to.
pub enum Outcome {
    /// It returns this (in RAX).
    Return(u64),
    /// The program ends, by this signal.
    Die(u32),
}

/// The frame Linux leaves on a program's stack for a handler: where it
/// returns to (8 bytes), its `ucontext` (304, the registers in it from
/// byte 40), and its `siginfo` (128).
const FRAME: usize = 8 + 304 + 128;
const UCONTEXT: usize = 8;
const MCONTEXT: usize = UCONTEXT + 40;
const SIGMASK: usize = UCONTEXT + 296;
const SIGINFO: usize = UCONTEXT + 304;
/// Below a program's stack pointer, 128 bytes are its own to use without
/// moving it (the "red zone"): a frame goes below them.
const RED_ZONE: u64 = 128;

/// What's to be done about a signal that was waiting.
enum Next {
    /// The program's handler runs.
    Handler(u32, Action),
    /// The program ends, by this signal.
    Die(u32),
}

/// Takes the first signal waiting for the calling thread that something is
/// to be done about, if any.
fn take_next(state: &State) -> Option<Next> {
    let (these, me) = (&SIGNALS[state.slot], threads::current());
    loop {
        let waiting = waiting(state.slot);
        if waiting == 0 {
            return None;
        }
        let signal = waiting.trailing_zeros() + 1;
        // The thread's own first; one sent to the process may be another
        // thread's already, then look again.
        let mine = me.pending.fetch_and(!bit(signal), SeqCst) & bit(signal) != 0;
        if !mine && these.pending.fetch_and(!bit(signal), SeqCst) & bit(signal) == 0 {
            continue;
        }
        let action = state.signals.lock().actions[signal as usize - 1];
        match action.handler {
            _ if signal == SIGKILL => return Some(Next::Die(signal)),
            SIG_IGN => continue,
            SIG_DFL if DEFAULT_IGNORED & bit(signal) != 0 => continue,
            SIG_DFL => return Some(Next::Die(signal)),
            _ => return Some(Next::Handler(signal, action)),
        }
    }
}

/// Hands over the first signal waiting for the program, as its system call
/// (`number`, returning `result`) returns: runs its handler, ends the
/// program, or nothing. A call that was waiting when the signal came
/// (ERESTART) starts again afterwards if the handler asked (SA_RESTART), or
/// at once if no handler runs; else it says EINTR.
pub fn deliver(state: &State, registers: &mut Registers, number: u64, result: u64) -> Outcome {
    let restart = result == (ERESTART as i64).wrapping_neg() as u64;
    match take_next(state) {
        Some(Next::Handler(signal, action)) => {
            let (rax, rip) = match restart {
                true if action.flags & SA_RESTART != 0 => (number, registers.rcx.wrapping_sub(2)),
                true => ((super::EINTR as i64).wrapping_neg() as u64, registers.rcx),
                false => (result, registers.rcx),
            };
            run_handler(state, registers, signal, action, rax, rip)
        }
        Some(Next::Die(signal)) => Outcome::Die(signal),
        None if restart => {
            registers.rcx = registers.rcx.wrapping_sub(2);
            Outcome::Return(number)
        }
        None => Outcome::Return(result),
    }
}

/// Whether a signal waits for the calling thread (of the process at
/// `slot`) that `deliver_to_busy` would see to.
pub fn is_waiting(slot: usize) -> bool {
    waiting(slot) != 0
}

/// What `deliver_to_busy` did.
pub enum Busy {
    /// Nothing: the program goes on as it was.
    Nothing,
    /// The registers are a handler's now.
    Handler,
    /// The program ends, by this signal.
    Die(u32),
}

/// Hands over the first signal waiting for a program that was running its
/// own code, wherever it was (`registers`, which become the handler's if
/// one runs): an interrupt found it busy, or it has just come back from
/// another handler.
pub fn deliver_to_busy(state: &State, registers: &mut UserRegisters) -> Busy {
    match take_next(state) {
        Some(Next::Handler(signal, action)) if push_frame(state, registers, signal, action, None) => Busy::Handler,
        // (No room on its stack for the frame: as on Linux, it ends.)
        Some(Next::Handler(..)) => Busy::Die(SIGSEGV),
        Some(Next::Die(signal)) => Busy::Die(signal),
        None => Busy::Nothing,
    }
}

/// As `deliver_to_busy`, for a thread that `rt_sigreturn` is sending back
/// to where it was: a signal its handler blocked comes before it gets
/// there.
pub fn deliver_after_return(state: &State) -> Busy {
    let me = threads::current();
    let Some(full) = me.full_return.lock().take() else { return Busy::Nothing };
    let mut registers = UserRegisters::from_full(&full);
    let done = deliver_to_busy(state, &mut registers);
    *me.full_return.lock() = Some(registers.to_full());
    done
}

/// What a handler's frame keeps of the program, as Linux's `sigcontext`
/// orders it: R8 to R15, RDI, RSI, RBP, RBX, RDX, RAX, RCX, RSP, RIP and
/// RFLAGS; and its code segment, 64-bit code's or 32-bit code's. The
/// handler's own are put in it too.
#[derive(Clone, Copy)]
pub struct UserRegisters(pub [u64; 18], pub u16);

impl UserRegisters {
    pub const RDI: usize = 8;
    pub const RSI: usize = 9;
    pub const RDX: usize = 12;
    pub const RAX: usize = 13;
    pub const RSP: usize = 15;
    pub const RIP: usize = 16;
    pub const RFLAGS: usize = 17;

    /// From, and to, every register as `crate::process::drop_to_user`
    /// takes them.
    pub fn from_full(f: &[u64; 20]) -> UserRegisters {
        UserRegisters([f[9], f[8], f[7], f[6], f[3], f[2], f[1], f[0], f[14], f[13], f[4], f[5], f[12], f[10], f[11], f[18], f[15], f[17]], f[16] as u16)
    }

    pub fn to_full(self) -> [u64; 20] {
        let r = self.0;
        let flags = (r[Self::RFLAGS] & USER_FLAGS_KEPT) | 0x202;
        [
            r[7], r[6], r[5], r[4], r[10], r[11], r[3], r[2], r[1], r[0], r[13], r[14], r[12], r[9], r[8],
            r[16], self.1 as u64, flags, r[15], crate::gdt::USER_DATA as u64,
        ]
    }
}

/// What a fault is, besides the signal: Linux's `si_code`, the address
/// (`si_addr`), and for the frame the CPU's exception, error code and CR2.
#[derive(Clone, Copy, Default)]
pub struct Fault {
    pub code: i32,
    pub address: u64,
    pub trap: u64,
    pub error: u64,
    pub cr2: u64,
}

/// The FPU and SSE state's size, as `fxsave` keeps it. XSAVE's starts the
/// same, and goes on with a header (64 bytes: which parts it holds, then
/// zeros) and AVX's.
const FX_SIZE: usize = 512;
/// How Linux marks a frame's vector state as XSAVE's, which Wine looks for
/// to find AVX's: in the 48 bytes of FXSAVE's area that are software's to
/// use, a magic number, the state's size with the second magic number that
/// follows it, its parts and its size. (And in `uc_flags`, UC_FP_XSTATE.)
const SW_BYTES: usize = 464;
const FP_XSTATE_MAGIC1: u32 = 0x4650_5853;
const FP_XSTATE_MAGIC2: u32 = 0x4650_5845;
const UC_FP_XSTATE: u64 = 1;
/// MXCSR's bits a program may set: `fxrstor` and `xrstor` fault on others.
const MXCSR_BITS: u32 = 0xFFFF;

/// The running program thread's vector registers as a signal's frame holds
/// them; `None` without memory.
fn vector_frame() -> Option<VectorState> {
    // (Still in the registers: the kernel uses none.)
    let mut area = VectorState::new()?;
    unsafe { vectors::save(area.as_ptr()) };
    if let Some((parts, size)) = vectors::xsave_parts() {
        let software = &mut area.bytes()[SW_BYTES..FX_SIZE];
        software.fill(0);
        software[0..4].copy_from_slice(&FP_XSTATE_MAGIC1.to_le_bytes());
        software[4..8].copy_from_slice(&(size as u32 + 4).to_le_bytes());
        software[8..16].copy_from_slice(&parts.to_le_bytes());
        software[16..20].copy_from_slice(&(size as u32).to_le_bytes());
    }
    Some(area)
}

/// Puts the vector registers back from a signal's frame at `at` (which the
/// program may have changed, as Wine does to change a thread's): all of
/// XSAVE's state if it's marked as that, else FXSAVE's part, the rest
/// starting afresh. False if it can't be read.
fn restore_vector_frame(at: u64) -> bool {
    let Some(mut area) = VectorState::new() else { return false };
    if usercopy::read(at, &mut area.bytes()[..FX_SIZE]).is_err() {
        return false;
    }
    if let Some((parts, size)) = vectors::xsave_parts() {
        let word = |bytes: &[u8], offset: usize| u32::from_le_bytes(bytes[offset..offset + 4].try_into().unwrap_or_default());
        let bytes = area.bytes();
        let mut magic2 = [0; 4];
        let whole = word(bytes, SW_BYTES) == FP_XSTATE_MAGIC1
            && word(bytes, SW_BYTES + 16) as usize == size
            && usercopy::read(at + size as u64, &mut magic2).is_ok()
            && u32::from_le_bytes(magic2) == FP_XSTATE_MAGIC2
            && usercopy::read(at + FX_SIZE as u64, &mut bytes[FX_SIZE..]).is_ok();
        // The header: only parts this processor keeps, and nothing where
        // XRSTOR wants zeros (it faults).
        let held = if whole { u64::from_le_bytes(bytes[FX_SIZE..FX_SIZE + 8].try_into().unwrap_or_default()) & parts } else { 0b11 };
        bytes[FX_SIZE..FX_SIZE + 64].fill(0);
        bytes[FX_SIZE..FX_SIZE + 8].copy_from_slice(&held.to_le_bytes());
    }
    let bytes = area.bytes();
    let mxcsr = u32::from_le_bytes(bytes[24..28].try_into().unwrap_or_default()) & MXCSR_BITS;
    bytes[24..28].copy_from_slice(&mxcsr.to_le_bytes());
    unsafe { vectors::restore(area.as_ptr()) };
    true
}

/// The running thread's alternate stack, if it has one: where it starts,
/// and its size.
fn alt_stack() -> Option<(u64, u64)> {
    let me = threads::current();
    let size = me.alt_size.load(SeqCst);
    (size != 0).then(|| (me.alt_stack.load(SeqCst), size))
}

/// Puts a frame for `signal`'s handler on the program's stack (or its
/// alternate one, if the handler asks and it's not on it already),
/// holding `registers`, its vector registers, the fault if it's one, and
/// its blocked signals; then makes `registers` the handler's: going in at
/// it, 64-bit code whatever was running (32-bit code's segment is in the
/// frame, for `rt_sigreturn` to go back to), with the frame's parts as its
/// arguments. False if there's no room
/// for the frame, or the handler isn't in the program's half of memory
/// (the program ends, as on Linux).
fn push_frame(state: &State, registers: &mut UserRegisters, signal: u32, action: Action, fault: Option<Fault>) -> bool {
    if action.handler >= common::layout::USER_END {
        return false;
    }
    let Some(mut vectors) = vector_frame() else { return false };
    let xsave = vectors::xsave_parts().is_some();
    let (these, me) = (&SIGNALS[state.slot], threads::current());
    let mask = if me.has_saved_mask.swap(false, SeqCst) { me.saved_mask.load(SeqCst) } else { me.blocked.load(SeqCst) };
    let r = registers.0;
    let alt = alt_stack();
    let on_alt = alt.is_some_and(|(start, size)| (start..start + size).contains(&r[UserRegisters::RSP]));
    let top = match alt {
        Some((start, size)) if action.flags & SA_ONSTACK != 0 && !on_alt => start + size,
        _ => r[UserRegisters::RSP].saturating_sub(RED_ZONE),
    };
    // (XSAVE's is followed by the second magic number.)
    let vectors_size = vectors.bytes().len() as u64 + if xsave { 4 } else { 0 };
    let fx_at = top.saturating_sub(vectors_size) & !63;
    let sp = (fx_at.saturating_sub(FRAME as u64) & !15).saturating_sub(8);

    let mut frame = [0u8; FRAME];
    let mut at = |offset: usize, value: u64| frame[offset..offset + 8].copy_from_slice(&value.to_le_bytes());
    at(0, action.restorer);
    at(UCONTEXT, if xsave { UC_FP_XSTATE } else { 0 });
    // uc_stack: the alternate stack, and whether it's on it (SS_ONSTACK)
    // or has none (SS_DISABLE).
    let (alt_start, alt_size) = alt.unwrap_or((0, 0));
    at(UCONTEXT + 16, alt_start);
    at(UCONTEXT + 24, if alt.is_none() { 2 } else if on_alt { 1 } else { 0 });
    at(UCONTEXT + 32, alt_size);
    for (i, value) in r.iter().enumerate() {
        at(MCONTEXT + i * 8, *value);
    }
    // CS (64-bit code's, or 32-bit code's) and SS, then the fault's error
    // code, exception and address, oldmask, and the FPU state's place.
    let fault = fault.unwrap_or_default();
    let cs = if registers.1 == crate::gdt::USER32_CODE { crate::gdt::USER32_CODE } else { crate::gdt::USER_CODE };
    at(MCONTEXT + 144, cs as u64 | (crate::gdt::USER_DATA as u64) << 48);
    at(MCONTEXT + 152, fault.error);
    at(MCONTEXT + 160, fault.trap);
    at(MCONTEXT + 168, mask);
    at(MCONTEXT + 176, fault.cr2);
    at(MCONTEXT + 184, fx_at);
    at(SIGMASK, mask);
    // siginfo: the signal, how it came (sent by a program, SI_USER: 0;
    // or the fault's code), and the fault's address.
    at(SIGINFO, signal as u64);
    at(SIGINFO + 8, fault.code as u32 as u64);
    at(SIGINFO + 16, fault.address);

    let mut written = usercopy::write(fx_at, vectors.bytes()).and_then(|()| usercopy::write(sp, &frame));
    if xsave {
        written = written.and_then(|()| usercopy::write(fx_at + vectors_size - 4, &FP_XSTATE_MAGIC2.to_le_bytes()));
    }
    if written.is_err() {
        return false;
    }
    if action.flags & SA_RESETHAND != 0 {
        state.signals.lock().actions[signal as usize - 1] = Action::default();
        these.caught.fetch_and(!bit(signal), SeqCst);
    }
    if action.flags & SA_NODEFER == 0 {
        me.blocked.fetch_or(bit(signal), SeqCst);
    }
    me.blocked.fetch_or(action.mask, SeqCst);
    registers.1 = crate::gdt::USER_CODE;
    registers.0[UserRegisters::RIP] = action.handler;
    registers.0[UserRegisters::RSP] = sp;
    registers.0[UserRegisters::RDI] = signal as u64;
    registers.0[UserRegisters::RSI] = sp + SIGINFO as u64;
    registers.0[UserRegisters::RDX] = sp + UCONTEXT as u64;
    registers.0[UserRegisters::RAX] = 0;
    // The direction flag is clear in a handler, as the ABI wants, and it
    // isn't stepped through.
    registers.0[UserRegisters::RFLAGS] &= !0x500;
    true
}

/// Puts a frame for `signal`'s handler on the program's stack as a system
/// call returns (RAX as `rax`, going on at `rip`), and sends it to the
/// handler with the frame's parts as its arguments.
fn run_handler(state: &State, registers: &mut Registers, signal: u32, action: Action, rax: u64, rip: u64) -> Outcome {
    let r = *registers;
    let values = [r.r8, r.r9, r.r10, r.r11, r.r12, r.r13, r.r14, r.r15, r.rdi, r.rsi, r.rbp, r.rbx, r.rdx, rax, r.rcx, r.rsp, rip, r.r11];
    // (32-bit code has no such calls: see `linux::call_32bit`.)
    let mut user = UserRegisters(values, crate::gdt::USER_CODE);
    if !push_frame(state, &mut user, signal, action, None) {
        // No room on its stack for the frame: as on Linux, it ends.
        return Outcome::Die(SIGSEGV);
    }
    let u = user.0;
    registers.rcx = u[UserRegisters::RIP];
    registers.rsp = u[UserRegisters::RSP];
    registers.rdi = u[UserRegisters::RDI];
    registers.rsi = u[UserRegisters::RSI];
    registers.rdx = u[UserRegisters::RDX];
    registers.r11 = u[UserRegisters::RFLAGS];
    Outcome::Return(0)
}

/// A fault of the running Linux program's own (CPU exception `vector`,
/// with its error code, at `cr2`, its registers as they were): its handler
/// for the signal runs at once, as on Linux, if it has one and doesn't
/// block it; `registers` are made the handler's. False if not (it ends).
pub fn fault(state: &State, vector: u64, error: u64, cr2: u64, registers: &mut UserRegisters) -> bool {
    const SI_KERNEL: i32 = 0x80;
    let rip = registers.0[UserRegisters::RIP];
    let (signal, code, address) = match vector {
        // A page that isn't there (SEGV_MAPERR), or may not be used so
        // (SEGV_ACCERR).
        14 => (SIGSEGV, if error & 1 != 0 { 2 } else { 1 }, cr2),
        // A general protection or stack fault, an overflow or bounds check.
        4 | 5 | 12 | 13 => (SIGSEGV, SI_KERNEL, 0),
        // An instruction it doesn't know (ILL_ILLOPN).
        6 => (SIGILL, 2, rip),
        // Dividing by 0 (FPE_INTDIV), or the FPU's or SSE's own.
        0 => (SIGFPE, 1, rip),
        16 | 19 => (SIGFPE, 7, rip),
        // int3 (SI_KERNEL), or a debug trap (TRAP_TRACE).
        3 => (SIGTRAP, SI_KERNEL, 0),
        1 => (SIGTRAP, 2, rip),
        // Misaligned (BUS_ADRALN).
        17 => (SIGBUS, 1, cr2),
        _ => return false,
    };
    let action = state.signals.lock().actions[signal as usize - 1];
    let blocked = threads::current().blocked.load(SeqCst) & bit(signal) != 0;
    if blocked || action.handler == SIG_DFL || action.handler == SIG_IGN {
        return false;
    }
    let fault = Fault { code, address, trap: vector, error, cr2: if vector == 14 { cr2 } else { 0 } };
    push_frame(state, registers, signal, action, Some(fault))
}

/// `rt_sigreturn`: a handler has returned; the program's registers and
/// blocked signals come back from the frame (its stack pointer now just
/// above where the handler returned to).
pub fn sigreturn(_state: &State, registers: &mut Registers) -> Outcome {
    let Ok(context) = usercopy::vec(registers.rsp, 304) else {
        return Outcome::Die(SIGSEGV);
    };
    let word = |offset: usize| u64::from_le_bytes(context[offset..offset + 8].try_into().unwrap_or_default());
    let m = |i: usize| word(40 + i * 8);
    let (rip, rsp) = (m(16), m(15));
    // An address outside the program's half: it's not going there.
    if rip >= common::layout::USER_END || rsp >= common::layout::USER_END {
        return Outcome::Die(SIGSEGV);
    }
    // Its vector registers, as the frame has them.
    let fx_at = m(23);
    if fx_at != 0 && !restore_vector_frame(fx_at) {
        return Outcome::Die(SIGSEGV);
    }
    let rax = m(13);
    let flags = (m(17) & USER_FLAGS_KEPT) | 0x202;
    // Its code segment: 64-bit code's, or 32-bit code's (a signal or fault
    // there, or Wine going back to it) at an address below 4 GiB, which `iretq` can
    // take it to (from any other, `iretq` would fault in the kernel). No
    // other segment: anything else is 64-bit code's.
    let cs = match m(18) as u16 {
        crate::gdt::USER32_CODE if rip >> 32 == 0 => crate::gdt::USER32_CODE,
        crate::gdt::USER32_CODE => return Outcome::Die(SIGSEGV),
        _ => crate::gdt::USER_CODE,
    };
    // Every register as the frame says, RCX and R11 too: `iretq` takes it
    // back (see `crate::process::drop_to_user`).
    *threads::current().full_return.lock() = Some(UserRegisters(core::array::from_fn(m), cs).to_full());
    *registers = Registers {
        r8: m(0),
        r9: m(1),
        r10: m(2),
        r12: m(4),
        r13: m(5),
        r14: m(6),
        r15: m(7),
        rdi: m(8),
        rsi: m(9),
        rbp: m(10),
        rbx: m(11),
        rdx: m(12),
        rax,
        rsp,
        rcx: rip,
        r11: flags,
    };
    threads::current().blocked.store(word(296) & !UNBLOCKABLE, SeqCst);
    Outcome::Return(rax)
}

/// The registers `rt_sigreturn` left for the running thread to go back to
/// the program with, every one (by `iretq`), if it did.
pub fn take_full_return() -> Option<[u64; 20]> {
    threads::current().full_return.lock().take()
}

/// `sigaltstack`: the running thread's alternate stack for handlers that
/// ask for it (SA_ONSTACK): what it was (at `old`: ss_sp, ss_flags,
/// ss_size; SS_ONSTACK if it's on it, SS_DISABLE if there's none), and a
/// new one (at `new`), unless it's on it now (EPERM).
pub fn sigaltstack(new: u64, old: u64, rsp: u64) -> Result<u64, Errno> {
    const SS_ONSTACK: u64 = 1;
    const SS_DISABLE: u64 = 2;
    const MINSIGSTKSZ: u64 = 2048;
    let me = threads::current();
    let alt = alt_stack();
    let on_it = alt.is_some_and(|(start, size)| (start..start + size).contains(&rsp));
    if old != 0 {
        let (start, size) = alt.unwrap_or((0, 0));
        let flags = if alt.is_none() { SS_DISABLE } else if on_it { SS_ONSTACK } else { 0 };
        put(old, &[start, flags, size]).map_err(|_| EFAULT)?;
    }
    if new != 0 {
        let [start, flags, size]: [u64; 3] = get(new)?;
        if on_it {
            return Err(super::EPERM);
        }
        // (SS_AUTODISARM, 1 << 31, asks for what Genesis does anyway.)
        match flags & 0xFFFF_FFFF & !(1 << 31) {
            SS_DISABLE => {
                me.alt_size.store(0, SeqCst);
                me.alt_stack.store(0, SeqCst);
            }
            0 | SS_ONSTACK => {
                if size < MINSIGSTKSZ {
                    return Err(super::ENOMEM);
                }
                me.alt_stack.store(start, SeqCst);
                me.alt_size.store(size, SeqCst);
            }
            _ => return Err(EINVAL),
        }
    }
    Ok(0)
}
