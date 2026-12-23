//! PS/2 keyboard driver, and the PS/2 controller (i8042) it shares with
//! the mouse.
//!
//! The controller raises IRQ 1 for every key press and release and hands us
//! a "scancode" byte. We turn scancodes into characters and queue them
//! until the shell reads them. Bytes from the mouse arrive through the same
//! data port, marked as such in the status register, with IRQ 12.

use core::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, AtomicU64, AtomicUsize, Ordering::*};

use crate::cpu::{self, inb, outb};
use crate::{interrupts, mouse, scheduler};

const DATA_PORT: u16 = 0x60;
const STATUS_PORT: u16 = 0x64;
pub const COMMAND_PORT: u16 = 0x64;

const OUTPUT_FULL: u8 = 1 << 0;
const INPUT_FULL: u8 = 1 << 1;
const FROM_MOUSE: u8 = 1 << 5;

const READ_CONFIG: u8 = 0x20;
const WRITE_CONFIG: u8 = 0x60;
const ENABLE_KEYBOARD_PORT: u8 = 0xAE;
const CONFIG_KEYBOARD_IRQ: u8 = 1 << 0;
const CONFIG_TRANSLATE_TO_SET1: u8 = 1 << 6;

/// Setting the keyboard's lights: the command, then a byte of lights (bit 2
/// Caps Lock); the keyboard answers each with ACK, or asks for it again.
const SET_LIGHTS: u8 = 0xED;
const ACK: u8 = 0xFA;
const RESEND: u8 = 0xFE;
const CAPS_LOCK_LIGHT: u8 = 1 << 2;

pub const BACKSPACE: u8 = 0x08;
// Keys that aren't characters get codes above ASCII.
pub const UP: u8 = 0x80;
pub const DOWN: u8 = 0x81;
pub const LEFT: u8 = 0x82;
pub const RIGHT: u8 = 0x83;
pub const PAGE_UP: u8 = 0x84;
pub const PAGE_DOWN: u8 = 0x85;
pub const HOME: u8 = 0x86;
pub const END: u8 = 0x87;
pub const DELETE: u8 = 0x88;
pub const ALT_TAB: u8 = 0x89;
/// The Windows (or "Super") key, which opens the Genesis menu.
pub const START: u8 = 0x8A;
pub const ESCAPE: u8 = 0x1B;
/// Alt+F4: close the window in front.
pub const ALT_F4: u8 = 0x8B;
/// Windows key + arrow keys: snap the window in front to the left or right
/// half of the screen, maximize it, or restore it.
pub const WIN_LEFT: u8 = 0x8C;
pub const WIN_RIGHT: u8 = 0x8D;
pub const WIN_UP: u8 = 0x8E;
pub const WIN_DOWN: u8 = 0x8F;
/// Windows key + D: show the desktop (and again to bring the windows back).
pub const WIN_D: u8 = 0x90;
/// Windows key + E: open Files.
pub const WIN_E: u8 = 0x91;
/// F2: rename.
pub const F2: u8 = 0x92;
/// Windows key + L: lock the computer.
pub const WIN_L: u8 = 0x93;
/// Windows key + Tab: Task View, every window side by side.
pub const WIN_TAB: u8 = 0x94;
/// Ctrl + Space (or Windows key + S): search.
pub const SEARCH: u8 = 0x95;
/// Windows key + A: Control Center.
pub const WIN_A: u8 = 0x96;
/// Windows key + N: notifications.
pub const WIN_N: u8 = 0x97;
/// Print Screen: a screenshot; with Alt, of the window in front.
pub const PRINT_SCREEN: u8 = 0x98;
pub const PRINT_WINDOW: u8 = 0x99;
/// The volume keys (on laptops, Fn with an F key, or on their own).
pub const VOLUME_UP: u8 = 0x9A;
pub const VOLUME_DOWN: u8 = 0x9B;
pub const MUTE: u8 = 0x9C;
/// The brightness keys: on most laptops these come through the firmware
/// (see `laptop`), not the keyboard.
pub const BRIGHTNESS_UP: u8 = 0x9D;
pub const BRIGHTNESS_DOWN: u8 = 0x9E;
/// The power button, pressed briefly.
pub const POWER_BUTTON: u8 = 0x9F;
/// Windows key + Space: the next keyboard layout (English, Hindi, Punjabi).
pub const WIN_SPACE: u8 = 0xA0;

mod layouts;

