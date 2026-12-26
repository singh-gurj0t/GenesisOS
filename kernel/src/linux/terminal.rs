//! The terminal, as Linux programs see it: Linux's "line discipline" over
//! Genesis's keyboard and console.
//!
//! Usually typing goes to a program a line at a time, shown as it's typed,
//! Backspace taking back a character (the "canonical" mode); a program can
//! instead take each key as it's pressed, shown or not (as a shell's line
//! editor, vi or less do), with the keys that have no character (arrows,
//! Home, Delete) sent as the codes a terminal sends. What programs write
//! goes to the console, whose grid understands the codes they write back
//! (see console/grid.rs).
//!
//! A program run from Genesis's terminal gets the terminal: its process
//! group is the terminal's, and Ctrl+C sends that group SIGINT, at once,
//! whatever it's doing (the keyboard's interrupt sends it). A shell may give
//! the terminal to another group (`tcsetpgrp`), a job it runs. When the
//! program ends, the terminal is Genesis's shell's again.

use alloc::collections::VecDeque;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, Ordering::SeqCst};

use crate::sync::Mutex;
use super::processes::{self, Target};
use super::signals::{self, SIGINT, SIGQUIT, SIGTSTP, SIGWINCH};
use super::{EAGAIN, EINVAL, ENOTTY, EPERM, ERESTART, Errno, get, put};
use crate::time::MILLISECOND;
use crate::{console, interrupts, keyboard, scheduler};

// Linux's terminal settings (`struct termios`): its flags, and which
// characters do what.
pub(super) const ICRNL: u32 = 0o400;
pub(super) const INLCR: u32 = 0o100;
pub(super) const IGNCR: u32 = 0o200;
pub(super) const IXON: u32 = 0o2000;
pub(super) const IUTF8: u32 = 0o40000;
pub(super) const OPOST: u32 = 0o1;
pub(super) const ONLCR: u32 = 0o4;
pub(super) const ISIG: u32 = 0o1;
pub(super) const ICANON: u32 = 0o2;
pub(super) const ECHO: u32 = 0o10;
pub(super) const ECHOE: u32 = 0o20;
pub(super) const ECHOK: u32 = 0o40;
pub(super) const ECHONL: u32 = 0o100;
pub(super) const ECHOCTL: u32 = 0o1000;
pub(super) const ECHOKE: u32 = 0o4000;
pub(super) const IEXTEN: u32 = 0o100000;
pub(super) const VINTR: usize = 0;
pub(super) const VQUIT: usize = 1;
pub(super) const VERASE: usize = 2;
pub(super) const VKILL: usize = 3;
pub(super) const VEOF: usize = 4;
pub(super) const VTIME: usize = 5;
pub(super) const VMIN: usize = 6;
pub(super) const VSUSP: usize = 10;
pub(super) const VEOL: usize = 11;
pub(super) const VWERASE: usize = 14;
pub(super) const VEOL2: usize = 16;

#[derive(Clone, Copy)]
#[repr(C)]
pub(super) struct Termios {
    pub(super) iflag: u32,
    pub(super) oflag: u32,
    pub(super) cflag: u32,
    pub(super) lflag: u32,
    pub(super) line: u8,
    pub(super) cc: [u8; 19],
}

/// How a terminal starts: a line at a time, shown as typed, Ctrl+C
/// interrupting (B38400, 8 bits a character).
pub(super) const COOKED: Termios = Termios {
    iflag: ICRNL | IXON | IUTF8,
    oflag: OPOST | ONLCR,
    cflag: 0o17 | 0o60 | 0o200,
    lflag: ISIG | ICANON | ECHO | ECHOE | ECHOK | ECHOCTL | ECHOKE | IEXTEN,
    line: 0,
    // Ctrl+C, Ctrl+\, Backspace (DEL), Ctrl+U, Ctrl+D, time 0, at least 1,
    // -, Ctrl+Q, Ctrl+S, Ctrl+Z, -, Ctrl+R, Ctrl+O, Ctrl+W, Ctrl+V.
    cc: [3, 28, 127, 21, 4, 0, 1, 0, 17, 19, 26, 0, 18, 15, 23, 22, 0, 0, 0],
};

