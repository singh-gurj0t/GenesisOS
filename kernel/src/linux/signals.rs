//! Linux's signals: what each program does with each one (`sigaction`),
//! which it blocks for now (`sigprocmask`), and handing them over as Linux
//! does, when a system call returns. A handler runs on the program's
//! stack, with what the program was doing saved in a frame below it
//! (Linux's `rt_sigframe`); returning from the handler goes through
//! `rt_sigreturn`, which puts it all back. A signal the program does
//! nothing about does what Linux does: ends it, or nothing.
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
use crate::syscall::{Registers, user_bytes, user_bytes_mut};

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

/// Hands over the first signal waiting for the program, as its system call
/// (`number`, returning `result`) returns: runs its handler, ends the
/// program, or nothing. A call that was waiting when the signal came
/// (ERESTART) starts again afterwards if the handler asked (SA_RESTART), or
/// at once if no handler runs; else it says EINTR.
pub fn deliver(state: &State, registers: &mut Registers, number: u64, result: u64) -> Outcome {
    let (these, me) = (&SIGNALS[state.slot], threads::current());
    let restart = result == (ERESTART as i64).wrapping_neg() as u64;
    loop {
        let waiting = waiting(state.slot);
        if waiting == 0 {
            break;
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
            _ if signal == SIGKILL => return Outcome::Die(signal),
            SIG_IGN => continue,
            SIG_DFL if DEFAULT_IGNORED & bit(signal) != 0 => continue,
            SIG_DFL => return Outcome::Die(signal),
            handler => {
                let (rax, rip) = match restart {
                    true if action.flags & SA_RESTART != 0 => (number, registers.rcx.wrapping_sub(2)),
                    true => ((super::EINTR as i64).wrapping_neg() as u64, registers.rcx),
                    false => (result, registers.rcx),
                };
                return run_handler(state, registers, signal, handler, action, rax, rip);
            }
        }
    }
    if restart {
        registers.rcx = registers.rcx.wrapping_sub(2);
        return Outcome::Return(number);
    }
    Outcome::Return(result)
}

/// Puts a frame for `signal`'s handler on the program's stack, holding its
/// registers (RAX as `rax`, going on at `rip`) and blocked signals, and
/// sends it to the handler with the frame's parts as its arguments.
fn run_handler(state: &State, registers: &mut Registers, signal: u32, handler: u64, action: Action, rax: u64, rip: u64) -> Outcome {
    let (these, me) = (&SIGNALS[state.slot], threads::current());
    let mask = if me.has_saved_mask.swap(false, SeqCst) { me.saved_mask.load(SeqCst) } else { me.blocked.load(SeqCst) };
    if action.flags & SA_RESETHAND != 0 {
        state.signals.lock().actions[signal as usize - 1] = Action::default();
        these.caught.fetch_and(!bit(signal), SeqCst);
    }

    let r = *registers;
    let mut frame = [0u8; FRAME];
    let mut at = |offset: usize, value: u64| frame[offset..offset + 8].copy_from_slice(&value.to_le_bytes());
    at(0, action.restorer);
    // uc_stack: none (SS_DISABLE).
    at(UCONTEXT + 24, 2);
    let saved = [r.r8, r.r9, r.r10, r.r11, r.r12, r.r13, r.r14, r.r15, r.rdi, r.rsi, r.rbp, r.rbx, r.rdx, rax, r.rcx, r.rsp, rip, r.r11];
    for (i, value) in saved.iter().enumerate() {
        at(MCONTEXT + i * 8, *value);
    }
    // CS and SS (Linux's numbers for user code and data), then oldmask.
    at(MCONTEXT + 144, 0x33 | (0x2B << 48));
    at(MCONTEXT + 168, mask);
    at(SIGMASK, mask);
    // siginfo: the signal, and that it was sent by a program (SI_USER).
    at(SIGINFO, signal as u64);

    let sp = (r.rsp.saturating_sub(RED_ZONE + FRAME as u64) & !15).saturating_sub(8);
    match user_bytes_mut(sp, FRAME as u64) {
        Ok(memory) => memory.copy_from_slice(&frame),
        // No room on its stack for the frame: as on Linux, it ends.
        Err(_) => return Outcome::Die(SIGSEGV),
    }
    if action.flags & SA_NODEFER == 0 {
        me.blocked.fetch_or(bit(signal), SeqCst);
    }
    me.blocked.fetch_or(action.mask, SeqCst);
    registers.rcx = handler;
    registers.rsp = sp;
    registers.rdi = signal as u64;
    registers.rsi = sp + SIGINFO as u64;
    registers.rdx = sp + UCONTEXT as u64;
    // The direction flag is clear in a handler, as the ABI wants.
    registers.r11 &= !0x400;
    Outcome::Return(0)
}

/// `rt_sigreturn`: a handler has returned; the program's registers and
/// blocked signals come back from the frame (its stack pointer now just
/// above where the handler returned to).
pub fn sigreturn(_state: &State, registers: &mut Registers) -> Outcome {
    let Ok(context) = user_bytes(registers.rsp, 304) else { return Outcome::Die(SIGSEGV) };
    let word = |offset: usize| u64::from_le_bytes(context[offset..offset + 8].try_into().unwrap_or_default());
    let m = |i: usize| word(40 + i * 8);
    let (rip, rsp) = (m(16), m(15));
    // `sysret` to an address outside the program's half would fault in the
    // kernel.
    if rip >= common::layout::USER_END || rsp >= common::layout::USER_END {
        return Outcome::Die(SIGSEGV);
    }
    let rax = m(13);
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
        r11: (m(17) & USER_FLAGS_KEPT) | 0x202,
    };
    threads::current().blocked.store(word(296) & !UNBLOCKABLE, SeqCst);
    Outcome::Return(rax)
}

/// What the alternate stack is, for a program that asks (it's never used:
/// handlers run on the program's own stack).
pub fn sigaltstack(old: u64) -> Result<u64, Errno> {
    if old != 0 {
        // ss_sp, ss_flags (SS_DISABLE), ss_size.
        put(old, &[0u64, 2, 0]).map_err(|_| EFAULT)?;
    }
    Ok(0)
}