/// What typing makes, in a program's window: US English letters, or
/// Hindi's or Punjabi's in the InScript layout (India's standard: the keys
/// where Windows has them). The terminal, the lock screen and the desktop's
/// own boxes always get English letters.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Layout {
    English,
    Hindi,
    Punjabi,
}

impl Layout {
    pub const ALL: [Layout; 3] = [Layout::English, Layout::Hindi, Layout::Punjabi];

    pub fn name(self) -> &'static str {
        match self {
            Layout::English => "English (US)",
            Layout::Hindi => "Hindi (InScript)",
            Layout::Punjabi => "Punjabi (InScript)",
        }
    }

    /// Two letters for the menu bar.
    pub fn short(self) -> &'static str {
        match self {
            Layout::English => "EN",
            Layout::Hindi => "HI",
            Layout::Punjabi => "PA",
        }
    }

    /// What each key types, by the US character on it, where that differs.
    fn keys(self) -> &'static [(u8, &'static str)] {
        match self {
            Layout::English => &[],
            Layout::Hindi => &layouts::HINDI,
            Layout::Punjabi => &layouts::PUNJABI,
        }
    }
}

static LAYOUT: AtomicU8 = AtomicU8::new(0);
/// Whether the window in front takes text in any script (a program's):
/// only then does the layout apply.
static TEXT_WANTED: AtomicBool = AtomicBool::new(false);

pub fn layout() -> Layout {
    Layout::ALL[LAYOUT.load(Relaxed) as usize % Layout::ALL.len()]
}

pub fn set_layout(layout: Layout) {
    LAYOUT.store(Layout::ALL.iter().position(|&l| l == layout).unwrap_or(0) as u8, Relaxed);
}

/// Switches to the next layout; returns it.
pub fn next_layout() -> Layout {
    let next = Layout::ALL[(LAYOUT.load(Relaxed) as usize + 1) % Layout::ALL.len()];
    set_layout(next);
    next
}

/// Whether the window in front takes text in any script.
pub fn wants_text(on: bool) {
    TEXT_WANTED.store(on, Relaxed);
}

/// What `key` types in the layout, if that isn't the key itself.
fn typed_text(key: u8) -> Option<&'static str> {
    if !TEXT_WANTED.load(Relaxed) || !(0x20..0x7F).contains(&key) || CTRL_HELD.load(Relaxed) || ALT_HELD.load(Relaxed) {
        return None;
    }
    // Caps Lock doesn't change what InScript's keys type: look the key up
    // as Shift alone made it.
    let key = if key.is_ascii_alphabetic() && CAPS_LOCK_ON.load(Relaxed) { key ^ 0x20 } else { key };
    layout().keys().iter().find(|&&(k, _)| k == key).map(|&(_, text)| text)
}

/// In the desktop's queue, a character typed (in its low bits) rather than
/// a key.
const TEXT_ENTRY: u32 = 1 << 31;

// Scancode set 1.
const EXTENDED_PREFIX: u8 = 0xE0;
const RELEASED: u8 = 0x80;
const TAB: u8 = 0x0F;
const ENTER: u8 = 0x1C;
const CTRL: u8 = 0x1D;
const LEFT_SHIFT: u8 = 0x2A;
const RIGHT_SHIFT: u8 = 0x36;
const ALT: u8 = 0x38;
const CAPS_LOCK: u8 = 0x3A;
const F2_KEY: u8 = 0x3C;
const F4: u8 = 0x3E;
/// The Windows keys, left and right (extended).
const LEFT_WINDOWS: u8 = 0x5B;
const RIGHT_WINDOWS: u8 = 0x5C;
/// The extended (0xE0-prefixed) keys we understand.
const EXTENDED_KEYS: [(u8, u8); 9] = [
    (0x48, UP),
    (0x50, DOWN),
    (0x4B, LEFT),
    (0x4D, RIGHT),
    (0x49, PAGE_UP),
    (0x51, PAGE_DOWN),
    (0x47, HOME),
    (0x4F, END),
    (0x53, DELETE),
];

/// US layout, indexed by scancode; 0 means "not a character key".
const NORMAL: &[u8; 58] = b"\0\x1b1234567890-=\x08\tqwertyuiop[]\n\0asdfghjkl;'`\0\\zxcvbnm,./\0*\0 ";
const SHIFTED: &[u8; 58] = b"\0\x1b!@#$%^&*()_+\x08\tQWERTYUIOP{}\n\0ASDFGHJKL:\"~\0|ZXCVBNM<>?\0*\0 ";

