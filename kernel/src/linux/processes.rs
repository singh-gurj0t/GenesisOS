//! Linux processes: their numbers (pids), parents, process groups and
//! sessions, and what's left of one that has ended until its parent asks
//! how it ended (a "zombie"). And each one's signals: sent but not yet
//! handled, blocked, caught or ignored (see `signals`).
//!
//! The table has a fixed size, is only taken with interrupts off, and
//! nothing is allocated or freed while it's held: so a signal can be sent
//! from anywhere, the keyboard's interrupt too (Ctrl+C).

use core::sync::atomic::{AtomicU32, AtomicU64, Ordering::SeqCst};

use crate::sync::Mutex;
use super::signals::{self, SIGALRM, SIGCHLD, SIGKILL};
use super::threads;
use super::{EACCES, ECHILD, EPERM, ESRCH, Errno};
use crate::cpu;
use crate::scheduler::{self, ThreadId, ThreadSet};

pub const MAX_PROCESSES: usize = 128;
/// The process a Linux program started from Genesis's terminal is a child
/// of: it stands for Genesis's own shell. Orphans become its children, and
/// as it never asks how they ended, they're forgotten when they end.
pub const INIT: u32 = 1;
/// Linux's highest process number, after which they start again.
const MAX_PID: u32 = 4_194_304;

/// Processor time, in nanoseconds: in a program's own code, and in the
/// kernel for it.
#[derive(Clone, Copy, Default)]
pub struct Times {
    pub user: u64,
    pub system: u64,
}

impl Times {
    pub const NONE: Times = Times { user: 0, system: 0 };

    /// Goes on to what `ran` says, and returns it. Neither kind is ever less
    /// than before, though they're shared out by the ticks there have been
    /// (as on Linux).
    pub fn follow(&mut self, ran: scheduler::Ran) -> Times {
        if ran.time > self.user + self.system {
            let system = ran.split().1.max(self.system).min(ran.time - self.user);
            *self = Times { user: ran.time - system, system };
        }
        *self
    }
}

impl core::ops::Add for Times {
    type Output = Times;

    fn add(self, other: Times) -> Times {
        Times { user: self.user + other.user, system: self.system + other.system }
    }
}

/// A child that has ended.
pub struct Ended {
    pub pid: u32,
    pub status: u32,
    /// Its processor time, and its own children's.
    pub times: Times,
}

#[derive(Clone, Copy)]
pub struct Entry {
    /// 0 for a free entry.
    pub pid: u32,
    pub parent: u32,
    pub group: u32,
    pub session: u32,
    pub thread: ThreadId,
    /// It has ended: how (its wait status), for its parent to collect.
    pub ended: Option<u32>,
    /// The processor time it had, once it has ended; and that of its
    /// children that ended and were collected (and of theirs).
    pub times: Times,
    pub children: Times,
    /// Its children are forgotten as they end (it ignores SIGCHLD).
    reaps: bool,
    /// A parent waiting, after `vfork`, for this child to run another
    /// program or end: its thread, plus one (0: none).
    vfork_parent: usize,
    /// It has run another program since its parent made it.
    execed: bool,
    /// The signal it's sent when its parent ends (prctl's
    /// PR_SET_PDEATHSIG), if any (0: none); not a fork's.
    pub death_signal: u8,
}

const FREE: Entry = Entry { pid: 0, parent: 0, group: 0, session: 0, thread: 0, ended: None, times: Times::NONE, children: Times::NONE, reaps: false, vfork_parent: 0, execed: false, death_signal: 0 };

static TABLE: Mutex<[Entry; MAX_PROCESSES]> = Mutex::new([FREE; MAX_PROCESSES]);
static NEXT_PID: AtomicU32 = AtomicU32::new(2);

