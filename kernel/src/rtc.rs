//! The date and time. The battery-powered clock chip (CMOS RTC) keeps them
//! while the computer is off; it's read when Genesis starts, and its own
//! time (see `time`) counts on from there. Now and then they're compared.

use core::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};

use crate::cpu::{inb, outb};
use crate::sync::Mutex;
use crate::time::{self, Line, SAME, SECOND};

const SELECT: u16 = 0x70;
const DATA: u16 = 0x71;
const SECONDS: u8 = 0x00;
const MINUTES: u8 = 0x02;
const HOURS: u8 = 0x04;
const DAY: u8 = 0x07;
const MONTH: u8 = 0x08;
const YEAR: u8 = 0x09;
const STATUS_A: u8 = 0x0A;
const STATUS_B: u8 = 0x0B;
const UPDATING: u8 = 1 << 7;
const BINARY: u8 = 1 << 2;
const HOURS_24: u8 = 1 << 1;
const PM: u8 = 1 << 7;

#[derive(Clone, Copy, PartialEq, Eq)]
pub struct DateTime {
    pub year: u16,
    pub month: u8,
    pub day: u8,
    pub hour: u8,
    pub minute: u8,
    pub second: u8,
}

impl DateTime {
    /// Seconds since 1970-01-01 00:00 (taking this date and time as UTC).
    pub fn seconds(&self) -> u64 {
        // Days from 1970 to the date, counting years from March so the
        // leap day comes last.
        let (month, day) = (self.month.clamp(1, 12) as i64, self.day.max(1) as i64);
        let year = self.year as i64 - (month <= 2) as i64;
        let era = year.div_euclid(400);
        let year_of_era = year - era * 400;
        let day_of_year = (153 * ((month + 9) % 12) + 2) / 5 + day - 1;
        let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
        let days = era * 146_097 + day_of_era - 719_468;
        (days * 86_400 + self.hour as i64 * 3600 + self.minute as i64 * 60 + self.second as i64).max(0) as u64
    }

    /// The date and time that many seconds after 1970-01-01 00:00.
    pub fn at(seconds: u64) -> DateTime {
        let (days, second) = (seconds / 86_400 + 719_468, seconds % 86_400);
        let (era, day_of_era) = (days / 146_097, days % 146_097);
        let year_of_era = (day_of_era - day_of_era / 1460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
        let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
        let month = (5 * day_of_year + 2) / 153; // from March
        DateTime {
            year: (era * 400 + year_of_era + (month >= 10) as u64) as u16,
            month: (if month < 10 { month + 3 } else { month - 9 }) as u8,
            day: (day_of_year - (153 * month + 2) / 5 + 1) as u8,
            hour: (second / 3600) as u8,
            minute: (second / 60 % 60) as u8,
            second: (second % 60) as u8,
        }
    }
}

/// The select and data ports are one shared pair.
static LOCK: Mutex<()> = Mutex::new(());

fn read(register: u8) -> u8 {
    unsafe {
        outb(SELECT, register);
        inb(DATA)
    }
}

fn read_raw() -> [u8; 6] {
    while read(STATUS_A) & UPDATING != 0 {
        core::hint::spin_loop();
    }
    [SECONDS, MINUTES, HOURS, DAY, MONTH, YEAR].map(read)
}

/// The date and time the clock chip says (QEMU sets it to the host's local
/// time): whole seconds, and it takes a while to read (in a virtual machine,
/// a millisecond or two).
pub fn read_clock() -> DateTime {
    let _lock = LOCK.lock();
    // Read until two reads agree, in case the clock ticked in between.
    let mut raw = read_raw();
    loop {
        let again = read_raw();
        if again == raw {
            break;
        }
        raw = again;
    }
    let status = read(STATUS_B);
    let decode = |value: u8| if status & BINARY != 0 { value } else { (value >> 4) * 10 + (value & 0xF) };
    let [second, minute, hours, day, month, year] = raw;
    let mut hour = decode(hours & !PM);
    if status & HOURS_24 == 0 {
        hour %= 12;
        if hours & PM != 0 {
            hour += 12;
        }
    }
    DateTime {
        year: 2000 + decode(year) as u16,
        month: decode(month),
        day: decode(day),
        hour,
        minute: decode(minute),
        second: decode(second),
    }
}

/// The time now in nanoseconds since 1970, by `time`'s since startup.
static CLOCK: Line = Line::new();
/// Whether `CLOCK` goes slower just now, being ahead of the clock chip.
static SLOWED: AtomicBool = AtomicBool::new(false);
/// When it's next compared with the clock chip (by `time::nanoseconds`), by
/// one thread at a time.
static COMPARE_AT: AtomicU64 = AtomicU64::new(u64::MAX);
static COMPARING: Mutex<()> = Mutex::new(());

/// How often they're compared, in nanoseconds: where time is counted by the
/// first core's timer it can fall far behind in no time.
const COMPARE_EVERY: u64 = 10 * SECOND;
const COMPARE_OFTEN: u64 = SECOND;
/// How far ahead of the clock chip the time may be and still wait for it,
/// going slower, by one part in `SLOWER`: further, someone set the clock.
const WAITED_FOR: u64 = 60 * SECOND;
const SLOWER: u64 = 64;

/// Reads the clock chip for the first time.
pub fn start() {
    let clock = read_clock().seconds() * SECOND;
    CLOCK.set(SAME, time::nanoseconds, |_, _| clock);
    COMPARE_AT.store(0, Relaxed);
}

/// The next time asked for is compared with the clock chip first (the
/// computer slept).
pub fn compare_now() {
    COMPARE_AT.store(0, Relaxed);
}

/// The current date and time.
pub fn now() -> DateTime {
    match nanoseconds() {
        0 => read_clock(), // before `start`
        now => DateTime::at(now / SECOND),
    }
}

/// Milliseconds since 1970 (taking the clock's date and time as UTC).
pub fn milliseconds() -> u64 {
    nanoseconds() / time::MILLISECOND
}

/// Nanoseconds since 1970. It doesn't step back, but for someone setting
/// the clock chip: if it gets ahead of that, it goes a little slower until
/// it isn't.
pub fn nanoseconds() -> u64 {
    if time::nanoseconds() >= COMPARE_AT.load(Relaxed)
        && let Some(_one) = COMPARING.try_lock()
    {
        compare();
    }
    CLOCK.now(time::nanoseconds)
}

/// Compares the time with the clock chip's, which counts whole seconds: it's
/// right if the chip's is the second it's in.
fn compare() {
    let before = CLOCK.now(time::nanoseconds);
    let clock = read_clock().seconds() * SECOND;
    let after = CLOCK.now(time::nanoseconds);
    // (The chip takes some milliseconds to change its second.)
    let ahead = before.saturating_sub(clock + SECOND + 10 * time::MILLISECOND);
    let slowed = SLOWED.load(Relaxed);
    if after < clock {
        // The computer slept, or its counter is a little slow.
        CLOCK.set(SAME, time::nanoseconds, |_, now| now.max(clock));
    } else if ahead > WAITED_FOR {
        CLOCK.set(SAME, time::nanoseconds, |_, _| clock);
    } else if (ahead > 0) != slowed {
        CLOCK.set(if slowed { SAME } else { SAME - SAME / SLOWER }, time::nanoseconds, |_, now| now);
    }
    SLOWED.store(after >= clock && (1..=WAITED_FOR).contains(&ahead), Relaxed);
    let every = if time::is_steady() { COMPARE_EVERY } else { COMPARE_OFTEN };
    COMPARE_AT.store(time::nanoseconds() + every, Relaxed);
}