static SHIFT_HELD: AtomicBool = AtomicBool::new(false);
static CTRL_HELD: AtomicBool = AtomicBool::new(false);
static CAPS_LOCK_ON: AtomicBool = AtomicBool::new(false);
/// The lights the keyboard should show, and those last sent; and how far
/// telling it has got (0 not telling it, 1 the command sent, 2 the lights
/// sent), since when (in timer ticks).
static LIGHTS: AtomicU8 = AtomicU8::new(0);
static LIGHTS_SENT: AtomicU8 = AtomicU8::new(0);
static LIGHTS_STEP: AtomicU8 = AtomicU8::new(0);
static LIGHTS_SINCE: AtomicU64 = AtomicU64::new(0);
static ALT_HELD: AtomicBool = AtomicBool::new(false);
static AFTER_PREFIX: AtomicBool = AtomicBool::new(false);
/// The Windows key is down, and whether another key was pressed with it:
/// on its own it opens Start when it comes back up.
static WINDOWS_HELD: AtomicBool = AtomicBool::new(false);
static WINDOWS_USED: AtomicBool = AtomicBool::new(false);

/// Held while turning scancodes into keys and queuing them, by the PS/2
/// interrupt handler and by the USB keyboard driver (which speaks the same
/// scancodes), so the two never interleave.
static INPUT: spin::Mutex<()> = spin::Mutex::new(());

/// Scancodes from another keyboard (USB): handled exactly as if the PS/2
/// keyboard had sent them.
pub fn inject_scancodes(codes: &[u8]) {
    cpu::without_interrupts(|| {
        let _input = INPUT.lock();
        for &code in codes {
            if let Some(key) = decode(code) {
                deliver(key);
            }
        }
    });
}

/// Keys waiting to be read (each with the modifier keys held as it was
/// pressed, in its top byte). Only the interrupt handler writes and only
/// one thread reads, so two indexes are enough to keep them apart.
struct KeyQueue {
    keys: [AtomicU32; 64],
    head: AtomicUsize, // next slot to write
    tail: AtomicUsize, // next slot to read
}

impl KeyQueue {
    const fn new() -> KeyQueue {
        KeyQueue { keys: [const { AtomicU32::new(0) }; 64], head: AtomicUsize::new(0), tail: AtomicUsize::new(0) }
    }

    fn push(&self, key: u32) {
        let head = self.head.load(Relaxed);
        let next = (head + 1) % self.keys.len();
        if next == self.tail.load(Acquire) {
            return; // full: drop the key
        }
        self.keys[head].store(key, Relaxed);
        self.head.store(next, Release);
    }

    fn pop(&self) -> Option<u32> {
        let tail = self.tail.load(Relaxed);
        if tail == self.head.load(Acquire) {
            return None;
        }
        let key = self.keys[tail].load(Relaxed);
        self.tail.store((tail + 1) % self.keys.len(), Release);
        Some(key)
    }
}

/// Keys for the shell and programs (`read_key`).
static TERMINAL_KEYS: KeyQueue = KeyQueue::new();
/// Keys for the desktop, which passes them to the window in front.
static DESKTOP_KEYS: KeyQueue = KeyQueue::new();
/// Whether typing goes to the desktop rather than the terminal: true when
/// another window is in front.
static TO_DESKTOP: AtomicBool = AtomicBool::new(false);

/// The thread waiting in `read_key`, plus one (0 means none).
static WAITER: AtomicUsize = AtomicUsize::new(0);

/// Turns on keyboard interrupts. Returns false if there is no PS/2 controller.
pub fn init() -> bool {
    setup_controller().is_some()
}

fn setup_controller() -> Option<()> {
    // With no controller present, the port reads as all ones.
    if unsafe { inb(STATUS_PORT) } == 0xFF {
        return None;
    }
    // Drop bytes left over from the firmware.
    for _ in 0..16 {
        if unsafe { inb(STATUS_PORT) } & OUTPUT_FULL == 0 {
            break;
        }
        unsafe { inb(DATA_PORT) };
    }
    // Firmware keyboard drivers poll, so they often leave the interrupt off.
    send(COMMAND_PORT, READ_CONFIG)?;
    let config = receive()?;
    send(COMMAND_PORT, WRITE_CONFIG)?;
    send(DATA_PORT, config | CONFIG_KEYBOARD_IRQ | CONFIG_TRANSLATE_TO_SET1)?;
    send(COMMAND_PORT, ENABLE_KEYBOARD_PORT)
}

