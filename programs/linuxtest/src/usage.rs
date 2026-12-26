//! What a program uses, and what it leaves behind: the processor time it's
//! told (`clock_gettime`, `getrusage`, `times`, `wait4`, /proc) is what it
//! had, a busy one's and a sleeping one's; and the locks a thread held when
//! it ended are marked so (`set_robust_list`).

use core::sync::atomic::{AtomicU32, AtomicU64, Ordering::SeqCst};

use super::*;

const GETRUSAGE: u64 = 98;
const TIMES: u64 = 100;
const SET_ROBUST_LIST: u64 = 273;
const GET_ROBUST_LIST: u64 = 274;
const PROCESS_TIME: u64 = 2;
const THREAD_TIME: u64 = 3;

/// The time by `clock`, in microseconds.
fn us(clock: u64) -> u64 {
    let mut time = [0u64; 2];
    match sys(CLOCK_GETTIME, &[clock, time.as_mut_ptr() as u64]) {
        0 => time[0] * 1_000_000 + time[1] / 1000,
        problem => problem as u64,
    }
}

/// The clock of process `pid`'s processor time, as a C library makes it
/// (`clock_getcpuclockid`).
fn clock_of(pid: i64) -> u64 {
    (!(pid as i32) << 3 | 2) as u32 as u64
}

/// Calculates for `ms` by the steady clock, looking at it only now and then.
fn busy(ms: u64) {
    let until = time::now() + ms * 1_000_000;
    while time::now() < until {
        for _ in 0..20_000 {
            core::hint::spin_loop();
        }
    }
}

/// Is in the kernel for `ms`: reads a lot of zeros.
fn busy_in_kernel(ms: u64) {
    let zeros = sys(OPEN, &[c"/dev/zero".as_ptr() as u64, 0, 0]) as u64;
    let memory = sys(MMAP, &[0, 1 << 20, 3, 0x22, u64::MAX, 0]) as u64;
    let until = time::now() + ms * 1_000_000;
    while time::now() < until {
        sys(READ, &[zeros, memory, 1 << 20]);
    }
}

/// User and system time in a `struct rusage`, in microseconds.
fn rusage(who: i64) -> (u64, u64) {
    let mut usage = [0u64; 18];
    sys(GETRUSAGE, &[who as u64, usage.as_mut_ptr() as u64]);
    (usage[0] * 1_000_000 + usage[1], usage[2] * 1_000_000 + usage[3])
}

/// User and system time in /proc/`pid`/stat, in hundredths of a second.
fn in_proc(pid: i64) -> Option<(u64, u64)> {
    let mut path = Out::new();
    let _ = write!(path, "/proc/{pid}/stat\0");
    let fd = sys(OPEN, &[path.line.as_ptr() as u64, 0, 0]);
    let mut line = [0u8; 512];
    let got = sys(READ, &[fd as u64, line.as_mut_ptr() as u64, 512]);
    sys(CLOSE, &[fd as u64]);
    let line = core::str::from_utf8(line.get(..got.max(0) as usize)?).ok()?;
    // (After the name, which may have spaces, the third is field 14.)
    let mut fields = line[line.rfind(')')? + 2..].split(' ').skip(11).map(|field| field.parse().ok());
    Some((fields.next()??, fields.next()??))
}

pub fn run() {
    // Its own: as long as it calculates, and not while it sleeps.
    let from = [CLOCK_STEADY, PROCESS_TIME, THREAD_TIME].map(us);
    busy(200);
    let after = [CLOCK_STEADY, PROCESS_TIME, THREAD_TIME].map(us);
    nap(200);
    let last = [CLOCK_STEADY, PROCESS_TIME, THREAD_TIME].map(us);
    let used = [0, 1, 2].map(|i| after[i] - from[i]);
    let slept = [0, 1, 2].map(|i| last[i] - after[i]);
    let near = |time: u64, all: u64| time <= all + 1000 && time >= all / 2;
    check(near(used[1], used[0]) && near(used[2], used[0]), format_args!("processor time: {} us calculating are {} of the process's and {} of the thread's", used[0], used[1], used[2]));
    check(slept[1] < 20_000 && slept[2] < 20_000, format_args!("processor time: {} us asleep are {} of the process's and {} of the thread's", slept[0], slept[1], slept[2]));

    let (mut back, mut previous) = (0, [0; 2]);
    for _ in 0..20_000 {
        let now = [PROCESS_TIME, THREAD_TIME].map(us);
        back += (now[0] < previous[0] || now[1] < previous[1]) as u32;
        previous = now;
    }
    check(back == 0, format_args!("processor time never goes back ({back} of 20000 times)"));

    children();
    of_threads();
    let wrong = [sys(GETRUSAGE, &[2, 0]), sys(GETRUSAGE, &[0, 0]), us(clock_of(4_000_000)) as i64, us(77) as i64];
    check(wrong == [-EINVAL, -EFAULT, -EINVAL, -EINVAL], format_args!("processor time: what's refused: {wrong:?}"));
    locks_left();
}

