//! PS/2 mouse driver. The mouse sends three-byte packets: buttons and
//! signs, then how far it moved left-right and up-down. Mice with a wheel
//! add a fourth byte for it, once told to (the "IntelliMouse" knock).

use core::sync::atomic::{AtomicU8, AtomicU64, AtomicUsize, Ordering::*};

use crate::keyboard::{self, COMMAND_PORT};

const ENABLE_MOUSE_PORT: u8 = 0xA8;
const READ_CONFIG: u8 = 0x20;
const WRITE_CONFIG: u8 = 0x60;
/// The next data byte goes to the mouse instead of the keyboard.
const TO_MOUSE: u8 = 0xD4;
const CONFIG_MOUSE_IRQ: u8 = 1 << 1;
const CONFIG_MOUSE_CLOCK_OFF: u8 = 1 << 5;
const SET_DEFAULTS: u8 = 0xF6;
const ENABLE_REPORTING: u8 = 0xF4;
const SET_SAMPLE_RATE: u8 = 0xF3;
const GET_ID: u8 = 0xF2;
const ACKNOWLEDGED: u8 = 0xFA;
/// Setting these sample rates in a row asks a wheel mouse to report its wheel.
const WHEEL_KNOCK: [u8; 3] = [200, 100, 80];
const WHEEL_MOUSE_ID: u8 = 3;

// Bits of a packet's first byte.
const ALWAYS_SET: u8 = 1 << 3;
const X_NEGATIVE: u8 = 1 << 4;
const Y_NEGATIVE: u8 = 1 << 5;
const OVERFLOW: u8 = 0b1100_0000;
pub const LEFT_BUTTON: u8 = 1 << 0;
pub const RIGHT_BUTTON: u8 = 1 << 1;
pub const MIDDLE_BUTTON: u8 = 1 << 2;

/// A movement or button change.
#[derive(Clone, Copy)]
pub struct Event {
    pub dx: i32,
    /// Positive is down, as on the screen.
    pub dy: i32,
    /// Wheel clicks; positive is towards the user (scrolling down).
    pub wheel: i32,
    pub buttons: u8,
}

// The packet being received.
static PACKET: [AtomicU8; 4] = [const { AtomicU8::new(0) }; 4];
static RECEIVED: AtomicUsize = AtomicUsize::new(0);
/// 3 bytes, or 4 for a mouse that reports its wheel.
static PACKET_SIZE: AtomicUsize = AtomicUsize::new(3);

// Events waiting for the desktop: written by the interrupt handler, read by
// the desktop thread. Each is dx, dy and buttons packed into a u64.
const QUEUE_SIZE: usize = 128;
static QUEUE: [AtomicU64; QUEUE_SIZE] = [const { AtomicU64::new(0) }; QUEUE_SIZE];
static QUEUE_HEAD: AtomicUsize = AtomicUsize::new(0);
static QUEUE_TAIL: AtomicUsize = AtomicUsize::new(0);

/// Turns on the mouse. Call with interrupts off, after `keyboard::init`.
/// Returns false if there's no PS/2 mouse.
pub fn init() -> bool {
    setup().is_some()
}

fn setup() -> Option<()> {
    keyboard::send(COMMAND_PORT, ENABLE_MOUSE_PORT)?;
    keyboard::send(COMMAND_PORT, READ_CONFIG)?;
    let config = keyboard::receive()?;
    keyboard::send(COMMAND_PORT, WRITE_CONFIG)?;
    keyboard::send_data((config | CONFIG_MOUSE_IRQ) & !CONFIG_MOUSE_CLOCK_OFF)?;
    tell_mouse(SET_DEFAULTS)?;
    for rate in WHEEL_KNOCK {
        tell_mouse(SET_SAMPLE_RATE)?;
        tell_mouse(rate)?;
    }
    tell_mouse(GET_ID)?;
    if keyboard::receive()? == WHEEL_MOUSE_ID {
        PACKET_SIZE.store(4, Relaxed);
    }
    tell_mouse(ENABLE_REPORTING)
}

