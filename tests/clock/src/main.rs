//! Runs the kernel's own clock (kernel/src/time.rs, and the date and time,
//! kernel/src/rtc.rs) on a computer that's made up: its cycle counter, its
//! power-management timer or HPET, and its clock chip all follow one true
//! time, which each case sets going its own way. Reading a timer takes as
//! long as the case says, and now and then the computer is held up for some
//! milliseconds, between any two reads, as a virtual machine is.
//!
//! The rate that's found must be close however slow the timers are to read,
//! and the time must be true, and never go back: when the rate is measured
//! again, on cores whose counters differ, after sleeping, and by the timer's
//! interrupts where the counter isn't steady.
//!
//! The kernel's clock is one for all, set up once: so each case is run in a
//! process of its own (this program again, with the case's number).

use std::cell::Cell;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU32, AtomicU64, Ordering::SeqCst};

#[path = "../../../kernel/src/rtc.rs"]
#[allow(dead_code)]
mod rtc;
#[path = "../../../kernel/src/time.rs"]
#[allow(dead_code)]
mod time;

/// The made-up computer.
mod computer {
    use super::*;

    /// The true time, in nanoseconds; or, for cases with real threads, it's
    /// this PC's (`REAL`).
    pub static NOW: AtomicU64 = AtomicU64::new(0);
    pub static REAL: AtomicBool = AtomicBool::new(false);
    /// How long reading a timer takes, and how often (one in so many) the
    /// computer is held up then, for how long at the most.
    pub static READING: AtomicU64 = AtomicU64::new(0);
    pub static HELD_UP: AtomicU64 = AtomicU64::new(0);
    pub static HOLD_UP: AtomicU64 = AtomicU64::new(0);
    /// The cycle counter's true rate; what's taken from it, for a counter
    /// that began again; and what the processor says of it.
    pub static CYCLES: AtomicU64 = AtomicU64::new(0);
    pub static TAKEN: AtomicU64 = AtomicU64::new(0);
    pub static STEADY: AtomicBool = AtomicBool::new(true);
    pub static SAYS: AtomicU64 = AtomicU64::new(0);
    /// The reference timer's bits: 24 or 32 (of the power-management
    /// timer), or 64 (the HPET, read below). 0: neither's there.
    pub static TIMER_BITS: AtomicU32 = AtomicU32::new(24);
    /// The date and time (in seconds) when the computer started, and how
    /// many parts in a million the clock chip is fast.
    pub static DATE: AtomicU64 = AtomicU64::new(1_798_200_000);
    pub static CHIP_FAST: AtomicI64 = AtomicI64::new(0);
    static CHOSEN: AtomicU32 = AtomicU32::new(0);
    static SEED: AtomicU64 = AtomicU64::new(1);

    pub fn seed(seed: u64) {
        SEED.store(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1, SeqCst);
    }

    fn drawn(most: u64) -> u64 {
        let mut x = SEED.load(SeqCst);
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        SEED.store(x, SeqCst);
        (x >> 8) % most.max(1)
    }

    pub fn now() -> u64 {
        static START: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
        if REAL.load(SeqCst) { START.get_or_init(std::time::Instant::now).elapsed().as_nanos() as u64 } else { NOW.load(SeqCst) }
    }

    /// Something takes that long; and the computer may be held up.
    pub fn takes(nanoseconds: u64) {
        let every = HELD_UP.load(SeqCst);
        let held = if every > 0 && drawn(every) == 0 { drawn(HOLD_UP.load(SeqCst)) } else { 0 };
        NOW.fetch_add(nanoseconds + held, SeqCst);
    }

    fn scaled(rate: u64) -> u64 {
        (now() as u128 * rate as u128 / 1_000_000_000) as u64
    }

    /// Some of the time passes before a timer is read, and the rest after.
    fn timer(rate: u64) -> u64 {
        let before = drawn(READING.load(SeqCst) + 1);
        takes(before);
        let count = scaled(rate);
        takes(READING.load(SeqCst) - before);
        count
    }

    pub fn power_management() -> u32 {
        // (It's been counting since long before.)
        timer(3_579_545).wrapping_add(0xFF_0000) as u32
    }

    /// A timer to be measured, 62.5 MHz fast, as slow to read.
    pub fn apic_timer() -> u64 {
        timer(62_500_000)
    }