const CLOCK_STEADY: u64 = 1;

/// Children's: while they run, by /proc and their clocks; and once they've
/// ended, by whoever waited for them.
fn children() {
    let before = rusage(-1);
    let mut kinds = [(0, 0, 0u64, (0u64, 0u64)); 3];
    let work: [fn(u64); 3] = [busy, busy_in_kernel, nap];
    for (kind, work) in kinds.iter_mut().zip(work) {
        let child = fork_with(|| {
            work(300);
            0
        });
        nap(200);
        let (user, system) = in_proc(child).unwrap_or((u64::MAX, 0));
        let clock = us(clock_of(child));
        let mut usage = [0u64; 18];
        let mut status = 0u32;
        sys(WAIT4, &[child as u64, &raw mut status as u64, 0, usage.as_mut_ptr() as u64]);
        *kind = (user, system, clock, (usage[0] * 1_000_000 + usage[1], usage[2] * 1_000_000 + usage[3]));
    }
    let after = rusage(-1);
    let [calculating, reading, sleeping] = kinds;
    // (After 200 of 300 ms: at least half that; more, if this process was
    // kept waiting for its turn.)
    check(
        calculating.0.saturating_add(calculating.1) >= 9 && calculating.0 < u64::MAX && calculating.2 >= 90_000 && sleeping.0 + sleeping.1 <= 3 && sleeping.2 < 30_000,
        format_args!("processor time of a child, seen meanwhile: calculating {calculating:?}, asleep {sleeping:?} (hundredths of a second in /proc, us by its clock, then as wait4 says)"),
    );
    let all = |(user, system): (u64, u64)| user + system;
    check(
        calculating.3.0 > 150_000 && calculating.3.0 > calculating.3.1 * 3 && reading.3.1 > 100_000 && reading.3.1 > reading.3.0 && all(sleeping.3) < 30_000,
        format_args!("processor time of a child that ended (own code, kernel): calculating {:?}, reading {:?}, asleep {:?}", calculating.3, reading.3, sleeping.3),
    );
    let gained = (after.0 - before.0, after.1 - before.1);
    let wanted = kinds.iter().fold((0, 0), |sum, kind| (sum.0 + kind.3.0, sum.1 + kind.3.1));
    let mut tms = [0u64; 4];
    let passed = sys(TIMES, &[tms.as_mut_ptr() as u64]);
    let hundredths = (after.0 / 10_000, after.1 / 10_000);
    check(
        gained.0.abs_diff(wanted.0) <= 3 && gained.1.abs_diff(wanted.1) <= 3 && (tms[2], tms[3]) == hundredths && tms[0] + tms[1] > 0 && passed > 0,
        format_args!("processor time of all children: {gained:?} us more; times says {tms:?}"),
    );
}

/// Two threads busy at once: the process's time is both's.
fn of_threads() {
    static TIDS: [AtomicU32; 2] = [AtomicU32::new(0), AtomicU32::new(0)];
    static HAD: [AtomicU64; 2] = [AtomicU64::new(0), AtomicU64::new(0)];
    extern "C" fn work(which: u64) {
        let from = us(THREAD_TIME);
        busy(150);
        HAD[which as usize].store(us(THREAD_TIME) - from, SeqCst);
    }
    let stacks = sys(MMAP, &[0, 32 << 10, 3, 0x22, u64::MAX, 0]) as u64;
    let from = us(PROCESS_TIME);
    for (i, tid) in TIDS.iter().enumerate() {
        spawn(work, i as u64, stacks + (i as u64 + 1) * (16 << 10), tid.as_ptr());
    }
    TIDS.iter().for_each(|tid| join(tid.as_ptr()));
    let all = us(PROCESS_TIME) - from;
    let had = [HAD[0].load(SeqCst), HAD[1].load(SeqCst)];
    sys(MUNMAP, &[stacks, 32 << 10]);
    let sum = had[0] + had[1];
    check(had.iter().all(|&had| had > 30_000 && had < 170_000) && all >= sum && all < sum + 40_000, format_args!("processor time of two threads: {had:?} us, the process's {all}, theirs kept once they've ended"));
}