/// A process's signals, one bit each (signal n is bit n - 1). (Those its
/// threads block, and those sent to one thread, are each thread's: see
/// `threads`.)
pub struct Signals {
    /// Sent to the process, and not yet handled (by whichever of its
    /// threads doesn't block it).
    pub pending: AtomicU64,
    /// Those it has a handler of its own for, and those it ignores.
    pub caught: AtomicU64,
    pub ignored: AtomicU64,
}

/// Each process's signals, by its place in the table.
pub static SIGNALS: [Signals; MAX_PROCESSES] = [const {
    Signals { pending: AtomicU64::new(0), caught: AtomicU64::new(0), ignored: AtomicU64::new(0) }
}; MAX_PROCESSES];

/// Each process's alarm (`alarm`, `setitimer`): the tick SIGALRM is due at
/// (0: none), and how many ticks after that the next is (0: just once).
/// The earliest due, so the timer needn't look while none is.
static ALARMS: [AtomicU64; MAX_PROCESSES] = [const { AtomicU64::new(0) }; MAX_PROCESSES];
static INTERVALS: [AtomicU64; MAX_PROCESSES] = [const { AtomicU64::new(0) }; MAX_PROCESSES];
static NEXT_ALARM: AtomicU64 = AtomicU64::new(u64::MAX);

/// Sets the alarm of the process at `slot`: SIGALRM at tick `at` (0: none),
/// then every `every` ticks (0: once). Returns the old one's.
pub fn set_alarm(slot: usize, at: u64, every: u64) -> (u64, u64) {
    let old = (ALARMS[slot].swap(at, SeqCst), INTERVALS[slot].swap(every, SeqCst));
    if at != 0 {
        NEXT_ALARM.fetch_min(at, SeqCst);
    }
    old
}

/// The alarm of the process at `slot`: when it's due (0: none), and how
/// often after.
pub fn alarm(slot: usize) -> (u64, u64) {
    (ALARMS[slot].load(SeqCst), INTERVALS[slot].load(SeqCst))
}

/// The tick the next alarm is due at, or `u64::MAX`.
pub fn next_alarm() -> u64 {
    NEXT_ALARM.load(SeqCst)
}

/// Sends SIGALRM to each process whose alarm is due at tick `now` (each
/// core's timer calls this, with interrupts off).
pub fn ring_alarms(now: u64) {
    if now < NEXT_ALARM.load(SeqCst) {
        return;
    }
    let mut woken = [0usize; MAX_PROCESSES];
    let count = with(|table| {
        let (mut count, mut next) = (0, u64::MAX);
        // (First: an alarm set while this looks isn't lost.)
        NEXT_ALARM.store(u64::MAX, SeqCst);
        for (slot, entry) in table.iter().enumerate() {
            let at = ALARMS[slot].load(SeqCst);
            if at == 0 {
                continue;
            }
            if entry.pid == 0 || entry.ended.is_some() {
                ALARMS[slot].store(0, SeqCst);
                continue;
            }
            if at <= now {
                let every = INTERVALS[slot].load(SeqCst);
                let again = if every == 0 { 0 } else { now + every };
                ALARMS[slot].store(again, SeqCst);
                if post(slot, SIGALRM) && count < MAX_PROCESSES {
                    woken[count] = entry.thread;
                    count += 1;
                }
                if again != 0 {
                    next = next.min(again);
                }
            } else {
                next = next.min(at);
            }
        }
        NEXT_ALARM.fetch_min(next, SeqCst);
        count
    });
    for &thread in &woken[..count] {
        scheduler::wake(thread);
    }
}

fn with<R>(f: impl FnOnce(&mut [Entry; MAX_PROCESSES]) -> R) -> R {
    cpu::without_interrupts(|| f(&mut TABLE.lock()))
}