    pub fn cycles() -> u64 {
        takes(10);
        (scaled(CYCLES.load(SeqCst)) + 5_000_000_000).wrapping_sub(TAKEN.load(SeqCst)).wrapping_add_signed(AHEAD.get())
    }

    /// The clock chip's registers, as of the last whole second.
    pub fn chip(register: u8) -> u8 {
        takes(READING.load(SeqCst));
        let fast = now() as i128 * CHIP_FAST.load(SeqCst) as i128 / 1_000_000;
        let date = rtc::DateTime::at(DATE.load(SeqCst) + now().wrapping_add_signed(fast as i64) / 1_000_000_000);
        match register {
            0x00 => date.second,
            0x02 => date.minute,
            0x04 => date.hour,
            0x07 => date.day,
            0x08 => date.month,
            0x09 => (date.year - 2000) as u8,
            0x0A => 0,
            _ => 0b110, // binary, and 24 hours
        }
    }

    pub fn choose(register: u8) {
        CHOSEN.store(register as u32, SeqCst);
    }

    pub fn chosen() -> u8 {
        CHOSEN.load(SeqCst) as u8
    }
}

thread_local! {
    /// The core this thread is, and how far ahead its cycle counter is.
    static CORE: Cell<Option<&'static smp::Cpu>> = const { Cell::new(None) };
    static AHEAD: Cell<i64> = const { Cell::new(0) };
}

// What the clock uses of the rest of the kernel.

mod cpu {
    use super::*;

    pub fn cycles_now() -> u64 {
        computer::cycles()
    }

    pub fn cpuid(leaf: u32) -> (u32, u32, u32, u32) {
        let says = computer::SAYS.load(SeqCst) as u32;
        match leaf {
            0 => (if says > 0 { 0x16 } else { 0xD }, 0, 0, 0),
            // (A crystal of 1 kHz, as it's only the product that counts.)
            0x15 if says > 0 => (1, says, 1000, 0),
            0x8000_0000 => (0x8000_0008, 0, 0, 0),
            0x8000_0007 => (0, 0, 0, if computer::STEADY.load(SeqCst) { 1 << 8 } else { 0 }),
            _ => (0, 0, 0, 0),
        }
    }

    pub fn without_interrupts<R>(f: impl FnOnce() -> R) -> R {
        f()
    }

    pub unsafe fn inl(_port: u16) -> u32 {
        computer::power_management()
    }

    pub unsafe fn inb(_port: u16) -> u8 {
        computer::chip(computer::chosen())
    }

    pub unsafe fn outb(_port: u16, value: u8) {
        computer::choose(value);
    }
}

mod acpi {
    use super::*;

    pub fn pm_timer() -> Option<(u16, u32)> {
        match computer::TIMER_BITS.load(SeqCst) {
            24 => Some((0x608, 0xFF_FFFF)),
            32 => Some((0x608, u32::MAX)),
            _ => None,
        }
    }

    pub fn hpet() -> Option<u64> {
        None
    }
}

mod memory {
    pub fn map_device_memory(_address: u64, _size: u64) -> Option<u64> {
        None
    }
}

mod interrupts {
    use super::*;

    pub const TIMER_HZ: u64 = 1000;
    pub static COUNTED: AtomicU64 = AtomicU64::new(0);

    pub fn interrupts_counted() -> u64 {
        COUNTED.load(SeqCst)
    }

    pub fn ticks() -> u64 {
        time::nanoseconds() / 1_000_000
    }
}

mod smp {
    use super::*;

    pub struct Cpu {
        pub cycles_ahead: AtomicI64,
    }

    impl Cpu {
        pub fn new() -> &'static Cpu {
            Box::leak(Box::new(Cpu { cycles_ahead: AtomicI64::new(0) }))
        }
    }

    pub fn ready() -> bool {
        CORE.get().is_some()
    }

    pub fn current() -> &'static Cpu {
        CORE.get().expect("not a core")
    }
}

mod sync {
    pub use spin::Mutex;
}

// The cases.

const MILLISECOND: u64 = 1_000_000;
const SECOND: u64 = 1_000_000_000;
const I7: u64 = 2_688_000_000;

/// Parts in a million by which `is` is off `should`.
fn off(is: u64, should: u64) -> f64 {
    (is as f64 - should as f64) * 1e6 / should as f64
}