/// Waits until the controller's status satisfies `ready`. Gives up after a
/// while, so a broken controller can't hang the boot.
fn wait_for(ready: impl Fn(u8) -> bool) -> Option<()> {
    for _ in 0..100_000 {
        if ready(unsafe { inb(STATUS_PORT) }) {
            return Some(());
        }
        core::hint::spin_loop();
    }
    None
}

/// Sends a byte to the controller's command port, or to the data port
/// (which forwards it to the keyboard, or after command 0xD4, the mouse).
pub fn send(port: u16, byte: u8) -> Option<()> {
    wait_for(|status| status & INPUT_FULL == 0)?;
    unsafe { outb(port, byte) };
    Some(())
}

pub fn send_data(byte: u8) -> Option<()> {
    send(DATA_PORT, byte)
}

pub fn receive() -> Option<u8> {
    wait_for(|status| status & OUTPUT_FULL != 0)?;
    Some(unsafe { inb(DATA_PORT) })
}

/// Called from the IRQ 1 and IRQ 12 handlers: hands every waiting byte to
/// the keyboard or the mouse, whichever sent it.
pub fn handle_interrupt() {
    loop {
        let status = unsafe { inb(STATUS_PORT) };
        if status & OUTPUT_FULL == 0 {
            break;
        }
        let byte = unsafe { inb(DATA_PORT) };
        if status & FROM_MOUSE != 0 {
            mouse::handle_byte(byte);
        } else if !lights_answer(byte) {
            let _input = INPUT.lock();
            if let Some(key) = decode(byte) {
                deliver(key);
            }
        }
    }
}

/// Tells the keyboard which lights to show (`LIGHTS`), unless it's being
/// told already: the command first, and the lights when it answers
/// (`lights_answer`). A keyboard that never answers is asked again after a
/// second.
fn show_lights() {
    let step = LIGHTS_STEP.load(Relaxed);
    let now = interrupts::ticks();
    if step != 0 && now.saturating_sub(LIGHTS_SINCE.load(Relaxed)) < interrupts::TIMER_HZ {
        return;
    }
    LIGHTS_SINCE.store(now, Relaxed);
    LIGHTS_STEP.store(1, Relaxed);
    LIGHTS_ASKED.fetch_add(1, Relaxed);
    let _ = send_data(SET_LIGHTS);
}

/// The keyboard's answers while its lights are being set: sends the lights
/// after the command, and again for as long as they changed meanwhile.
/// Returns whether `byte` was such an answer (and so not a key).
fn lights_answer(byte: u8) -> bool {
    let step = LIGHTS_STEP.load(Relaxed);
    match (step, byte) {
        (1, ACK) => {
            let lights = LIGHTS.load(Relaxed);
            LIGHTS_SENT.store(lights, Relaxed);
            LIGHTS_STEP.store(2, Relaxed);
            let _ = send_data(lights);
        }
        (1, RESEND) => {
            let _ = send_data(SET_LIGHTS);
        }
        (2, ACK) => {
            LIGHTS_STEP.store(0, Relaxed);
            LIGHTS_TAKEN.fetch_add(1, Relaxed);
            if LIGHTS.load(Relaxed) != LIGHTS_SENT.load(Relaxed) {
                show_lights();
            }
        }
        (2, RESEND) => {
            let _ = send_data(LIGHTS_SENT.load(Relaxed));
        }
        _ => return false,
    }
    true
}

/// Keys the desktop always handles, even when the terminal is in front:
/// switching windows, the menu and scrolling.
fn for_desktop_anyway(key: u8) -> bool {
    matches!(key, ALT_TAB | ALT_F4 | START | PAGE_UP | PAGE_DOWN | WIN_L | WIN_TAB | SEARCH | WIN_A | WIN_N | PRINT_SCREEN | PRINT_WINDOW)
        || (WIN_LEFT..=WIN_E).contains(&key)
        || (VOLUME_UP..=WIN_SPACE).contains(&key)
}

/// Whether Ctrl+`letter`'s code is also another key's (Backspace, Tab or
/// Enter's).
fn shares_a_code(letter: u8) -> bool {
    matches!(letter.to_ascii_uppercase(), b'H' | b'I' | b'J' | b'M')
}

