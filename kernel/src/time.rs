//! The time since Genesis started, which everything goes by: sleeps and
//! time-outs, the screen's frames, Linux's clocks, the wall clock (`rtc`).
//!
//! It's the processor's cycle counter (its TSC) that counts it. On today's
//! processors that runs at one steady rate whatever a core does (they say
//! so: it's "invariant"), and it's read where the time is asked for: so no
//! time is lost when a core is too busy to take its timer's interrupts, or
//! a virtual machine isn't given the processor to take them with. Counting
//! those interrupts, as Genesis did, ran 2 to 16 times slow in QEMU on a
//! busy computer. Where the counter isn't steady, they're still counted.
//!
//! How fast it counts, the processor says, or the virtual machine; else
//! it's measured against a timer whose speed is known: roughly when
//! starting, and again after some seconds, which is far closer.
//!
//! The time never goes back, on any core: each core's counter is compared
//! with the others' when it starts, and if they differ, that's made up for,
//! and no time given out is earlier than the last one (see `Meeting`).

use core::sync::atomic::{AtomicBool, AtomicI64, AtomicU32, AtomicU64, Ordering::*, fence};

use crate::cpu::{self, inb, inl, outb};
use crate::{acpi, interrupts, rtc, smp};

pub const SECOND: u64 = 1_000_000_000;
pub const MILLISECOND: u64 = 1_000_000;
/// Nanoseconds a tick (see `interrupts::ticks`).
const TICK: u64 = SECOND / interrupts::TIMER_HZ;

/// One count told by another that goes steadily: at `from` of the other it
/// was `to`, and it goes up by `each` / 2^32 for one of the other's. It's
/// read without waiting, by any core, while it may be set anew.
pub struct Line {
    /// Odd while it's being set.
    version: AtomicU32,
    from: AtomicU64,
    to: AtomicU64,
    each: AtomicU64,
}

/// `Line::each` for a count that goes as fast as the other.
pub const SAME: u64 = 1 << 32;

impl Line {
    pub const fn new() -> Line {
        Line { version: AtomicU32::new(0), from: AtomicU64::new(0), to: AtomicU64::new(0), each: AtomicU64::new(SAME) }
    }

    /// The count now, as `other` is now. (If it's set anew meanwhile, it's
    /// worked out again: so of two counts, the one read later is never
    /// less, as long as it's set to go on from where it was.)
    pub fn now(&self, other: impl Fn() -> u64) -> u64 {
        loop {
            let version = self.version.load(Acquire);
            let (from, to, each) = (self.from.load(Relaxed), self.to.load(Relaxed), self.each.load(Relaxed));
            let past = other().saturating_sub(from);
            fence(Acquire);
            if version & 1 == 0 && self.version.load(Relaxed) == version {
                return to + (past as u128 * each as u128 >> 32) as u64;
            }
            core::hint::spin_loop();
        }
    }

    /// From now on it goes by `each`, from what `f` makes of the other's
    /// count and its own. Only one core may set it at a time.
    pub fn set(&self, each: u64, other: impl Fn() -> u64, f: impl FnOnce(u64, u64) -> u64) {
        // (An interrupt on this core that asked for the time meanwhile
        // would wait for it forever.)
        cpu::without_interrupts(|| {
            let (from, to, was) = (self.from.load(Relaxed), self.to.load(Relaxed), self.each.load(Relaxed));
            self.version.fetch_add(1, SeqCst);
            fence(SeqCst);
            let at = other();
            let count = to + (at.saturating_sub(from) as u128 * was as u128 >> 32) as u64;
            self.from.store(at, Relaxed);
            self.to.store(f(at, count), Relaxed);
            self.each.store(each, Relaxed);
            self.version.fetch_add(1, Release);
        });
    }
}