/// A lock as a C library keeps it in a thread's list: where the next is,
/// and the word.
#[repr(C)]
struct Lock {
    next: AtomicU64,
    word: AtomicU32,
}

/// The locks a thread held, and the one it was just taking.
fn locks_left() {
    const WAITERS: u32 = 1 << 31;
    const OWNER_DIED: u32 = 1 << 30;
    static LOCKS: [Lock; 3] = [const { Lock { next: AtomicU64::new(0), word: AtomicU32::new(0) } }; 3];
    static HEAD: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];
    static TID: AtomicU32 = AtomicU32::new(0);
    static HELD: AtomicU32 = AtomicU32::new(0);
    extern "C" fn holder(_: u64) {
        let tid = sys(GETTID, &[]) as u32;
        // The first is held and waited for, the second another's; the third
        // isn't in the list yet.
        LOCKS[0].word.store(tid | WAITERS, SeqCst);
        LOCKS[1].word.store(tid + 1, SeqCst);
        LOCKS[2].word.store(tid, SeqCst);
        let at = |i: usize| &raw const LOCKS[i] as u64;
        LOCKS[0].next.store(at(1), SeqCst);
        LOCKS[1].next.store(HEAD.as_ptr() as u64, SeqCst);
        HEAD[0].store(at(0), SeqCst);
        HEAD[1].store(8, SeqCst);
        HEAD[2].store(at(2), SeqCst);
        sys(SET_ROBUST_LIST, &[HEAD.as_ptr() as u64, 24]);
        HELD.store(tid, SeqCst);
        sys(FUTEX, &[HELD.as_ptr() as u64, 1, 1]);
        nap(50);
    }
    let mut told = [7u64, 7];
    let none = sys(GET_ROBUST_LIST, &[0, told.as_mut_ptr() as u64, told.as_mut_ptr() as u64 + 8]);
    let own = told;
    let wrong = [sys(SET_ROBUST_LIST, &[HEAD.as_ptr() as u64, 23]), sys(GET_ROBUST_LIST, &[4_000_000, told.as_mut_ptr() as u64, told.as_mut_ptr() as u64 + 8])];
    let stack = sys(MMAP, &[0, 16 << 10, 3, 0x22, u64::MAX, 0]) as u64;
    spawn(holder, 0, stack + (16 << 10), TID.as_ptr());
    while HELD.load(SeqCst) == 0 {
        sys(FUTEX, &[HELD.as_ptr() as u64, 0, 0, 0]);
    }
    let tid = HELD.load(SeqCst);
    let others = sys(GET_ROBUST_LIST, &[tid as u64, told.as_mut_ptr() as u64, told.as_mut_ptr() as u64 + 8]);
    let woken = sys(FUTEX, &[LOCKS[0].word.as_ptr() as u64, 0, (tid | WAITERS) as u64, [10u64, 0].as_ptr() as u64]);
    join(TID.as_ptr());
    sys(MUNMAP, &[stack, 16 << 10]);
    let words = [0, 1, 2].map(|i| LOCKS[i].word.load(SeqCst));
    check(
        none == 0 && own == [0, 24] && wrong == [-EINVAL, -ESRCH] && others == 0 && told == [HEAD.as_ptr() as u64, 24],
        format_args!("get_robust_list: none at first ({own:x?}), a thread's ({told:x?}); what's refused: {wrong:?}"),
    );
    check(
        (woken == 0 || woken == -EAGAIN) && words == [WAITERS | OWNER_DIED, tid + 1, OWNER_DIED],
        format_args!("a thread ended holding locks: who waits is woken ({woken}), and they say so ({words:x?})"),
    );
}
