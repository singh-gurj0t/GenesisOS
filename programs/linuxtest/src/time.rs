//! Time: the clock never steps back, on whichever processor it's read, and
//! goes as fast as the processor's own counter; and a sleep lasts as long
//! as it was asked to. `linuxtest clock SECONDS` measures the clock's error
//! over that long with every processor busy, how long sleeps last, and what
//! reading the clock costs (its lines go to the serial port as they're
//! said, so whoever started the test can hold them to a clock of its own).

use core::sync::atomic::{AtomicU32, AtomicU64, Ordering::SeqCst};

use super::*;

const CLOCK_REALTIME: u64 = 0;
const CLOCK_MONOTONIC: u64 = 1;

/// The most threads the checks here start: one for each processor.
const MOST: usize = 16;
const STACK: u64 = 16 << 10;

/// The processor's counter, read in its place among what's around it.
pub fn cycles() -> u64 {
    let (low, high): (u32, u32);
    unsafe { asm!("lfence", "rdtsc", "lfence", out("eax") low, out("edx") high, options(nomem, nostack)) };
    (high as u64) << 32 | low as u64
}

fn cpuid(leaf: u32) -> [u32; 4] {
    let (a, b, c, d): (u32, u32, u32, u32);
    unsafe { asm!("push rbx", "cpuid", "mov {b:e}, ebx", "pop rbx", b = out(reg) b, inout("eax") leaf => a, inout("ecx") 0 => c, out("edx") d) };
    [a, b, c, d]
}

fn read_ns(clock: u64) -> u64 {
    let mut time = [0u64; 2];
    sys(CLOCK_GETTIME, &[clock, time.as_mut_ptr() as u64]);
    time[0] * 1_000_000_000 + time[1]
}

/// The steady clock, in nanoseconds.
pub fn now() -> u64 {
    read_ns(CLOCK_MONOTONIC)
}

/// How fast the counter goes, in kHz, if the processor (leaf 0x15) or the
/// virtual machine it's in (leaf 0x40000010, as VMware's) says: not by
/// Genesis's clock, which is what's checked.
pub fn counter_khz() -> Option<u64> {
    if cpuid(0)[0] >= 0x15 {
        let [below, above, crystal, _] = cpuid(0x15);
        if below > 0 && above > 0 && crystal > 0 {
            return Some(crystal as u64 * above as u64 / below as u64 / 1000);
        }
    }
    let virtual_machine = cpuid(1)[2] >> 31 != 0;
    if virtual_machine && cpuid(0x4000_0000)[0] >= 0x4000_0010 {
        let khz = cpuid(0x4000_0010)[0] as u64;
        return (khz > 0).then_some(khz);
    }
    None
}

/// Microseconds `cycles` of the counter are.
pub fn us(cycles: u64, khz: u64) -> u64 {
    (cycles as u128 * 1000 / khz.max(1) as u128) as u64
}

fn processors() -> usize {
    let mut mask = 0u64;
    sys(SCHED_GETAFFINITY, &[0, 8, &raw mut mask as u64]);
    (mask.count_ones() as usize).clamp(1, MOST)
}

static STOP: AtomicU32 = AtomicU32::new(0);
/// The latest time any thread has read, by the clock and by the counter;
/// the furthest one went back after that; how often they looked; and the
/// processors they were on (a bit each).
static LATEST: [AtomicU64; 2] = [AtomicU64::new(0), AtomicU64::new(0)];
static BACK: [AtomicU64; 2] = [AtomicU64::new(0), AtomicU64::new(0)];
static LOOKS: AtomicU64 = AtomicU64::new(0);
static SEEN_ON: AtomicU64 = AtomicU64::new(0);

/// Reads the time again and again: never earlier than any thread read
/// before it.
extern "C" fn reader(_: u64) {
    let mut looks = 0;
    while STOP.load(SeqCst) == 0 {
        for (which, read) in [(|| read_ns(CLOCK_MONOTONIC)) as fn() -> u64, cycles].iter().enumerate() {
            let before = LATEST[which].load(SeqCst);
            let now = read();
            BACK[which].fetch_max(before.saturating_sub(now), SeqCst);
            LATEST[which].fetch_max(now, SeqCst);
        }
        looks += 1;
        if looks % 256 == 0 {
            let mut core = 0u32;
            sys(GETCPU, &[&raw mut core as u64, 0]);
            SEEN_ON.fetch_or(1 << (core % 64), SeqCst);
        }
    }
    LOOKS.fetch_add(looks, SeqCst);
}