/// The time since startup, in nanoseconds, by the cycle counter.
static TIME: Line = Line::new();
/// Whether the cycle counter counts the time (else the first core's timer
/// interrupts do), and how fast it counts, a second.
static STEADY: AtomicBool = AtomicBool::new(false);
static RATE: AtomicU64 = AtomicU64::new(0);

/// The cores' counters differ: no time is given out that's earlier than the
/// last, `LAST`.
static DIFFER: AtomicBool = AtomicBool::new(false);
static LAST: AtomicU64 = AtomicU64::new(0);

/// How long the computer slept without the cycle counter counting (see
/// `woke`).
static SLEPT: AtomicU64 = AtomicU64::new(0);

/// Nanoseconds since Genesis started (all its threads stop when the
/// computer sleeps so deeply that this does: see `with_sleep`).
pub fn nanoseconds() -> u64 {
    if !STEADY.load(Relaxed) {
        return interrupts::interrupts_counted() * TICK;
    }
    if !DIFFER.load(Relaxed) {
        return TIME.now(cpu::cycles_now);
    }
    cpu::without_interrupts(|| {
        let now = TIME.now(cycles_together);
        now.max(LAST.fetch_max(now, SeqCst))
    })
}

/// The same, with the time the computer slept (Linux's CLOCK_BOOTTIME).
pub fn with_sleep() -> u64 {
    nanoseconds() + SLEPT.load(Relaxed)
}

/// The first tick (see `interrupts::ticks`) by which `nanoseconds` more
/// have passed: waiting until then is never shorter than asked. (0: now.)
pub fn tick_after(wait: u64) -> u64 {
    if wait == 0 { interrupts::ticks() } else { tick_at(nanoseconds().saturating_add(wait)) }
}

/// The first tick at which the time is `at` or later.
pub fn tick_at(at: u64) -> u64 {
    at.div_ceil(TICK)
}

/// How long it is until tick `at`, in nanoseconds.
pub fn until_tick(at: u64) -> u64 {
    at.saturating_mul(TICK).saturating_sub(nanoseconds())
}

/// Whether the cycle counter counts the time.
pub fn is_steady() -> bool {
    STEADY.load(Relaxed)
}

/// How many times a second the cycle counter counts, if it's known.
pub fn rate() -> Option<u64> {
    Some(RATE.load(Relaxed)).filter(|&rate| rate > 0)
}

/// This core's cycle counter, as the first core's counts.
fn cycles_together() -> u64 {
    let ahead = if smp::ready() { smp::current().cycles_ahead.load(Relaxed) } else { 0 };
    cpu::cycles_now().wrapping_add_signed(-ahead)
}

// How fast the cycle counter counts.