fn set(what: &AtomicU64, to: u64) {
    what.store(to, SeqCst);
}

/// The cycle counter's rate is found by reading the timer: roughly, then
/// again five seconds later. So is another timer's, by the cycle counter.
/// The time and the wall clock are read all along.
fn rate(reading: u64, held_up: u64, hold_up: u64, bits: u32, says: bool) -> String {
    set(&computer::CYCLES, I7);
    set(&computer::READING, reading);
    set(&computer::HELD_UP, held_up);
    set(&computer::HOLD_UP, hold_up);
    computer::TIMER_BITS.store(bits, SeqCst);
    if says {
        set(&computer::SAYS, I7 / 1000);
    }
    let started = computer::now();
    match time::init() {
        Ok(time::Rate::Said(_)) => assert!(says, "no one said the rate"),
        Ok(time::Rate::Measured(_)) => assert!(!says, "the rate that's said wasn't believed"),
        Err(why) => panic!("no rate was found: {why}"),
    }
    let took = (computer::now() - started) / MILLISECOND;
    let rough = off(time::rate().unwrap(), I7);
    assert!(rough.abs() < 10_000.0, "the first rate is {rough:+.0} millionths off");
    assert!(took < 5000, "finding the rate took {took} ms");
    let apic = off(time::rate_of(&computer::apic_timer).expect("the APIC timer wasn't measured"), 62_500_000);
    assert!(apic.abs() < 20_000.0, "the APIC timer's rate is {apic:+.0} millionths off");

    rtc::start();
    let (mut last, mut last_date) = (0, 0);
    let mut go = |until: u64| {
        while computer::now() < until {
            let (now, date) = (time::nanoseconds(), rtc::nanoseconds());
            assert!(now >= last, "the time went back by {} ns", last - now);
            assert!(date >= last_date, "the date and time went back by {} ns", last_date - date);
            (last, last_date) = (now, date);
            computer::takes(200_000);
        }
    };
    go(started + 5 * SECOND);
    let again = time::measure_again().map(|(rate, _)| off(rate, I7));
    assert!(again.is_some() != says, "it was measured again: {}", again.is_some());
    let fine = again.unwrap_or(rough);
    // (Each reading of the timer may be off by as long as it takes: over
    // five seconds.)
    let allowed = 5.0 + reading as f64 * 2.0 * 1e6 / 5e9;
    assert!(fine.abs() < allowed, "the rate is {fine:+.1} millionths off at last, with {allowed:.1} allowed");
    let (before, true_before) = (time::nanoseconds(), computer::now());
    go(true_before + 20 * SECOND);
    let clock = off(time::nanoseconds() - before, computer::now() - true_before);
    assert!(clock.abs() < allowed + 1.0, "the time goes {clock:+.1} millionths off");
    let date = computer::DATE.load(SeqCst) * SECOND + computer::now();
    let behind = (rtc::nanoseconds() as i128 - date as i128) as f64 / 1e9;
    assert!((-1.1..1.1).contains(&behind), "the date and time is {behind:+.2} s off");
    format!("first {rough:+.0} millionths off, in {took} ms; then {fine:+.1}; another timer {apic:+.0}")
}

/// The timers can't be read together at all: no rate then, but in the end
/// an answer.
fn hopeless() -> String {
    set(&computer::CYCLES, I7);
    set(&computer::READING, SECOND / 2);
    assert!(time::init().is_err(), "a rate was found");
    set(&interrupts::COUNTED, 1234);
    assert!(time::nanoseconds() == 1234 * MILLISECOND, "the timer's interrupts don't count the time");
    String::from("counted by interrupts instead")
}

/// The counter isn't steady: the first core's interrupts count.
fn unsteady() -> String {
    set(&computer::CYCLES, I7);
    set(&computer::READING, 1000);
    computer::STEADY.store(false, SeqCst);
    assert!(time::init().is_err(), "it's used all the same");
    set(&interrupts::COUNTED, 5000);
    assert!(time::nanoseconds() == 5 * SECOND && !time::is_steady());
    assert!(time::rate_of(&computer::apic_timer).is_some_and(|rate| off(rate, 62_500_000).abs() < 1000.0), "another timer isn't measured well");
    String::from("counted by interrupts")
}