/// Sends the mouse one byte and checks it was acknowledged.
fn tell_mouse(byte: u8) -> Option<()> {
    keyboard::send(COMMAND_PORT, TO_MOUSE)?;
    keyboard::send_data(byte)?;
    (keyboard::receive()? == ACKNOWLEDGED).then_some(())
}

/// Whether the mouse reports its wheel.
pub fn has_wheel() -> bool {
    PACKET_SIZE.load(Relaxed) == 4
}

/// Called by the PS/2 interrupt handler for each byte from the mouse.
pub fn handle_byte(byte: u8) {
    let index = RECEIVED.load(Relaxed);
    // The first byte always has bit 3 set; anything else means we lost
    // track of where packets start, so wait for one that does.
    if index == 0 && byte & ALWAYS_SET == 0 {
        return;
    }
    PACKET[index].store(byte, Relaxed);
    if index + 1 < PACKET_SIZE.load(Relaxed) {
        RECEIVED.store(index + 1, Relaxed);
        return;
    }
    RECEIVED.store(0, Relaxed);

    let flags = PACKET[0].load(Relaxed);
    if flags & OVERFLOW != 0 {
        return;
    }
    let signed = |value: u8, negative: bool| value as i32 - if negative { 256 } else { 0 };
    let dx = signed(PACKET[1].load(Relaxed), flags & X_NEGATIVE != 0);
    let dy = signed(PACKET[2].load(Relaxed), flags & Y_NEGATIVE != 0);
    // The wheel is a 4-bit signed number in the fourth byte: notches.
    let wheel = if has_wheel() { ((PACKET[3].load(Relaxed) << 4) as i8 >> 4) as i32 } else { 0 };
    push(Event { dx, dy: -dy, wheel: wheel * NOTCH_ROWS, buttons: flags & 0b111 });
}

/// Held while queuing an event: the PS/2 interrupt handler and the USB
/// mouse driver both add to the queue.
static PUSHING: crate::sync::Mutex<()> = crate::sync::Mutex::new(());

/// Rows a mouse wheel's notch scrolls. Scrolling is counted in rows, so a
/// touchpad can scroll a row at a time while a wheel moves three.
pub const NOTCH_ROWS: i32 = 3;

/// A movement from another mouse (USB). `dy` is positive downward; `wheel`
/// positive scrolls down.
pub fn inject(dx: i32, dy: i32, wheel: i32, buttons: u8) {
    crate::cpu::without_interrupts(|| push(Event { dx, dy, wheel, buttons }));
}

fn push(event: Event) {
    let _pushing = PUSHING.lock();
    let head = QUEUE_HEAD.load(Relaxed);
    let next = (head + 1) % QUEUE_SIZE;
    if next == QUEUE_TAIL.load(Acquire) {
        return; // full: drop it
    }
    let packed = (event.dx as i16 as u16 as u64)
        | (event.dy as i16 as u16 as u64) << 16
        | (event.buttons as u64) << 32
        | (event.wheel.clamp(-127, 127) as i8 as u8 as u64) << 40;
    QUEUE[head].store(packed, Relaxed);
    QUEUE_HEAD.store(next, Release);
    crate::gui::desktop::stir();
}

/// The next mouse event, if there is one.
pub fn next_event() -> Option<Event> {
    let tail = QUEUE_TAIL.load(Relaxed);
    if tail == QUEUE_HEAD.load(Acquire) {
        return None;
    }
    let packed = QUEUE[tail].load(Relaxed);
    QUEUE_TAIL.store((tail + 1) % QUEUE_SIZE, Release);
    Some(Event {
        dx: packed as u16 as i16 as i32,
        dy: (packed >> 16) as u16 as i16 as i32,
        buttons: (packed >> 32) as u8,
        wheel: (packed >> 40) as u8 as i8 as i32,
    })
}