/// Only calculates, till it's told to stop.
extern "C" fn busy(_: u64) {
    while STOP.load(SeqCst) == 0 {
        for _ in 0..1000 {
            core::hint::spin_loop();
        }
    }
}

/// Runs `f` while `count` threads run `work`.
fn beside(count: usize, work: extern "C" fn(u64), f: impl FnOnce()) {
    static mut TIDS: [u32; MOST] = [0; MOST];
    let stacks = sys(MMAP, &[0, STACK * MOST as u64, 3, 0x22, u64::MAX, 0]) as u64;
    let tid = |i: usize| unsafe { (&raw mut TIDS as *mut u32).add(i) };
    STOP.store(0, SeqCst);
    let started = (0..count.min(MOST)).take_while(|&i| spawn(work, i as u64, stacks + STACK * (i as u64 + 1), tid(i)) > 0).count();
    f();
    STOP.store(1, SeqCst);
    (0..started).for_each(|i| join(tid(i)));
    sys(MUNMAP, &[stacks, STACK * MOST as u64]);
}

/// Sleeps `ms` `times` times: the shortest, the longest and all together,
/// by the counter, in microseconds.
fn sleeps(ms: u64, times: u64, khz: u64) -> (u64, u64, u64) {
    let (mut shortest, mut longest, mut all) = (u64::MAX, 0, 0);
    for _ in 0..times {
        let from = cycles();
        nap(ms);
        let took = us(cycles() - from, khz);
        (shortest, longest, all) = (shortest.min(took), longest.max(took), all + took);
    }
    (shortest, longest, all)
}

pub fn run() {
    let cores = processors();
    // Read on every processor at once, for half a second by the counter.
    let khz = counter_khz();
    let (from, start) = (read_ns(CLOCK_MONOTONIC), cycles());
    beside(cores, reader, || nap(500));
    let (ns, passed) = (read_ns(CLOCK_MONOTONIC) - from, cycles() - start);
    let measured = (passed as u128 * 1_000_000 / ns.max(1) as u128) as u64;
    let on = SEEN_ON.load(SeqCst).count_ones();
    check(
        BACK[0].load(SeqCst) == 0 && (cores == 1 || on > 1),
        format_args!(
            "the clock read {} times by {cores} threads at once, on {on} processors: never earlier than any read before (by at most {} ns; the processors' own counters by {})",
            LOOKS.load(SeqCst),
            BACK[0].load(SeqCst),
            BACK[1].load(SeqCst)
        ),
    );
    match khz {
        // (A thousandth apart: more than the counter's rate is ever off by.)
        Some(khz) => check(
            measured.abs_diff(khz) <= khz / 1000,
            format_args!("the clock goes as fast as the processor's counter: {measured} kHz by it, {khz} as it says"),
        ),
        None => say!("linuxtest: (neither the processor nor the virtual machine says how fast its counter goes: {measured} kHz by the clock)"),
    }

    // A sleep lasts as long as asked, or a little longer: never shorter.
    let khz = khz.unwrap_or(measured);
    let (shortest, longest, all) = sleeps(10, 30, khz);
    check(
        shortest >= 9_990 && all / 30 < 16_000,
        format_args!("30 sleeps of 10 ms, by the processor's counter: {} us on average, {shortest} to {longest}", all / 30),
    );
    let (mut shortest, mut longest) = (u64::MAX, 0);
    let mut word = 5u32;
    for _ in 0..20 {
        let from = cycles();
        sys(FUTEX, &[&raw mut word as u64, 128, 5, [0u64, 5_000_000].as_ptr() as u64]);
        let took = us(cycles() - from, khz);
        (shortest, longest) = (shortest.min(took), longest.max(took));
    }
    let from = cycles();
    sys(POLL, &[0, 0, 7]);
    let polled = us(cycles() - from, khz);
    check(shortest >= 4_990 && polled >= 6_990, format_args!("time-outs aren't early either: a futex's of 5 ms {shortest} to {longest} us, poll's of 7 ms {polled} us"));

    // Until a time by the clock (as a program that draws 60 times a second
    // waits for its next frame): each on time, none adding to the next's.
    let begin = read_ns(CLOCK_MONOTONIC);
    let mut latest = 0;
    let mut early = 0;
    for i in 1..=30u64 {
        let until = begin + i * 16_666_667;
        sys(CLOCK_NANOSLEEP, &[CLOCK_MONOTONIC, 1, [until / 1_000_000_000, until % 1_000_000_000].as_ptr() as u64, 0]);
        let now = read_ns(CLOCK_MONOTONIC);
        latest = latest.max(now.saturating_sub(until) / 1000);
        early += (now < until) as u32;
    }
    check(early == 0, format_args!("30 sleeps until a time, a 60th of a second apart: {early} ended early, the latest {latest} us after"));
}