/// Four cores whose counters are so far (in cycles) ahead of the first's
/// ask for the time at once, telling each other the latest, while the rate
/// is set anew again and again.
fn cores(ahead: [i64; 3], differ: bool) -> String {
    computer::REAL.store(true, SeqCst);
    set(&computer::CYCLES, I7);
    CORE.set(Some(smp::Cpu::new()));
    time::init().unwrap_or_else(|why| panic!("no rate was found: {why}"));
    let latest: &AtomicU64 = Box::leak(Box::new(AtomicU64::new(0)));
    let stop: &AtomicBool = Box::leak(Box::new(AtomicBool::new(false)));
    let ask = || {
        let mut asked = 0u64;
        while !stop.load(SeqCst) {
            let told = latest.load(SeqCst);
            let now = time::nanoseconds();
            assert!(now >= told, "the time went back by {} ns from one core to another", told - now);
            latest.fetch_max(now, SeqCst);
            asked += 1;
        }
        asked
    };
    let threads: Vec<_> = ahead
        .into_iter()
        .map(|ahead| {
            let cpu = smp::Cpu::new();
            time::expect();
            let thread = std::thread::spawn(move || {
                CORE.set(Some(cpu));
                AHEAD.set(ahead);
                time::answer();
                ask()
            });
            while !time::meet(cpu) {
                std::thread::yield_now();
            }
            thread
        })
        .collect();
    assert!(time::apart().is_some() == differ, "the counters were found {:?} ns apart", time::apart());
    let (began, true_start) = (time::nanoseconds(), computer::now());
    let mut set = 0;
    while computer::now() - true_start < 1500 * MILLISECOND {
        set += time::measure_again().is_some() as u32;
        let told = latest.load(SeqCst);
        let now = time::nanoseconds();
        assert!(now >= told, "the time went back by {} ns on the first core", told - now);
        latest.fetch_max(now, SeqCst);
    }
    let clock = off(time::nanoseconds() - began, computer::now() - true_start);
    stop.store(true, SeqCst);
    let asked: u64 = threads.into_iter().map(|thread| thread.join().expect("a core failed")).sum();
    assert!(clock.abs() < 2000.0, "the time goes {clock:+.0} millionths off");
    assert!(set > 0, "the rate was never set anew");
    format!("asked {asked} times by three, while the rate was set {set} times; {clock:+.0} millionths off")
}

/// The computer sleeps, for `slept` seconds: its counter goes on, or stands
/// still, or begins again.
fn sleeping(slept: u64, counter: &str) -> String {
    set(&computer::CYCLES, I7);
    set(&computer::READING, 1000);
    time::init().unwrap_or_else(|why| panic!("no rate was found: {why}"));
    rtc::start();
    computer::takes(3 * SECOND);
    let before = (time::nanoseconds(), time::with_sleep(), rtc::nanoseconds());
    let asleep = time::falling_asleep();
    computer::takes(slept * SECOND);
    let missing = |cycles: u64| computer::TAKEN.fetch_add(cycles, SeqCst);
    let ran = match counter {
        "goes on" => slept,
        "stands still" => {
            missing(slept * I7);
            0
        }
        _ => {
            missing(computer::cycles() - 1000);
            0
        }
    };
    let missed = time::woke(asleep);
    let after = (time::nanoseconds(), time::with_sleep(), rtc::nanoseconds());
    let passed = [after.0 - before.0, after.1 - before.1, after.2 - before.2].map(|time| time as f64 / 1e9);
    let near = |is: f64, should: u64, by: f64| (is - should as f64).abs() <= by;
    assert!(after.0 >= before.0 && near(passed[0], ran, 0.1), "the time went on by {} s, not {ran}", passed[0]);
    assert!(near(passed[1], slept, 1.1), "with its sleep, by {} s, not {slept}", passed[1]);
    assert!(near(passed[2], slept, 1.1), "the date and time, by {} s, not {slept}", passed[2]);
    format!("the time went on by {:.2} s, with its sleep by {:.2}, the date and time by {:.2} (missed: {missed} ms)", passed[0], passed[1], passed[2])
}