struct Tty {
    settings: Termios,
    /// The line being typed (in canonical mode).
    line: Vec<u8>,
    /// What's ready to be read: in canonical mode, whole lines, each one's
    /// length in `lines` (0: Ctrl+D at a line's start, the end of input).
    ready: VecDeque<u8>,
    lines: VecDeque<usize>,
}

static TTY: Mutex<Tty> = Mutex::new(Tty { settings: COOKED, line: Vec::new(), ready: VecDeque::new(), lines: VecDeque::new() });

/// The process group the terminal is for now (Ctrl+C goes to it), and the
/// session it belongs to; 0 while it's Genesis's shell's.
static FOREGROUND: AtomicU32 = AtomicU32::new(0);
static SESSION: AtomicU32 = AtomicU32::new(0);
/// The keys that send a signal while ISIG is on (0: none), for the
/// keyboard's interrupt to see without taking the lock.
static INTERRUPT_KEY: AtomicU8 = AtomicU8::new(0);
static SUSPEND_KEY: AtomicU8 = AtomicU8::new(0);
static QUIT_KEY: AtomicU8 = AtomicU8::new(0);
/// A signal key was pressed: what was typed and not read yet goes.
static FLUSH: AtomicBool = AtomicBool::new(false);
/// Output's line ends become CR LF (OPOST and ONLCR).
static CRLF: AtomicBool = AtomicBool::new(true);

impl Tty {
    fn canonical(&self) -> bool {
        self.settings.lflag & ICANON != 0
    }

    fn set(&mut self, settings: Termios) {
        // Lines half typed, or keys taken one at a time, are handed over as
        // they are when the mode changes.
        if !self.canonical() && settings.lflag & ICANON != 0 && !self.ready.is_empty() {
            self.lines.clear();
            self.lines.push_back(self.ready.len());
        }
        if self.canonical() && settings.lflag & ICANON == 0 {
            self.ready.extend(self.line.drain(..));
            self.lines.clear();
        }
        self.settings = settings;
        let signal_key = |index: usize| if settings.lflag & ISIG != 0 { settings.cc[index] } else { 0 };
        INTERRUPT_KEY.store(signal_key(VINTR), SeqCst);
        QUIT_KEY.store(signal_key(VQUIT), SeqCst);
        SUSPEND_KEY.store(signal_key(VSUSP), SeqCst);
        CRLF.store(settings.oflag & (OPOST | ONLCR) == OPOST | ONLCR, SeqCst);
    }

    fn flush_input(&mut self) {
        self.line.clear();
        self.ready.clear();
        self.lines.clear();
    }

    /// What's ready to hand over: a whole line in canonical mode, else
    /// what's been typed.
    fn has_ready(&self) -> bool {
        if self.canonical() { !self.lines.is_empty() } else { !self.ready.is_empty() }
    }

    fn hand_over(&mut self, buffer: &mut [u8]) -> usize {
        let count = if self.canonical() {
            let Some(line) = self.lines.pop_front() else { return 0 };
            let count = line.min(buffer.len());
            if count < line {
                self.lines.push_front(line - count);
            }
            count
        } else {
            self.ready.len().min(buffer.len())
        };
        for (to, byte) in buffer.iter_mut().zip(self.ready.drain(..count)) {
            *to = byte;
        }
        count
    }

