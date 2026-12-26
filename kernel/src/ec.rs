//! The embedded controller: the small computer on a laptop's board that
//! looks after the battery, the charger, the lid, the fans and the Fn keys.
//! The firmware's AML reads and writes its 256 bytes (through Genesis, see
//! `laptop`), and when something happens, a key pressed or the charger
//! plugged in, it raises a flag; asked, it says what with a number that
//! names the AML method to run (`_Q11` for 0x11).
//!
//! It's spoken to through two I/O ports (0x62 and 0x66 on nearly every PC;
//! the tables say), one byte at a time, waiting for it between each.

use core::sync::atomic::{AtomicU32, Ordering::Relaxed};

use crate::cpu;
use crate::sync::Mutex;

const OUTPUT_FULL: u8 = 1 << 0;
const INPUT_FULL: u8 = 1 << 1;
/// It has an event to tell.
const EVENT: u8 = 1 << 5;

const READ: u8 = 0x80;
const WRITE: u8 = 0x81;
const QUERY: u8 = 0x84;

/// About how many microseconds to wait for each step before giving up.
const PATIENCE_US: u32 = 20_000;

/// The data port (low half) and command port (high half); 0 until found.
static PORTS: AtomicU32 = AtomicU32::new(0);
/// One conversation at a time.
static TALKING: Mutex<()> = Mutex::new(());

/// Uses the controller at these ports.
pub fn start(data: u16, command: u16) {
    PORTS.store((command as u32) << 16 | data as u32, Relaxed);
}

fn ports() -> Option<(u16, u16)> {
    let ports = PORTS.load(Relaxed);
    (ports != 0).then_some((ports as u16, (ports >> 16) as u16))
}

fn status(command: u16) -> u8 {
    unsafe { cpu::inb(command) }
}

/// Waits until the status says `ready`.
fn wait(command: u16, ready: impl Fn(u8) -> bool) -> Option<()> {
    for _ in 0..PATIENCE_US {
        if ready(status(command)) {
            return Some(());
        }
        cpu::io_wait();
    }
    None
}

fn send_command(data: u16, command: u16, byte: u8) -> Option<()> {
    // A byte left unread from before would be taken for the answer.
    if status(command) & OUTPUT_FULL != 0 {
        unsafe { cpu::inb(data) };
    }
    wait(command, |s| s & INPUT_FULL == 0)?;
    unsafe { cpu::outb(command, byte) };
    wait(command, |s| s & INPUT_FULL == 0)
}

fn send_data(data: u16, command: u16, byte: u8) -> Option<()> {
    unsafe { cpu::outb(data, byte) };
    wait(command, |s| s & INPUT_FULL == 0)
}

fn receive(data: u16, command: u16) -> Option<u8> {
    wait(command, |s| s & OUTPUT_FULL != 0)?;
    Some(unsafe { cpu::inb(data) })
}

/// Reads byte `address` of its space.
pub fn read(address: u8) -> Option<u8> {
    let (data, command) = ports()?;
    let _talking = TALKING.lock();
    send_command(data, command, READ)?;
    send_data(data, command, address)?;
    receive(data, command)
}

pub fn write(address: u8, value: u8) -> Option<()> {
    let (data, command) = ports()?;
    let _talking = TALKING.lock();
    send_command(data, command, WRITE)?;
    send_data(data, command, address)?;
    send_data(data, command, value)
}

/// Whether it has an event waiting.
pub fn has_event() -> bool {
    ports().is_some_and(|(_, command)| status(command) & EVENT != 0)
}

/// Asks what the waiting event is: the number of the `_Qxx` method to run
/// (0 if there was none after all).
pub fn query() -> Option<u8> {
    let (data, command) = ports()?;
    let _talking = TALKING.lock();
    send_command(data, command, QUERY)?;
    receive(data, command)
}