fn deliver(key: u8) {
    if TO_DESKTOP.load(Relaxed) || for_desktop_anyway(key) {
        // In Hindi or Punjabi, a letter key types that script's letters
        // (one key can type several: क्ष).
        if TO_DESKTOP.load(Relaxed)
            && let Some(text) = typed_text(key)
        {
            for c in text.chars() {
                DESKTOP_KEYS.push(TEXT_ENTRY | c as u32);
            }
            return;
        }
        // With the modifiers held now: by the time a window gets the key,
        // a quick Ctrl+L may already have let go of Ctrl.
        DESKTOP_KEYS.push(key as u32 | modifiers() << 8);
        return;
    }
    // The terminal knows no Ctrl flag: Ctrl+H is Backspace there, as ever.
    let key = if CTRL_HELD.load(Relaxed) && key.is_ascii_alphabetic() && shares_a_code(key) { key.to_ascii_uppercase() - b'@' } else { key };
    // Ctrl+C to a Linux program that has the terminal is a signal, at once,
    // whether or not it's reading (see linux/terminal.rs).
    if crate::linux::terminal_signal_key(key) {
        return;
    }
    TERMINAL_KEYS.push(key as u32);
    if let Some(waiter) = WAITER.swap(0, Relaxed).checked_sub(1) {
        scheduler::wake(waiter);
    }
}

/// Sends typing to the desktop (another window is in front) or to the
/// terminal.
pub fn send_to_desktop(on: bool) {
    TO_DESKTOP.store(on, Relaxed);
}

/// Drops the keys waiting for the shell: when the lock screen comes up,
/// nothing typed before it may reach the shell.
pub fn discard_terminal_keys() {
    while TERMINAL_KEYS.pop().is_some() {}
}

/// Something typed, for the desktop.
pub enum Input {
    Key(u8),
    /// A character in the layout's script (see `Layout`).
    Text(char),
}

/// The next thing typed for the desktop, if any.
pub fn next_desktop_input() -> Option<Input> {
    let entry = DESKTOP_KEYS.pop()?;
    if entry & TEXT_ENTRY != 0 {
        return Some(Input::Text(char::from_u32(entry & !TEXT_ENTRY).unwrap_or('\u{FFFD}')));
    }
    TAKEN_MODIFIERS.store(entry >> 8 & 0xFF, Relaxed);
    Some(Input::Key(entry as u8))
}

/// The modifier keys that were held when the key `next_desktop_key` last
/// gave out was pressed.
static TAKEN_MODIFIERS: AtomicU32 = AtomicU32::new(0);

pub fn key_modifiers() -> u32 {
    TAKEN_MODIFIERS.load(Relaxed)
}

pub const MOD_SHIFT: u32 = 1 << 0;
pub const MOD_CTRL: u32 = 1 << 1;
pub const MOD_ALT: u32 = 1 << 2;

/// The modifier keys held down right now, as `MOD_SHIFT`, `MOD_CTRL` and `MOD_ALT` bits.
pub fn modifiers() -> u32 {
    let held = |key: &AtomicBool, bit: u32| if key.load(Relaxed) { bit } else { 0 };
    held(&SHIFT_HELD, MOD_SHIFT) | held(&CTRL_HELD, MOD_CTRL) | held(&ALT_HELD, MOD_ALT)
}

