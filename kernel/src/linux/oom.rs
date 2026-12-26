//! Memory running out. A Linux program gets its memory as it first touches
//! it (see `memory`), so it may have been promised more than there is, and
//! finds out where no call can fail: at any instruction. Then, as on Linux,
//! one program is ended to make room for the rest: the Linux program that
//! has the most memory, with SIGKILL, and it's said why, on its terminal
//! and in the system's log.
//!
//! First whatever can be freed without that is: what only the page cache
//! has (`memory::shrink_caches`, which asking for a page does), and pages
//! programs have the same (see process/merge.rs), for which the program
//! waits a moment. Genesis's own programs are never ended for it, and as
//! Linux programs may use less of memory than they may (see
//! `memory::room_for_linux`), they and the desktop go on as if nothing was.

use alloc::format;
use alloc::sync::{Arc, Weak};

use super::processes::{self, Target};
use super::{OpenFile, pty, signals};
use crate::process::{Process, merge};
use crate::sync::Mutex;
use crate::{console, interrupts, memory, scheduler};

/// How much must be free for programs to go on, in pages: with less, the
/// next would soon wait too.
const SPARE: u64 = 256;
/// How long to wait for equal pages to be found, and for a program that was
/// ended to be gone, before (another) one is ended (in milliseconds). Not
/// long for the first: whoever needs memory stands still meanwhile, and
/// they've been looked for ever faster as it got short.
const LOOK: u64 = 500;
const GOING: u64 = 5_000;
/// How long a system call waits, which may hold what the program that's
/// ended waits for.
const CALL_WAITS: u64 = 3_000;

/// The program ended last, and when.
static ENDED: Mutex<Option<(Weak<Process>, u64)>> = Mutex::new(None);

fn ms() -> u64 {
    interrupts::ticks() * 1000 / interrupts::TIMER_HZ
}

/// Whether the running thread is being ended (this one's program may be the
/// one that has the most).
pub fn ending() -> bool {
    scheduler::should_stop() || super::thread_must_end() || super::fatal_signal_pending()
}

/// The running program, `process`, touched memory there's no room for.
/// Waits until there is, and returns true: it's to try again. False if it's
/// to end itself; or, for a system call (`call`), if it took too long.
pub fn make_room(process: &Arc<Process>, call: bool) -> bool {
    if process.has_its_share() {
        // (It alone has as much as one may: no other's end would help.)
        end(process, true);
        return false;
    }
    let (began, round) = (ms(), merge::want());
    loop {
        if ending() {
            return false;
        }
        if memory::room_for_linux(SPARE) {
            return true;
        }
        let waited = ms() - began;
        if merge::had(round) || waited > LOOK {
            end_one();
        }
        if call && waited > CALL_WAITS {
            return false;
        }
        scheduler::block_for(Some(interrupts::ticks() + 5));
    }
}

/// Memory is short, and a system call goes on with some of the kernel's: it
/// doesn't wait, but one's ended if equal pages gave nothing just before.
pub fn short() {
    if merge::had(merge::want()) && !memory::room_for_linux(SPARE) {
        end_one();
    }
}

/// Ends the Linux program that has the most memory, unless one is still on
/// its way out.
fn end_one() {
    let Some(mut ended) = ENDED.try_lock() else { return };
    if let Some((last, when)) = &*ended
        && last.strong_count() > 0
        && ms() < when + GOING
    {
        return;
    }
    let most = processes::all()
        .into_iter()
        .filter(|entry| entry.ended.is_none())
        .filter_map(|entry| scheduler::process_of(entry.thread))
        // (One that was, and is still there, waits for something.)
        .filter(|process| !process.killed() && process.linux.as_ref().is_some_and(|state| !processes::killed(state.slot)))
        .max_by_key(|process| process.memory());
    if let Some(process) = most {
        *ended = Some((Arc::downgrade(&process), ms()));
        drop(ended);
        end(&process, false);
    }
}

/// Ends the Linux program `process`, saying why: it had all that one may
/// (`share`), or the most when there was no more.
fn end(process: &Arc<Process>, share: bool) {
    let Some(state) = &process.linux else { return };
    let entry = processes::entry(state.slot);
    let (name, mib) = (&process.name, process.memory() >> 20);
    let why = if share {
        format!("Linux program '{name}' was ended: it had {mib} MiB of memory, three quarters of the computer's, which is the most one can have.\n")
    } else {
        format!("The computer ran out of memory. Linux program '{name}' had the most of it ({mib} MiB), and was ended so that the others can go on.\n")
    };
    console::notice(console::RED, format_args!("{why}"));
    // Its own terminal, if that's another (a terminal program's window).
    if let Some(terminal) = pty::of_session(entry.session)
        && let OpenFile::PtySlave(terminal) = &*terminal.lock()
    {
        let _ = terminal.0.slave_write(why.as_bytes(), true, state.slot);
    }
    let _ = processes::send(Target::Pid(entry.pid), signals::SIGKILL);
}