/// How the cycle counter's rate is known, for the boot log.
pub enum Rate {
    /// Someone says.
    Said(&'static str),
    /// It was measured against this, and will be again (`measure_again`).
    Measured(&'static str),
}

/// Starts counting the time by the cycle counter, if it's steady and its
/// rate can be found: how that's known, or why it's not to be used. Called
/// once, when the ACPI tables are known, with interrupts off.
pub fn init() -> Result<Rate, &'static str> {
    let said = said_rate();
    if !is_invariant() && !matches!(said, Some((_, HYPERVISOR))) {
        return Err("the processor doesn't say its cycle counter is steady");
    }
    let measured = Reference::find().and_then(|reference| {
        let (from, counted, _) = together(&reference, &cpu::cycles_now)?;
        Some((measure(&reference, &cpu::cycles_now, 3)?, reference.name(), (from, counted)))
    });
    let (rate, how) = match (said, measured) {
        // (Nearly: it was measured in a hurry.)
        (Some((rate, by)), Some((measured, ..))) if rate.abs_diff(measured) <= rate / 50 => (rate, Rate::Said(by)),
        (_, Some((rate, name, first))) => {
            FIRST.call_once(|| first);
            (rate, Rate::Measured(name))
        }
        (Some((rate, by)), None) => (rate, Rate::Said(by)),
        (None, None) => return Err("there's nothing to measure its cycle counter by"),
    };
    set_rate(rate);
    STEADY.store(true, SeqCst);
    Ok(how)
}

fn set_rate(rate: u64) {
    RATE.store(rate, Relaxed);
    TIME.set(((SECOND as u128) << 32).div_euclid(rate as u128) as u64, cpu::cycles_now, |_, time| time);
}

/// Whether the processor says its cycle counter always counts at one rate.
fn is_invariant() -> bool {
    const POWER: u32 = 0x8000_0007;
    cpu::cpuid(0x8000_0000).0 >= POWER && cpu::cpuid(POWER).3 & (1 << 8) != 0
}

const HYPERVISOR: &str = "the virtual machine";

/// The rate the processor says its counter has: its crystal's times a ratio
/// (CPUID leaf 0x15; on the i7-12650H, 38.4 MHz x 140 / 2 = 2688 MHz). Or
/// the one a virtual machine says, in the leaf VMware made for that and
/// QEMU has too with Linux's hypervisor: a counter it says that of is
/// steady. (With Windows' hypervisor QEMU says neither: it's measured.)
fn said_rate() -> Option<(u64, &'static str)> {
    const VIRTUAL: u32 = 0x4000_0000;
    const SPEEDS: u32 = VIRTUAL + 0x10;
    if cpu::cpuid(0).0 >= 0x15 {
        let (denominator, numerator, crystal, _) = cpu::cpuid(0x15);
        if denominator > 0 && numerator > 0 && crystal > 0 {
            return Some((crystal as u64 * numerator as u64 / denominator as u64, "the processor"));
        }
    }
    let is_virtual = cpu::cpuid(1).2 & (1 << 31) != 0;
    if is_virtual && (SPEEDS..VIRTUAL + 0x1000).contains(&cpu::cpuid(VIRTUAL).0) {
        let kilohertz = cpu::cpuid(SPEEDS).0 as u64;
        if (100_000..20_000_000).contains(&kilohertz) {
            return Some((kilohertz * 1000, HYPERVISOR));
        }
    }
    None
}

/// A timer whose speed is known, to measure others by.
enum Reference {
    /// The ACPI power-management timer, at an I/O port.
    PowerManagement { port: u16, mask: u64 },
    Hpet { base: u64, rate: u64, mask: u64 },
    /// The cycle counter itself, once it counts the time.
    Cycles { rate: u64 },
}

/// The reference and the cycle counter when the time began, if the counter's
/// rate was measured.
static FIRST: spin::Once<(u64, u64)> = spin::Once::new();

impl Reference {
    fn find() -> Option<Reference> {
        if let Some((port, mask)) = acpi::pm_timer() {
            return Some(Reference::PowerManagement { port, mask: mask as u64 });
        }
        let base = crate::memory::map_device_memory(acpi::hpet()?, 0x400)?;
        let capabilities = unsafe { (base as *const u64).read_volatile() };
        let femtoseconds = capabilities >> 32;
        if femtoseconds == 0 || femtoseconds > 100_000_000 {
            return None;
        }
        // (Its counter may not have been started.)
        let config = (base + 0x10) as *mut u64;
        unsafe { config.write_volatile(config.read_volatile() | 1) };
        let mask = if capabilities & (1 << 13) != 0 { u64::MAX } else { u32::MAX as u64 };
        Some(Reference::Hpet { base, rate: 1_000_000_000_000_000 / femtoseconds, mask })
    }

    fn name(&self) -> &'static str {
        match self {
            Reference::PowerManagement { .. } => "the power-management timer",
            Reference::Hpet { .. } => "the HPET",
            Reference::Cycles { .. } => "the cycle counter",
        }
    }

    fn read(&self) -> u64 {
        match *self {
            Reference::PowerManagement { port, mask } => unsafe { inl(port) as u64 & mask },
            Reference::Hpet { base, mask, .. } => unsafe { ((base + 0xF0) as *const u64).read_volatile() & mask },
            Reference::Cycles { .. } => cpu::cycles_now(),
        }
    }