fn decode(scancode: u8) -> Option<u8> {
    if scancode == EXTENDED_PREFIX {
        AFTER_PREFIX.store(true, Relaxed);
        return None;
    }
    let extended = AFTER_PREFIX.swap(false, Relaxed);
    let pressed = scancode & RELEASED == 0;
    let code = scancode & !RELEASED;

    match (code, extended) {
        // Some keys send an extended "fake shift" alongside; ignore it.
        (LEFT_SHIFT | RIGHT_SHIFT, false) => SHIFT_HELD.store(pressed, Relaxed),
        // Right Ctrl and Alt are the extended versions of the left ones.
        (CTRL, _) => CTRL_HELD.store(pressed, Relaxed),
        (ALT, _) => ALT_HELD.store(pressed, Relaxed),
        (CAPS_LOCK, false) if pressed => {
            let on = !CAPS_LOCK_ON.fetch_xor(true, Relaxed);
            LIGHTS.store(if on { CAPS_LOCK_LIGHT } else { 0 }, Relaxed);
            show_lights();
        }
        (LEFT_WINDOWS | RIGHT_WINDOWS, true) => {
            if pressed {
                // (A held key repeats its press.)
                if !WINDOWS_HELD.swap(true, Relaxed) {
                    WINDOWS_USED.store(false, Relaxed);
                }
            } else if WINDOWS_HELD.swap(false, Relaxed) && !WINDOWS_USED.load(Relaxed) {
                return Some(START);
            }
        }
        _ if pressed && WINDOWS_HELD.load(Relaxed) => {
            WINDOWS_USED.store(true, Relaxed);
            return match (code, extended) {
                (0x4B, true) => Some(WIN_LEFT),
                (0x4D, true) => Some(WIN_RIGHT),
                (0x48, true) => Some(WIN_UP),
                (0x50, true) => Some(WIN_DOWN),
                (0x20, false) => Some(WIN_D),
                (0x12, false) => Some(WIN_E),
                (0x26, false) => Some(WIN_L),
                (TAB, false) => Some(WIN_TAB),
                (0x1F, false) => Some(SEARCH),
                (0x1E, false) => Some(WIN_A),
                (0x31, false) => Some(WIN_N),
                (0x39, false) => Some(WIN_SPACE),
                _ => None,
            };
        }
        (0x39, false) if pressed && CTRL_HELD.load(Relaxed) => return Some(SEARCH),
        (TAB, false) if pressed && ALT_HELD.load(Relaxed) => return Some(ALT_TAB),
        (F4, false) if pressed && ALT_HELD.load(Relaxed) => return Some(ALT_F4),
        (ENTER, true) if pressed => return Some(b'\n'), // keypad Enter
        // Print Screen (extended 0x37; with Alt held, keyboards send SysRq,
        // 0x54, instead).
        (0x37, true) if pressed => return Some(if ALT_HELD.load(Relaxed) { PRINT_WINDOW } else { PRINT_SCREEN }),
        (0x54, false) if pressed => return Some(PRINT_WINDOW),
        (0x30, true) if pressed => return Some(VOLUME_UP),
        (0x2E, true) if pressed => return Some(VOLUME_DOWN),
        (0x20, true) if pressed => return Some(MUTE),
        // The "fake shifts" some keys send alongside: nothing to note.
        (LEFT_SHIFT | RIGHT_SHIFT, true) => {}
        (_, true) if pressed && !EXTENDED_KEYS.iter().any(|&(scancode, _)| scancode == code) => {
            note_unknown(code);
            return None;
        }
        (F2_KEY, false) if pressed => return Some(F2),
        (_, true) if pressed => return EXTENDED_KEYS.iter().find(|&&(scancode, _)| scancode == code).map(|&(_, key)| key),
        (_, false) if pressed => return character(code),
        _ => {}
    }
    None
}

/// The key a Linux program knows `key` by (Linux's key code: for the main
/// keys, the same as scancode set 1's), and whether Shift is what makes it.
pub fn linux_key(key: u8) -> Option<(u32, bool)> {
    let extended = match key {
        UP => 103,
        DOWN => 108,
        LEFT => 105,
        RIGHT => 106,
        PAGE_UP => 104,
        PAGE_DOWN => 109,
        HOME => 102,
        END => 107,
        DELETE => 111,
        _ => 0,
    };
    if extended != 0 {
        return Some((extended, false));
    }
    if key == 0 {
        return None;
    }
    // Ctrl and a letter come as its control code (Ctrl+V is 0x16; see
    // `character`): the letter's key (Ctrl is among the modifiers held).
    if (1..=26).contains(&key) && !matches!(key, 8 | 9 | 10 | 13) {
        let letter = key + b'`';
        return NORMAL.iter().position(|&k| k == letter).map(|code| (code as u32, false));
    }
    // The main keyboard's key first, where both have it (* is Shift+8
    // and the keypad's): the keypad's codes start at its *.
    const KEYPAD: usize = 55;
    let find = |table: &[u8], keys: core::ops::Range<usize>, shift: bool| {
        table.get(keys.clone())?.iter().position(|&k| k == key).map(|at| ((keys.start + at) as u32, shift))
    };
    find(NORMAL, 0..KEYPAD, false)
        .or_else(|| find(SHIFTED, 0..KEYPAD, true))
        .or_else(|| find(NORMAL, KEYPAD..NORMAL.len(), false))
        .or_else(|| find(SHIFTED, KEYPAD..SHIFTED.len(), true))
}