    /// Takes a key pressed: the bytes a terminal would send for it.
    fn take_key(&mut self, key: u8) {
        let app = console::application_cursor();
        let bytes: &[u8] = match key {
            b'\n' => b"\r",
            keyboard::BACKSPACE => b"\x7f",
            keyboard::UP if app => b"\x1bOA",
            keyboard::DOWN if app => b"\x1bOB",
            keyboard::RIGHT if app => b"\x1bOC",
            keyboard::LEFT if app => b"\x1bOD",
            keyboard::HOME if app => b"\x1bOH",
            keyboard::END if app => b"\x1bOF",
            keyboard::UP => b"\x1b[A",
            keyboard::DOWN => b"\x1b[B",
            keyboard::RIGHT => b"\x1b[C",
            keyboard::LEFT => b"\x1b[D",
            keyboard::HOME => b"\x1b[H",
            keyboard::END => b"\x1b[F",
            keyboard::DELETE => b"\x1b[3~",
            // (Other keys with no character: none to send.)
            _ if key >= 0x80 => b"",
            _ => core::slice::from_ref(&key),
        };
        // A line being typed has no use for the codes of keys that move.
        if self.canonical() && bytes.first() == Some(&0x1B) && bytes.len() > 1 {
            return;
        }
        for &byte in bytes {
            self.take_byte(byte);
        }
    }

    /// The line discipline: one byte typed.
    fn take_byte(&mut self, mut byte: u8) {
        let s = self.settings;
        if byte == b'\r' {
            if s.iflag & IGNCR != 0 {
                return;
            }
            if s.iflag & ICRNL != 0 {
                byte = b'\n';
            }
        } else if byte == b'\n' && s.iflag & INLCR != 0 {
            byte = b'\r';
        }
        if s.lflag & ISIG != 0 && byte != 0 {
            let signal = if byte == s.cc[VINTR] {
                Some(SIGINT)
            } else if byte == s.cc[VQUIT] {
                Some(SIGQUIT)
            } else if byte == s.cc[VSUSP] {
                Some(SIGTSTP)
            } else {
                None
            };
            if let Some(signal) = signal {
                self.flush_input();
                send_foreground(signal);
                return;
            }
        }
        if !self.canonical() {
            self.ready.push_back(byte);
            if s.lflag & ECHO != 0 {
                echo(&[byte], s.lflag);
            }
            return;
        }
        let echoing = s.lflag & ECHO != 0;
        if byte == s.cc[VERASE] || byte == 0x08 {
            if self.line.pop().is_some() && echoing {
                echo_erase(1);
            }
        } else if byte == s.cc[VKILL] {
            let count = self.line.len();
            self.line.clear();
            if echoing {
                echo_erase(count);
            }
        } else if byte == s.cc[VWERASE] && s.lflag & IEXTEN != 0 {
            let mut count = 0;
            while self.line.last() == Some(&b' ') {
                self.line.pop();
                count += 1;
            }
            while self.line.last().is_some_and(|&c| c != b' ') {
                self.line.pop();
                count += 1;
            }
            if echoing {
                echo_erase(count);
            }
        } else if byte == s.cc[VEOF] && byte != 0 {
            let count = self.line.len();
            self.ready.extend(self.line.drain(..));
            self.lines.push_back(count);
        } else if byte == b'\n' || (byte != 0 && (byte == s.cc[VEOL] || byte == s.cc[VEOL2])) {
            self.line.push(byte);
            if echoing || s.lflag & ECHONL != 0 {
                echo(b"\n", s.lflag);
            }
            let count = self.line.len();
            self.ready.extend(self.line.drain(..));
            self.lines.push_back(count);
        } else {
            self.line.push(byte);
            if echoing {
                echo(&[byte], s.lflag);
            }
        }
    }

    /// Takes the keys pressed since last time.
    fn take_typed(&mut self) {
        if FLUSH.swap(false, SeqCst) {
            self.flush_input();
        }
        while let Some(key) = keyboard::try_read_key() {
            self.take_key(key);
        }
    }
}

/// Shows what's typed: a control character as ^X (ECHOCTL), so no code
/// typed is acted on.
fn echo(bytes: &[u8], lflag: u32) {
    let mut shown = Vec::with_capacity(bytes.len() + 2);
    for &byte in bytes {
        match byte {
            b'\n' if CRLF.load(SeqCst) => shown.extend_from_slice(b"\r\n"),
            b'\n' | b'\t' | b'\r' => shown.push(byte),
            0..0x20 | 0x7F if lflag & ECHOCTL != 0 => shown.extend_from_slice(&[b'^', byte ^ 0x40]),
            _ => shown.push(byte),
        }
    }
    let _ = console::write_terminal(&shown);
}