    /// How many times a second it counts, and the most it counts to.
    fn rate(&self) -> u64 {
        match *self {
            Reference::PowerManagement { .. } => 3_579_545,
            Reference::Hpet { rate, .. } | Reference::Cycles { rate } => rate,
        }
    }

    fn mask(&self) -> u64 {
        match *self {
            Reference::PowerManagement { mask, .. } | Reference::Hpet { mask, .. } => mask,
            Reference::Cycles { .. } => u64::MAX,
        }
    }
}

/// What `reference` and `count` are at one moment, as near as can be, and
/// how near that is: the reference is read before and after, and the closest
/// of some tries is taken, so a hold-up between the two (a virtual machine
/// that isn't running just then, say) doesn't come between them. None if
/// they're never within a two-hundredth of a second. (Usually it's some
/// millionths. But a virtual machine's timers take long to read, and a
/// laptop on its battery may be ten times slower than plugged in.)
fn together(reference: &Reference, count: &dyn Fn() -> u64) -> Option<(u64, u64, u64)> {
    let mut closest = (reference.rate() / 200, None);
    for _ in 0..20 {
        let before = reference.read();
        let counted = count();
        let apart = reference.read().wrapping_sub(before) & reference.mask();
        if apart < closest.0 {
            closest = (apart, Some((before.wrapping_add(apart / 2) & reference.mask(), counted, apart)));
        }
        if apart <= reference.rate() / 500_000 {
            break;
        }
    }
    closest.1
}

/// How many times a second `count` counts, measured `times` times against
/// `reference`: the middle result. Both are read at the start and the end,
/// so it doesn't matter how long it took. That's a fiftieth of a second
/// each, or longer where the two can't be read close together: until that
/// makes less than a hundredth of a difference.
fn measure(reference: &Reference, count: &dyn Fn() -> u64, times: usize) -> Option<u64> {
    let once = || {
        let (from, counted, from_apart) = together(reference, count)?;
        // (Many tries, in case the reference doesn't count at all.)
        (0..100_000_000).find_map(|_| {
            let passed = |to: u64| to.wrapping_sub(from) & reference.mask();
            if passed(reference.read()) < reference.rate() / 50 {
                return None;
            }
            let (to, count, to_apart) = together(reference, count)?;
            let close = passed(to) >= (from_apart + to_apart) * 50;
            close.then(|| (count.wrapping_sub(counted) as u128 * reference.rate() as u128 / passed(to) as u128) as u64)
        })
    };
    let mut results = [0; 3];
    let mut found = 0;
    for _ in 0..times.min(results.len()) {
        if let Some(result) = once().filter(|&result| result > 0) {
            results[found] = result;
            found += 1;
        }
    }
    results[..found].sort_unstable();
    results[..found].get(found / 2).copied()
}

/// How many times a second `count` counts, by the best that's there to
/// measure it by: the cycle counter if that counts the time, else a timer
/// of known speed, else the PC's oldest, the PIT.
pub fn rate_of(count: &dyn Fn() -> u64) -> Option<u64> {
    let reference = match rate() {
        Some(rate) if is_steady() => Some(Reference::Cycles { rate }),
        _ => Reference::find(),
    };
    match reference {
        Some(reference) => measure(&reference, count, 3),
        // (Being held up only ever makes it too high.)
        None => (0..3).filter_map(|_| measure_with_pit(count)).min(),
    }
}