/// The last few extended keys that meant nothing to Genesis (their codes
/// after 0xE0, and when, in timer ticks), for the hardware report: what a
/// laptop's special keys send.
static UNKNOWN: [AtomicU64; 16] = [const { AtomicU64::new(0) }; 16];
static UNKNOWN_NEXT: AtomicUsize = AtomicUsize::new(0);

fn note_unknown(code: u8) {
    let at = UNKNOWN_NEXT.fetch_add(1, Relaxed) % UNKNOWN.len();
    UNKNOWN[at].store(interrupts::ticks() << 8 | code as u64, Relaxed);
}

/// Those keys' codes and when they came (in timer ticks), oldest first.
pub fn unknown_keys() -> alloc::vec::Vec<(u8, u64)> {
    let next = UNKNOWN_NEXT.load(Relaxed);
    let count = next.min(UNKNOWN.len());
    (next - count..next).map(|i| UNKNOWN[i % UNKNOWN.len()].load(Relaxed)).map(|entry| (entry as u8, entry >> 8)).collect()
}

/// How often the keyboard was told its lights, and how often it took them,
/// for the hardware report.
static LIGHTS_ASKED: AtomicU32 = AtomicU32::new(0);
static LIGHTS_TAKEN: AtomicU32 = AtomicU32::new(0);

pub fn lights_counts() -> (u32, u32) {
    (LIGHTS_ASKED.load(Relaxed), LIGHTS_TAKEN.load(Relaxed))
}

/// A key that came another way than from a keyboard: the brightness keys
/// through the firmware, or the power button.
pub fn press(key: u8) {
    cpu::without_interrupts(|| {
        let _input = INPUT.lock();
        deliver(key);
    });
}

fn character(code: u8) -> Option<u8> {
    let layout = if SHIFT_HELD.load(Relaxed) { SHIFTED } else { NORMAL };
    let mut c = *layout.get(code as usize)?;
    if c == 0 {
        return None;
    }
    if c.is_ascii_alphabetic() {
        if CAPS_LOCK_ON.load(Relaxed) {
            c ^= 0x20; // flip case
        }
        // Ctrl+A = 1 ... Ctrl+Z = 26. But Ctrl+H, I, J and M stay letters:
        // their codes are Backspace's, Tab's and Enter's, and windows tell
        // them apart by the Ctrl flag. (The terminal gets the codes; see
        // `deliver`.)
        if CTRL_HELD.load(Relaxed) && !shares_a_code(c) {
            c = c.to_ascii_uppercase() - b'@';
        }
    }
    Some(c)
}

/// The next key pressed, if one is waiting.
pub fn try_read_key() -> Option<u8> {
    TERMINAL_KEYS.pop().map(|key| key as u8)
}

/// Waits for the next key press until tick `until` (if given), or until
/// something else wakes the thread (a signal, say): `None` then.
pub fn wait_key(until: Option<u64>) -> Option<u8> {
    cpu::without_interrupts(|| {
        // Waiting is said first: a key that comes (on another core) between
        // looking and waiting then ends the wait at once.
        WAITER.store(scheduler::current() + 1, Relaxed);
        if let Some(key) = TERMINAL_KEYS.pop() {
            return Some(key as u8);
        }
        scheduler::block_for(until);
        TERMINAL_KEYS.pop().map(|key| key as u8)
    })
}

/// Notes the running thread as the one waiting for a key, without waiting
/// yet (it waits for several things at once: see linux/pipes.rs).
pub fn watch() {
    WAITER.store(scheduler::current() + 1, Relaxed);
}

/// Makes the thread waiting for a key (if any) look again (the terminal's
/// input changed another way: an answer to a program's question).
pub fn nudge() {
    if let Some(waiter) = WAITER.swap(0, Relaxed).checked_sub(1) {
        scheduler::wake(waiter);
    }
}

/// Waits for the next key press; other threads run in the meantime.
pub fn read_key() -> u8 {
    // Interrupts stay off from the check until the thread is blocked, so a
    // key can't arrive in between and leave it waiting.
    cpu::without_interrupts(|| loop {
        // (Waiting is said before looking: see `wait_key`.)
        WAITER.store(scheduler::current() + 1, Relaxed);
        if let Some(key) = TERMINAL_KEYS.pop() {
            return key as u8;
        }
        // An ended program stops waiting, and stops.
        if scheduler::should_stop() {
            return 0;
        }
        scheduler::block();
    })
}