/// The clock chip is a little faster or slower than the cycle counter: the
/// date and time follows it, without a step back.
fn drifting(fast: i64) -> String {
    set(&computer::CYCLES, I7);
    set(&computer::READING, 1000);
    time::init().unwrap_or_else(|why| panic!("no rate was found: {why}"));
    computer::CHIP_FAST.store(fast, SeqCst);
    rtc::start();
    let (mut last, mut most) = (0, 0.0f64);
    while computer::now() < 2 * 3600 * SECOND {
        let date = rtc::nanoseconds();
        assert!(date >= last, "the date and time went back by {} ns", last - date);
        last = date;
        let chip = (computer::DATE.load(SeqCst) as f64) * 1e9 + computer::now() as f64 * (1.0 + fast as f64 / 1e6);
        most = most.max(((date as f64 - chip) / 1e9).abs());
        computer::takes(20 * MILLISECOND);
    }
    assert!(most < 1.2, "it was {most:.2} s off the clock chip");
    format!("never more than {most:.2} s off in two hours")
}

type Case = (String, Box<dyn Fn() -> String>);

fn cases() -> Vec<Case> {
    let mut all: Vec<Case> = Vec::new();
    // (A timer of this PC's takes a microsecond to read; a virtual
    // machine's 10 to 30; and on a laptop with its battery low, it was
    // some hundreds.)
    for (what, reading, held_up, hold_up) in [
        ("a computer's own timers", 1_000, 0, 0),
        ("a virtual machine's timers", 25_000, 0, 0),
        ("a virtual machine that's often held up", 25_000, 40, 15 * MILLISECOND),
        ("a slow one", 200_000, 0, 0),
        ("a slow one that's held up", 200_000, 40, 30 * MILLISECOND),
        ("a very slow one that's held up", 1_000_000, 100, 60 * MILLISECOND),
        ("one as slow as it may be", 4_000_000, 0, 0),
    ] {
        for bits in [24, 32] {
            for says in [false, true] {
                let told = if says { ", its rate said" } else { "" };
                all.push((format!("{what} ({bits} bits{told})"), Box::new(move || rate(reading, held_up, hold_up, bits, says))));
            }
        }
    }
    all.push(("timers too slow to go by".into(), Box::new(hopeless)));
    all.push(("a cycle counter that isn't steady".into(), Box::new(unsteady)));
    all.push(("cores that agree".into(), Box::new(|| cores([0; 3], false))));
    all.push(("cores ahead and behind by a millisecond and more".into(), Box::new(|| cores([2_688_000, -8_064_000, 268_800_000], true))));
    for counter in ["goes on", "stands still", "begins again"] {
        all.push((format!("asleep for 100 s; the counter {counter}"), Box::new(move || sleeping(100, counter))));
    }
    all.push(("asleep for a moment; the counter begins again".into(), Box::new(|| sleeping(0, "begins again"))));
    for (what, fast) in [("fast", 100i64), ("slow", -100), ("fast or slow", 0)] {
        all.push((format!("a clock chip {} millionths {what}", fast.abs()), Box::new(move || drifting(fast))));
    }
    all
}

fn main() {
    let arguments: Vec<u64> = std::env::args().skip(1).filter_map(|word| word.parse().ok()).collect();
    if let [case, seed] = arguments[..] {
        computer::seed(seed);
        println!("{}", cases()[case as usize].1());
        return;
    }
    // Each by itself, some with other luck; a few at a time.
    let program = std::env::current_exe().unwrap();
    let jobs: Vec<(usize, u64)> = (0..cases().len()).flat_map(|case| (1..=5).map(move |seed| (case, seed))).collect();
    let (next, failed) = (AtomicU64::new(0), AtomicU64::new(0));
    std::thread::scope(|scope| {
        for _ in 0..3 {
            scope.spawn(|| {
                while let Some(&(case, seed)) = jobs.get(next.fetch_add(1, SeqCst) as usize) {
                    let run = std::process::Command::new(&program).args([case.to_string(), seed.to_string()]).output().unwrap();
                    let name = &cases()[case].0;
                    if !run.status.success() {
                        failed.fetch_add(1, SeqCst);
                        println!("FAILED {name}, {seed}: {}", String::from_utf8_lossy(&run.stderr).trim());
                    } else if seed == 1 {
                        println!("ok     {name}: {}", String::from_utf8_lossy(&run.stdout).trim());
                    }
                }
            });
        }
    });
    let failed = failed.into_inner();
    println!("{} runs of {} cases: {}", jobs.len(), cases().len(), if failed == 0 { "PASS".into() } else { format!("{failed} FAILED") });
    std::process::exit((failed > 0) as i32);
}