/// A new process: a child of the process at `parent`, in its group and
/// session, its signals' settings copied; or (with no parent) the first of
/// a group and session of its own, a child of INIT. Returns its place in
/// the table and its number.
pub fn add(parent: Option<usize>) -> Option<(usize, u32)> {
    let added = with(|table| {
        let slot = table.iter().position(|entry| entry.pid == 0)?;
        let pid = free_number(table);
        let (from, group, session) = match parent {
            Some(parent) => (table[parent].pid, table[parent].group, table[parent].session),
            None => (INIT, pid, pid),
        };
        table[slot] = Entry { pid, parent: from, group, session, ..FREE };
        Some((slot, pid))
    })?;
    let (slot, _) = added;
    ALARMS[slot].store(0, SeqCst);
    INTERVALS[slot].store(0, SeqCst);
    let new = &SIGNALS[slot];
    new.pending.store(0, SeqCst);
    match parent {
        Some(parent) => {
            let old = &SIGNALS[parent];
            new.caught.store(old.caught.load(SeqCst), SeqCst);
            new.ignored.store(old.ignored.load(SeqCst), SeqCst);
        }
        None => {
            new.caught.store(0, SeqCst);
            new.ignored.store(0, SeqCst);
        }
    }
    Some(added)
}

/// A number no process, group, session or thread has.
fn free_number(table: &[Entry; MAX_PROCESSES]) -> u32 {
    loop {
        let number = NEXT_PID.fetch_add(1, SeqCst);
        if number >= MAX_PID {
            NEXT_PID.store(2, SeqCst);
            continue;
        }
        let taken = table.iter().any(|e| e.pid != 0 && (e.pid == number || e.group == number || e.session == number)) || threads::tid_taken(number);
        if !taken {
            return number;
        }
    }
}

/// A number for a new thread (its TID).
pub fn new_tid() -> u32 {
    with(|table| free_number(table))
}

/// Notes the thread that runs process `pid`, at `slot`.
pub fn set_thread(slot: usize, pid: u32, thread: ThreadId) {
    with(|table| {
        if table[slot].pid == pid {
            table[slot].thread = thread;
        }
    });
}

/// Forgets a process that never got to run.
pub fn forget(slot: usize) {
    with(|table| table[slot] = FREE);
}

/// The process at `slot`, as it is now.
pub fn entry(slot: usize) -> Entry {
    with(|table| table[slot])
}

/// Every process there is (ended or not), for /proc.
pub fn all() -> alloc::vec::Vec<Entry> {
    let copy = with(|table| *table);
    copy.into_iter().filter(|entry| entry.pid != 0).collect()
}

/// The place in the table of the process numbered `pid`.
pub fn slot_of(pid: u32) -> Option<usize> {
    with(|table| table.iter().position(|entry| entry.pid == pid && pid != 0))
}

/// The process numbered `pid`, if there is one.
pub fn find(pid: u32) -> Option<Entry> {
    with(|table| table.iter().find(|entry| entry.pid == pid && pid != 0).copied())
}

/// Whether process group `group` has any process in it.
pub fn group_exists(group: u32) -> bool {
    with(|table| table.iter().any(|entry| entry.pid != 0 && entry.ended.is_none() && entry.group == group))
}

/// Notes whether the process at `slot` forgets its children as they end.
/// The signal the process at `slot` is sent when its parent ends (0: none).
pub fn set_death_signal(slot: usize, signal: u8) {
    with(|table| table[slot].death_signal = signal);
}

pub fn set_reaps(slot: usize, reaps: bool) {
    with(|table| table[slot].reaps = reaps);
}

/// After `vfork`: the parent's thread waits for the child at `slot` to run
/// another program or end.
pub fn set_vfork_parent(slot: usize, thread: ThreadId) {
    with(|table| table[slot].vfork_parent = thread + 1);
}

/// Whether the child at `slot` (`pid`) has let its `vfork` parent go on.
pub fn vfork_released(slot: usize, pid: u32) -> bool {
    with(|table| table[slot].pid != pid || table[slot].vfork_parent == 0)
}

/// The process at `slot` runs another program now: a parent waiting after
/// `vfork` goes on.
pub fn execed(slot: usize) {
    let parent = with(|table| {
        table[slot].execed = true;
        core::mem::take(&mut table[slot].vfork_parent)
    });
    if let Some(thread) = parent.checked_sub(1) {
        scheduler::wake(thread);
    }
}