fn echo_erase(count: usize) {
    for _ in 0..count {
        let _ = console::write_terminal(b"\x08 \x08");
    }
}

/// Sends `signal` to the terminal's foreground process group.
fn send_foreground(signal: u32) {
    let group = FOREGROUND.load(SeqCst);
    if group != 0 {
        let _ = processes::send(Target::Group(group), signal);
    }
}

/// Gives the terminal to a program Genesis's terminal runs: its process
/// group `group`, in session `session`, set up as a terminal starts.
pub fn give(group: u32, session: u32) {
    let mut tty = TTY.lock();
    tty.flush_input();
    tty.set(COOKED);
    drop(tty);
    FOREGROUND.store(group, SeqCst);
    SESSION.store(session, SeqCst);
    console::enter_terminal();
}

/// The terminal is Genesis's shell's again: as it was, the screen lines
/// again.
pub fn back() {
    FOREGROUND.store(0, SeqCst);
    SESSION.store(0, SeqCst);
    let mut tty = TTY.lock();
    tty.flush_input();
    tty.set(COOKED);
    INTERRUPT_KEY.store(0, SeqCst);
    SUSPEND_KEY.store(0, SeqCst);
    QUIT_KEY.store(0, SeqCst);
    drop(tty);
    console::leave_terminal();
}

/// A key just pressed, seen by the keyboard's interrupt: if it's one that
/// sends a signal (Ctrl+C) to the program that has the terminal, it's sent
/// now, and the key goes no further. (Interrupts are off: nothing here
/// waits or allocates.)
pub fn signal_key(key: u8) -> bool {
    if key == 0 || FOREGROUND.load(SeqCst) == 0 {
        return false;
    }
    let signal = if key == INTERRUPT_KEY.load(SeqCst) {
        SIGINT
    } else if key == QUIT_KEY.load(SeqCst) {
        SIGQUIT
    } else if key == SUSPEND_KEY.load(SeqCst) {
        SIGTSTP
    } else {
        return false;
    };
    FLUSH.store(true, SeqCst);
    send_foreground(signal);
    true
}

/// The terminal's size changed: its programs hear (SIGWINCH).
pub fn resized() {
    send_foreground(SIGWINCH);
}

/// Reads typed text into `buffer`, as the terminal's settings say: a line,
/// or the keys pressed (waiting for at least VMIN of them, or VTIME tenths
/// of a second).
pub fn read(buffer: &mut [u8], nonblocking: bool, slot: usize) -> Result<usize, Errno> {
    if buffer.is_empty() {
        return Ok(0);
    }
    let mut until = None;
    loop {
        let (canonical, min, time) = {
            let mut tty = TTY.lock();
            tty.take_typed();
            if tty.has_ready() {
                return Ok(tty.hand_over(buffer));
            }
            (tty.canonical(), tty.settings.cc[VMIN], tty.settings.cc[VTIME])
        };
        if !canonical && min == 0 {
            if time == 0 {
                return Ok(0);
            }
            let deadline = *until.get_or_insert_with(|| super::pipes::deadline(Some(time as u64 * 100 * MILLISECOND)).unwrap_or(0));
            if deadline <= interrupts::ticks() {
                return Ok(0);
            }
        }
        if nonblocking {
            return Err(EAGAIN);
        }
        if signals::interrupted(slot) {
            return Err(ERESTART);
        }
        if scheduler::should_stop() {
            return Ok(0);
        }
        console::show_cursor(true);
        let key = keyboard::wait_key(until);
        console::show_cursor(false);
        if let Some(key) = key {
            let mut tty = TTY.lock();
            if FLUSH.swap(false, SeqCst) {
                tty.flush_input();
            }
            tty.take_key(key);
        }
    }
}

