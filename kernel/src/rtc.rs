//! The real-time clock: the battery-powered clock chip (CMOS RTC) that
//! keeps the date and time while the computer is off.

use core::sync::atomic::{AtomicU64, Ordering::Relaxed};

use crate::cpu::{inb, outb};
use crate::interrupts;
use crate::sync::Mutex;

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

/// The current date and time, as the clock keeps it (QEMU sets it to the
/// host's local time).
pub fn now() -> DateTime {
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

/// How often the time by Genesis's timer is compared with the clock's:
/// once a second (in a virtual machine on a busy computer the timer can
/// fall far behind in ten).
const COMPARE_EVERY: u64 = interrupts::TIMER_HZ;

/// Milliseconds since 1970 (taking the clock's date and time as UTC). The
/// clock chip counts whole seconds and takes a while to read, so it's read
/// once, and Genesis's timer counts on from there: the time never steps
/// back (its seconds with the timer's milliseconds did, once a second, as
/// the two don't change together). Now and then they're compared, and if
/// they're far apart (the computer slept, or someone set the clock), the
/// clock's right.
pub fn milliseconds() -> u64 {
    /// What to add to the timer's milliseconds, and when that was last
    /// compared with the clock (in ticks; 0: never).
    static ADD: AtomicU64 = AtomicU64::new(0);
    static COMPARED: AtomicU64 = AtomicU64::new(0);
    let timer = || interrupts::ticks() * 1000 / interrupts::TIMER_HZ;
    let compared = COMPARED.load(Relaxed);
    let ticks = interrupts::ticks().max(1);
    if (compared == 0 || ticks >= compared + COMPARE_EVERY) && COMPARED.compare_exchange(compared, ticks, Relaxed, Relaxed).is_ok() {
        let clock = now().seconds() * 1000;
        let ours = ADD.load(Relaxed) + timer();
        // (The clock may be up to a second on from the second it says.)
        if ours < clock || ours > clock + 2000 {
            ADD.store(clock.saturating_sub(timer()), Relaxed);
        }
    }
    // (Another thread is reading the clock for the first time just now.)
    while ADD.load(Relaxed) == 0 {
        core::hint::spin_loop();
    }
    ADD.load(Relaxed) + timer()
}