/// The process at `slot` has ended, as `status` says (a wait status),
/// having had `times` of the processor. Its
/// children become INIT's (and those that have ended are forgotten); its
/// parent is sent SIGCHLD and woken (to collect it), or, if it doesn't ask
/// (INIT, or a parent that ignores SIGCHLD), it's forgotten.
pub fn end(slot: usize, status: u32, times: Times) {
    let mut woken = ThreadSet::new();
    // Children that asked to be told: their threads, to look.
    let mut nudged = ThreadSet::new();
    with(|table| {
        let me = table[slot];
        if me.pid == 0 || me.ended.is_some() {
            return;
        }
        for (child, entry) in table.iter_mut().enumerate() {
            if entry.pid == 0 || entry.parent != me.pid {
                continue;
            }
            if entry.ended.is_some() {
                *entry = FREE;
                continue;
            }
            entry.parent = INIT;
            let signal = entry.death_signal as u32;
            if signal != 0 && post(child, signal) {
                nudged.insert(entry.thread);
                threads::each_of(child, |thread| nudged.insert(thread));
            }
        }
        if let Some(thread) = me.vfork_parent.checked_sub(1) {
            woken.insert(thread);
        }
        table[slot].vfork_parent = 0;
        let parent = table.iter().position(|entry| entry.pid == me.parent && entry.pid != 0 && entry.ended.is_none());
        match parent {
            Some(parent) => {
                if table[parent].reaps {
                    table[slot] = FREE;
                } else {
                    table[slot].ended = Some(status);
                    table[slot].times = times;
                }
                post(parent, SIGCHLD);
                // (Whichever of its threads waits for it.)
                woken.insert(table[parent].thread);
                threads::each_of(parent, |thread| woken.insert(thread));
            }
            None => table[slot] = FREE,
        }
    });
    for thread in woken.iter() {
        scheduler::wake(thread);
    }
    for thread in nudged.iter() {
        scheduler::nudge(thread);
    }
}

/// Which children `wait4` and `waitid` ask about.
#[derive(Clone, Copy)]
pub enum Which {
    Any,
    Pid(u32),
    Group(u32),
}

/// A child of the process at `slot` that `which` matches and has ended, and
/// it's forgotten, its processor time counted as its parent's children's
/// (unless `keep`). `Ok(None)` if such children are there but none has
/// ended; ECHILD if none are.
pub fn collect(slot: usize, which: Which, keep: bool) -> Result<Option<Ended>, Errno> {
    with(|table| {
        let me = table[slot].pid;
        let matches = |entry: &Entry| {
            entry.pid != 0
                && entry.parent == me
                && match which {
                    Which::Any => true,
                    Which::Pid(pid) => entry.pid == pid,
                    Which::Group(group) => entry.group == group,
                }
        };
        let mut any = false;
        for entry in table.iter_mut() {
            if !matches(entry) {
                continue;
            }
            any = true;
            if let Some(status) = entry.ended {
                let child = Ended { pid: entry.pid, status, times: entry.times + entry.children };
                if !keep {
                    *entry = FREE;
                    table[slot].children = table[slot].children + child.times;
                }
                return Ok(Some(child));
            }
        }
        if any { Ok(None) } else { Err(ECHILD) }
    })
}

/// Moves process `pid` (0: the one at `slot`) into process group `group`
/// (0: one numbered as it is), as `setpgid` asks. Only itself or a child
/// of its, in the same session, which hasn't run another program yet; a
/// group in the same session, or a new one.
pub fn set_group(slot: usize, pid: u32, group: u32) -> Result<(), Errno> {
    with(|table| {
        let me = table[slot];
        let target = if pid == 0 || pid == me.pid {
            slot
        } else {
            let child = table.iter().position(|e| e.pid == pid && e.parent == me.pid && e.ended.is_none()).ok_or(ESRCH)?;
            if table[child].session != me.session {
                return Err(EPERM);
            }
            if table[child].execed {
                return Err(EACCES);
            }
            child
        };
        let entry = table[target];
        if entry.pid == entry.session {
            return Err(EPERM);
        }
        let group = if group == 0 { entry.pid } else { group };
        if group != entry.pid && !table.iter().any(|e| e.pid != 0 && e.group == group && e.session == entry.session) {
            return Err(EPERM);
        }
        table[target].group = group;
        Ok(())
    })
}