/// `linuxtest clock SECONDS`: see the top.
pub fn measure(seconds: u64) {
    let cores = processors();
    let khz = counter_khz();
    say!("linuxtest: clock: {cores} processors; the counter's rate: {khz:?} kHz; it's {}", if cpuid(0x8000_0007)[3] & 1 << 8 != 0 { "invariant" } else { "not said to be invariant" });
    let khz = khz.unwrap_or(2_688_000);
    let note = |what: &str| {
        let (tsc, steady, wall) = (cycles(), read_ns(CLOCK_MONOTONIC), read_ns(CLOCK_REALTIME));
        say!("linuxtest: clock: {what} counter {tsc} steady {} us wall {} us", steady / 1000, wall / 1000);
        (tsc, steady / 1000, wall / 1000)
    };
    let measured = |what: &str, threads: usize, seconds: u64| {
        let mut ends = [(0, 0, 0); 2];
        let mut slept = (0, 0, 0);
        beside(threads, busy, || {
            ends[0] = note("from");
            let until = ends[0].0 + seconds * khz * 1000;
            let mut times = 0;
            while cycles() < until {
                let (shortest, longest, all) = sleeps(10, 10, khz);
                slept = (if times == 0 { shortest } else { shortest.min(slept.0) }, longest.max(slept.1), slept.2 + all);
                times += 10;
            }
            slept.2 /= times.max(1);
            ends[1] = note("to");
        });
        let [from, to] = ends;
        let real = us(to.0 - from.0, khz);
        let (steady, wall) = (to.1 - from.1, to.2.wrapping_sub(from.2) as i64);
        say!(
            "linuxtest: clock: {what}: in {real} us by the counter the steady clock went {steady} ({} ppm off), the time of day {wall}; sleeps of 10 ms took {} us on average ({} to {})",
            (steady as i64 - real as i64) * 1_000_000 / real.max(1) as i64,
            slept.2,
            slept.0,
            slept.1
        );
    };
    measured("idle", 0, seconds / 4);
    measured("every processor busy", cores, seconds);
    measured("twice as many threads busy", 2 * cores, seconds / 2);
    for (clock, name) in [(CLOCK_MONOTONIC, "CLOCK_MONOTONIC"), (CLOCK_REALTIME, "CLOCK_REALTIME")] {
        // (The best of some: nothing else got in its way.)
        let mut best = u64::MAX;
        let from = cycles();
        for _ in 0..200 {
            let from = cycles();
            for _ in 0..500 {
                let mut time = [0u64; 2];
                sys(CLOCK_GETTIME, &[clock, time.as_mut_ptr() as u64]);
            }
            best = best.min(cycles() - from);
        }
        let all = cycles() - from;
        say!("linuxtest: clock: reading {name}: {} ns on average, {} at best", all / 100 * 1000 / khz, best * 2000 / khz);
    }
    say!("linuxtest: clock: getpid, to compare: {} ns", {
        let from = cycles();
        (0..100_000).for_each(|_| {
            sys(GETPID, &[]);
        });
        (cycles() - from) / 100 * 1000 / khz
    });
}