/// How many times a second `count` counts, from how far it gets while the
/// PIT counts down a hundredth of a second.
fn measure_with_pit(count: &dyn Fn() -> u64) -> Option<u64> {
    const PIT_FREQUENCY: u64 = 1_193_182;
    const TIMES_A_SECOND: u64 = 100;
    const CHANNEL2: u16 = 0x42;
    const COMMAND: u16 = 0x43;
    const GATE_PORT: u16 = 0x61;
    const GATE: u8 = 1 << 0;
    const SPEAKER: u8 = 1 << 1;
    const CHANNEL2_DONE: u8 = 1 << 5;
    let down_from = (PIT_FREQUENCY / TIMES_A_SECOND) as u16;
    unsafe {
        // Channel 2 runs while its gate bit is set; keep the speaker off.
        outb(GATE_PORT, (inb(GATE_PORT) & !SPEAKER) | GATE);
        outb(COMMAND, 0xB0); // channel 2, low byte then high byte, count down once
        outb(CHANNEL2, down_from as u8);
        outb(CHANNEL2, (down_from >> 8) as u8);
        let from = count();
        (0..100_000_000).find(|_| inb(GATE_PORT) & CHANNEL2_DONE != 0)?;
        Some(count().wrapping_sub(from) * TIMES_A_SECOND)
    }
}

/// Measures the cycle counter's rate again, if it was measured when
/// starting: over all the time since, so what being held up between reading
/// one timer and the other does to it is far less. Returns the rate, and how
/// far off it was, in millionths.
pub fn measure_again() -> Option<(u64, i64)> {
    let (from, counted) = *FIRST.get()?;
    let (rough, reference) = (rate().filter(|_| is_steady())?, Reference::find()?);
    let (to, count, _) = together(&reference, &cpu::cycles_now)?;
    let counted = count.wrapping_sub(counted);
    let passed = passed_since(to.wrapping_sub(from) & reference.mask(), reference.mask(), counted, reference.rate(), rough);
    let rate = (counted as u128 * reference.rate() as u128 / passed.max(1) as u128) as u64;
    // (At least a third of a second; and not another counter altogether.)
    if passed < reference.rate() / 3 || rate.abs_diff(rough) > rough / 50 {
        return None;
    }
    set_rate(rate);
    Some((rate, (rate as i64 - rough as i64) * 1_000_000 / rough as i64))
}

/// How far a reference that's `rate` fast has counted, by what it's seen to
/// have (it starts again at 0 past `mask`: the power-management timer does
/// so every 4.7 seconds), while the cycle counter counted `cycles`, at about
/// `rough` a second.
fn passed_since(seen: u64, mask: u64, cycles: u64, rate: u64, rough: u64) -> u64 {
    let about = (cycles as u128 * rate as u128 / rough.max(1) as u128) as u64;
    match mask.checked_add(1) {
        Some(round) => seen + (about.saturating_sub(seen) + round / 2) / round * round,
        None => seen,
    }
}

// The other cores.

/// Where a core that's starting and one that's running compare their cycle
/// counters: the one that runs asks, the other answers with its counter's
/// count, some times over. What it answers was read after the question was
/// asked and before the answer was there: so if the counters agree, it's
/// between the asker's counts then. If it always is, no thread that goes (or
/// tells another) from one core to the other finds the time gone back.
struct Meeting {
    here: AtomicBool,
    asked: AtomicU64,
    answered: AtomicU64,
    count: AtomicU64,
}

static MEETING: Meeting = Meeting { here: AtomicBool::new(false), asked: AtomicU64::new(0), answered: AtomicU64::new(0), count: AtomicU64::new(0) };
const NO_MORE: u64 = u64::MAX;
const QUESTIONS: u64 = 300;

/// A core that has just started answers the one that started it (`meet`),
/// with its interrupts off.
pub fn answer() {
    let Some(rate) = rate().filter(|_| is_steady()) else { return };
    let (started, mut last) = (cpu::cycles_now(), 0);
    MEETING.here.store(true, Release);
    // (No one asks for a second: they've given up on this core.)
    while cpu::cycles_now().wrapping_sub(started) < rate {
        match MEETING.asked.load(Acquire) {
            NO_MORE => break,
            asked if asked != last => {
                MEETING.count.store(cpu::cycles_now(), Relaxed);
                MEETING.answered.store(asked, Release);
                last = asked;
            }
            _ => core::hint::spin_loop(),
        }
    }
}