/// Makes the process at `slot` the first of a new session and process
/// group (`setsid`): its number, or EPERM if it leads a group already.
pub fn new_session(slot: usize) -> Result<u32, Errno> {
    with(|table| {
        let me = table[slot].pid;
        if table.iter().any(|e| e.pid != 0 && e.group == me) {
            return Err(EPERM);
        }
        table[slot].group = me;
        table[slot].session = me;
        Ok(me)
    })
}

/// Who a signal goes to.
#[derive(Clone, Copy)]
pub enum Target {
    Pid(u32),
    Group(u32),
    /// Every process but INIT and the one at this place (`kill(-1, ...)`).
    AllBut(usize),
}

/// Sends `signal` to `target`: ESRCH if there's nobody there. Signal 0
/// sends nothing, only checks. Every thread of a process it's sent to
/// looks (whichever doesn't block it takes it).
pub fn send(target: Target, signal: u32) -> Result<(), Errno> {
    let mut woken = ThreadSet::new();
    let found = with(|table| {
        let mut found = false;
        for (i, entry) in table.iter().enumerate() {
            let hit = entry.pid != 0
                && match target {
                    Target::Pid(pid) => entry.pid == pid,
                    Target::Group(group) => entry.group == group,
                    Target::AllBut(slot) => i != slot,
                };
            if !hit {
                continue;
            }
            found = true;
            if signal != 0 && entry.ended.is_none() && post(i, signal) {
                woken.insert(entry.thread);
                threads::each_of(i, |thread| woken.insert(thread));
            }
        }
        found
    });
    for thread in woken.iter() {
        scheduler::nudge(thread);
    }
    if found { Ok(()) } else { Err(ESRCH) }
}

/// Sends `signal` to thread `tid` of the process numbered `pid` (any
/// process's, if `pid` is 0): it's that thread's to take.
pub fn send_to_thread(pid: u32, tid: u32, signal: u32) -> Result<(), Errno> {
    let thread = threads::find(tid).ok_or(ESRCH)?;
    let slot = threads::slot_of(thread).ok_or(ESRCH)?;
    let ours = with(|table| table[slot].pid != 0 && (pid == 0 || table[slot].pid == pid));
    if !ours {
        return Err(ESRCH);
    }
    if signal != 0 && !ignores(slot, signal) {
        threads::THREADS[thread].pending.fetch_or(signals::bit(signal), SeqCst);
        scheduler::nudge(thread);
    }
    Ok(())
}

/// Whether the process at `slot` has been sent SIGKILL.
pub fn killed(slot: usize) -> bool {
    SIGNALS[slot].pending.load(SeqCst) & signals::bit(SIGKILL) != 0
}

/// Whether the process at `slot` would ignore `signal`.
fn ignores(slot: usize, signal: u32) -> bool {
    let bit = signals::bit(signal);
    let these = &SIGNALS[slot];
    let ignored = these.ignored.load(SeqCst) & bit != 0 || (signals::DEFAULT_IGNORED & bit != 0 && these.caught.load(SeqCst) & bit == 0);
    signal != SIGKILL && ignored
}

/// Marks `signal` sent to the process at `slot`, unless it would ignore it.
/// Returns whether it was (so its threads should look).
fn post(slot: usize, signal: u32) -> bool {
    if ignores(slot, signal) {
        return false;
    }
    SIGNALS[slot].pending.fetch_or(signals::bit(signal), SeqCst);
    true
}