/// Writes a program's output to the screen, line ends as the settings say;
/// what the terminal answers (where its cursor is) is there to read.
pub fn write(data: &[u8]) {
    let replies = if CRLF.load(SeqCst) && data.contains(&b'\n') {
        let mut converted = Vec::with_capacity(data.len() + 16);
        for &byte in data {
            if byte == b'\n' {
                converted.push(b'\r');
            }
            converted.push(byte);
        }
        console::write_terminal(&converted)
    } else {
        console::write_terminal(data)
    };
    if !replies.is_empty() {
        let mut tty = TTY.lock();
        tty.ready.extend(&replies);
        if tty.canonical() {
            tty.lines.push_back(replies.len());
        }
        drop(tty);
        keyboard::nudge();
    }
}

/// Whether a read would find something now.
pub fn readable() -> bool {
    let mut tty = TTY.lock();
    tty.take_typed();
    tty.has_ready()
}

/// Notes the running thread as waiting for a key.
pub fn watch() {
    keyboard::watch();
}

/// The terminal's `ioctl`s, from the process at `slot` (in process group
/// `group` and session `session`).
pub fn ioctl(slot: usize, request: u64, argument: u64) -> Result<u64, Errno> {
    const TCGETS: u64 = 0x5401;
    const TCSETS: u64 = 0x5402;
    const TCSETSW: u64 = 0x5403;
    const TCSETSF: u64 = 0x5404;
    const TCSBRK: u64 = 0x5409;
    const TCXONC: u64 = 0x540A;
    const TCFLSH: u64 = 0x540B;
    const TIOCSCTTY: u64 = 0x540E;
    const TIOCGPGRP: u64 = 0x540F;
    const TIOCSPGRP: u64 = 0x5410;
    const TIOCOUTQ: u64 = 0x5411;
    const TIOCGWINSZ: u64 = 0x5413;
    const TIOCSWINSZ: u64 = 0x5414;
    const FIONREAD: u64 = 0x541B;
    const TIOCNOTTY: u64 = 0x5422;
    const TCSBRKP: u64 = 0x5425;
    const TIOCGSID: u64 = 0x5429;
    let me = processes::entry(slot);
    match request {
        TCGETS => put(argument, &TTY.lock().settings).map(|()| 0),
        TCSETS | TCSETSW | TCSETSF => {
            let settings: Termios = get(argument)?;
            let mut tty = TTY.lock();
            if request == TCSETSF {
                tty.flush_input();
            }
            tty.set(settings);
            Ok(0)
        }
        TCSBRK | TCSBRKP | TCXONC | TIOCSCTTY | TIOCNOTTY | TIOCSWINSZ => Ok(0),
        TCFLSH => {
            if argument != 1 {
                TTY.lock().flush_input();
            }
            Ok(0)
        }
        TIOCGPGRP => {
            let group = FOREGROUND.load(SeqCst);
            put(argument, &(if group == 0 { me.group } else { group })).map(|()| 0)
        }
        TIOCSPGRP => {
            let group: u32 = get(argument)?;
            if !processes::group_exists(group) {
                return Err(EPERM);
            }
            FOREGROUND.store(group, SeqCst);
            Ok(0)
        }
        TIOCGSID => {
            let session = SESSION.load(SeqCst);
            put(argument, &(if session == 0 { me.session } else { session })).map(|()| 0)
        }
        TIOCOUTQ => put(argument, &0u32).map(|()| 0),
        TIOCGWINSZ => put(argument, &[console::visible_rows() as u16, console::columns() as u16, 0, 0]).map(|()| 0),
        FIONREAD => {
            let mut tty = TTY.lock();
            tty.take_typed();
            let count = if tty.canonical() { tty.lines.front().copied().unwrap_or(0) } else { tty.ready.len() };
            drop(tty);
            put(argument, &(count as u32)).map(|()| 0)
        }
        _ => Err(if request >> 8 == 0x54 { EINVAL } else { ENOTTY }),
    }
}