/// Compares the counter of the core `cpu`, which is starting, with this
/// one's, if it's there (`answer`), and has it go by this one's. Returns
/// whether it was.
pub fn meet(cpu: &smp::Cpu) -> bool {
    if !MEETING.here.swap(false, Acquire) {
        return false;
    }
    let rate = rate().unwrap_or(u64::MAX);
    // How far ahead its counter is, at the least and the most.
    let (mut least, mut most) = (i64::MIN, i64::MAX);
    cpu::without_interrupts(|| {
        let started = cpu::cycles_now();
        for question in 1..=QUESTIONS {
            let before = cycles_together();
            MEETING.asked.store(question, Release);
            // (A twentieth of a second is plenty. But if it hasn't answered
            // once, it may just not be running, in a virtual machine.)
            let patience = if question == 1 { rate / 2 } else { rate / 20 };
            while MEETING.answered.load(Acquire) != question {
                if cpu::cycles_now().wrapping_sub(started) > patience {
                    return;
                }
                core::hint::spin_loop();
            }
            let theirs = MEETING.count.load(Relaxed);
            let after = cycles_together();
            least = least.max(theirs.wrapping_sub(after) as i64);
            most = most.min(theirs.wrapping_sub(before) as i64);
        }
    });
    if least > 0 || most < 0 {
        cpu.cycles_ahead.store(least / 2 + most / 2, SeqCst);
        FURTHEST.fetch_max((least / 2 + most / 2).abs(), Relaxed);
    }
    // (Nor is it known how they compare if it never answered.)
    if least > 0 || most < 0 || least == i64::MIN {
        LAST.fetch_max(nanoseconds(), SeqCst);
        DIFFER.store(true, SeqCst);
    }
    MEETING.asked.store(NO_MORE, Release);
    true
}

/// Another core is about to be started.
pub fn expect() {
    MEETING.here.store(false, Relaxed);
    MEETING.answered.store(0, Relaxed);
    MEETING.asked.store(0, Release);
}

/// The furthest a core's counter was from the first's, in cycles.
static FURTHEST: AtomicI64 = AtomicI64::new(0);

/// How far apart the cores' counters are at the most, in nanoseconds, if
/// they don't agree.
pub fn apart() -> Option<u64> {
    let rate = rate()?;
    DIFFER.load(Relaxed).then(|| (FURTHEST.load(Relaxed) as u128 * SECOND as u128 / rate as u128) as u64)
}

// Sleeping.

/// The time, its counter and the clock's date and time as the computer goes
/// to sleep.
pub struct Asleep {
    time: u64,
    cycles: u64,
    clock: u64,
}

pub fn falling_asleep() -> Asleep {
    Asleep { time: nanoseconds(), cycles: cpu::cycles_now(), clock: rtc::read_clock().seconds() }
}

/// The computer is awake again: if its cycle counter stood still while it
/// slept, or began again, the clock (which has its own battery) says how
/// long it slept. Returns the milliseconds the counter missed.
pub fn woke(from: Asleep) -> u64 {
    if is_steady() && cpu::cycles_now() < from.cycles {
        TIME.set(((SECOND as u128) << 32).div_euclid(rate().unwrap_or(1) as u128) as u64, cpu::cycles_now, |_, _| from.time);
    }
    let slept = rtc::read_clock().seconds().saturating_sub(from.clock) * SECOND;
    let missed = slept.saturating_sub(nanoseconds().saturating_sub(from.time));
    // (The clock counts whole seconds.)
    let missed = if missed >= 2 * SECOND { missed } else { 0 };
    SLEPT.fetch_add(missed, Relaxed);
    rtc::compare_now();
    missed / MILLISECOND
}
