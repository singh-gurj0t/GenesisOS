//! Pseudo-terminals: a terminal a program makes for another (a terminal
//! app for its shell, `script`, `ssh`'s server, `tmux`). Opening /dev/ptmx
//! makes one, its master end; its other end, /dev/pts/N, is the terminal
//! the shell runs on. What the master writes is typed on the terminal, as
//! the terminal's settings say (a line at a time, shown as typed, Ctrl+C
//! interrupting: Linux's line discipline, as Genesis's own terminal has
//! it, see terminal.rs); what's written to the terminal, the master reads
//! (line ends as CR LF).
//!
//! The terminal is its session's (the shell makes a session, `setsid`, and
//! takes it: TIOCSCTTY), so /dev/tty there is it; its foreground process
//! group gets the signals the keys send, and SIGWINCH when its size
//! changes. When the master closes, the session hears (SIGHUP) and reads
//! end; when every program has closed the terminal, the master's reads say
//! EIO, as on Linux.

use alloc::collections::VecDeque;
use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec::Vec;

use crate::sync::Mutex;
use super::processes::{self, Target};
use super::signals::{self, SIGINT, SIGQUIT, SIGTSTP, SIGWINCH};
use super::terminal::{COOKED, ECHO, ECHOCTL, ECHONL, ICANON, ICRNL, IEXTEN, IGNCR, INLCR, ISIG, ONLCR, OPOST, Termios, VEOF, VEOL, VEOL2, VERASE, VINTR, VKILL, VMIN, VQUIT, VSUSP, VTIME, VWERASE};
use super::{EAGAIN, EINTR, EINVAL, EIO, ENOTTY, EPERM, ERESTART, Errno, get, put};
use crate::files::{OpenFile, Shared};
use crate::process::Process;
use crate::scheduler::{self, ThreadId};
use crate::interrupts;

const SIGHUP: u32 = 1;
/// The most pseudo-terminals at once.
const MAX_PTYS: usize = 64;
/// How much each way holds before a writer waits; a line's longest.
const ROOM: usize = 64 * 1024;
const MAX_LINE: usize = 4096;

pub struct Pty {
    pub number: u32,
    inner: Mutex<State>,
}

struct State {
    settings: Termios,
    /// Rows, columns, and pixels across and down (`winsize`).
    size: [u16; 4],
    /// Typed: the line being edited (canonical mode), what's ready to read,
    /// and in canonical mode the length of each whole line in it (0: the
    /// end, Ctrl+D at a line's start).
    line: Vec<u8>,
    ready: VecDeque<u8>,
    lines: VecDeque<usize>,
    /// Written to the terminal, for the master to read.
    output: VecDeque<u8>,
    /// The terminal can't be opened until the master unlocks it.
    locked: bool,
    master: bool,
    /// How many have the terminal open, and whether any ever did.
    slaves: usize,
    opened: bool,
    /// Its session, and the process group in front (0: none yet).
    session: u32,
    foreground: u32,
    waiting: Vec<ThreadId>,
}

/// The pseudo-terminals there are, by number.
static PTYS: Mutex<[Option<Arc<Pty>>; MAX_PTYS]> = Mutex::new([const { None }; MAX_PTYS]);

/// A pseudo-terminal's master end, and its terminal opened: when the last
/// descriptor for either closes, the other end hears.
pub struct Master(pub Arc<Pty>);
pub struct Slave(pub Arc<Pty>);

impl Drop for Master {
    fn drop(&mut self) {
        let (session, waiting) = {
            let mut state = self.0.inner.lock();
            state.master = false;
            (state.session, core::mem::take(&mut state.waiting))
        };
        wake(waiting);
        // Hung up: its session hears.
        if session != 0 {
            let _ = processes::send(Target::Group(session), SIGHUP);
        }
        self.0.forget_if_done();
    }
}

impl Drop for Slave {
    fn drop(&mut self) {
        let waiting = {
            let mut state = self.0.inner.lock();
            state.slaves = state.slaves.saturating_sub(1);
            core::mem::take(&mut state.waiting)
        };
        wake(waiting);
        self.0.forget_if_done();
    }
}

fn wake(waiting: Vec<ThreadId>) {
    for thread in waiting {
        scheduler::wake(thread);
    }
}

impl State {
    fn wait(&mut self) {
        let me = scheduler::current();
        if !self.waiting.contains(&me) {
            self.waiting.push(me);
        }
    }

    fn canonical(&self) -> bool {
        self.settings.lflag & ICANON != 0
    }

    fn flush_input(&mut self) {
        self.line.clear();
        self.ready.clear();
        self.lines.clear();
    }

    /// Something's there to read from the terminal (or it's hung up).
    fn has_ready(&self) -> bool {
        if self.canonical() { !self.lines.is_empty() } else { !self.ready.is_empty() }
    }

    fn set(&mut self, settings: Termios) {
        if !self.canonical() && settings.lflag & ICANON != 0 && !self.ready.is_empty() {
            self.lines.clear();
            self.lines.push_back(self.ready.len());
        }
        if self.canonical() && settings.lflag & ICANON == 0 {
            let line = core::mem::take(&mut self.line);
            self.ready.extend(line);
            self.lines.clear();
        }
        self.settings = settings;
    }

    /// Puts what the terminal shows into the output: line ends as CR LF if
    /// the settings say.
    fn output(&mut self, bytes: &[u8]) {
        let crlf = self.settings.oflag & (OPOST | ONLCR) == OPOST | ONLCR;
        for &byte in bytes {
            if byte == b'\n' && crlf {
                self.output.push_back(b'\r');
            }
            self.output.push_back(byte);
        }
    }

    /// Shows what's typed: a control character as ^X (ECHOCTL).
    fn echo(&mut self, byte: u8) {
        match byte {
            b'\n' | b'\t' | b'\r' => self.output(&[byte]),
            0..0x20 | 0x7F if self.settings.lflag & ECHOCTL != 0 => self.output(&[b'^', byte ^ 0x40]),
            _ => self.output(&[byte]),
        }
    }

    fn echo_erase(&mut self, count: usize) {
        for _ in 0..count {
            self.output(b"\x08 \x08");
        }
    }

    /// The line discipline: one byte typed. Returns a signal to send its
    /// foreground group, if it's a key that sends one.
    fn take_byte(&mut self, mut byte: u8) -> Option<u32> {
        let s = self.settings;
        if byte == b'\r' {
            if s.iflag & IGNCR != 0 {
                return None;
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
            if signal.is_some() {
                self.flush_input();
                if s.lflag & ECHO != 0 {
                    self.echo(byte);
                    self.output(b"\n");
                }
                return signal;
            }
        }
        let echoing = s.lflag & ECHO != 0;
        if !self.canonical() {
            if self.ready.len() < ROOM {
                self.ready.push_back(byte);
            }
            if echoing {
                self.echo(byte);
            }
            return None;
        }
        if byte == s.cc[VERASE] || byte == 0x08 {
            // (A character's last byte, and the rest of it if UTF-8.)
            let mut erased = false;
            while let Some(last) = self.line.pop() {
                erased = true;
                if last & 0xC0 != 0x80 {
                    break;
                }
            }
            if erased && echoing {
                self.echo_erase(1);
            }
        } else if byte == s.cc[VKILL] {
            let count = self.line.len();
            self.line.clear();
            if echoing {
                self.echo_erase(count);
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
                self.echo_erase(count);
            }
        } else if byte == s.cc[VEOF] && byte != 0 {
            let count = self.line.len();
            let line = core::mem::take(&mut self.line);
            self.ready.extend(line);
            self.lines.push_back(count);
        } else if byte == b'\n' || (byte != 0 && (byte == s.cc[VEOL] || byte == s.cc[VEOL2])) {
            self.line.push(byte);
            if echoing || s.lflag & ECHONL != 0 {
                self.output(b"\n");
            }
            let count = self.line.len();
            let line = core::mem::take(&mut self.line);
            self.ready.extend(line);
            self.lines.push_back(count);
        } else if self.line.len() < MAX_LINE {
            self.line.push(byte);
            if echoing {
                self.echo(byte);
            }
        }
        None
    }
}

impl Pty {
    /// Forgets it once neither end is open.
    fn forget_if_done(&self) {
        let done = {
            let state = self.inner.lock();
            !state.master && state.slaves == 0
        };
        if done {
            let mut ptys = PTYS.lock();
            if ptys[self.number as usize].as_ref().is_some_and(|p| core::ptr::eq(Arc::as_ptr(p), self)) {
                ptys[self.number as usize] = None;
            }
        }
    }

    /// Sends `signal` to its foreground process group.
    fn signal_foreground(&self, signal: u32) {
        let group = self.inner.lock().foreground;
        if group != 0 {
            let _ = processes::send(Target::Group(group), signal);
        }
    }

    /// The master writes: typed on the terminal.
    pub fn master_write(&self, data: &[u8]) -> Result<usize, Errno> {
        let mut signals_to_send = Vec::new();
        let waiting = {
            let mut state = self.inner.lock();
            for &byte in data {
                if let Some(signal) = state.take_byte(byte) {
                    signals_to_send.push(signal);
                }
            }
            core::mem::take(&mut state.waiting)
        };
        wake(waiting);
        for signal in signals_to_send {
            self.signal_foreground(signal);
        }
        Ok(data.len())
    }

    /// The master reads what's been written to the terminal: EIO once
    /// every program has closed it.
    pub fn master_read(&self, buffer: &mut [u8], nonblocking: bool, slot: usize) -> Result<usize, Errno> {
        loop {
            {
                let mut state = self.inner.lock();
                if !state.output.is_empty() {
                    let count = buffer.len().min(state.output.len());
                    for (to, byte) in buffer.iter_mut().zip(state.output.drain(..count)) {
                        *to = byte;
                    }
                    let waiting = core::mem::take(&mut state.waiting);
                    drop(state);
                    wake(waiting);
                    return Ok(count);
                }
                if state.opened && state.slaves == 0 {
                    return Err(EIO);
                }
                if nonblocking {
                    return Err(EAGAIN);
                }
                state.wait();
            }
            if signals::interrupted(slot) {
                return Err(ERESTART);
            }
            if scheduler::should_stop() {
                return Err(EINTR);
            }
            scheduler::block_for(None);
        }
    }

    /// A program writes to the terminal: for the master to read.
    pub fn slave_write(&self, data: &[u8], nonblocking: bool, slot: usize) -> Result<usize, Errno> {
        let mut done = 0;
        loop {
            {
                let mut state = self.inner.lock();
                if !state.master {
                    return if done > 0 { Ok(done) } else { Err(EIO) };
                }
                let room = ROOM.saturating_sub(state.output.len());
                if room > 0 {
                    // (A line end may take two bytes: what fits whole.)
                    let count = room.min(data.len() - done);
                    let piece = &data[done..done + count];
                    state.output(piece);
                    done += count;
                    let waiting = core::mem::take(&mut state.waiting);
                    drop(state);
                    wake(waiting);
                    if done == data.len() {
                        return Ok(done);
                    }
                    continue;
                }
                if nonblocking {
                    return if done > 0 { Ok(done) } else { Err(EAGAIN) };
                }
                state.wait();
            }
            if signals::interrupted(slot) {
                return if done > 0 { Ok(done) } else { Err(ERESTART) };
            }
            if scheduler::should_stop() {
                return Ok(done);
            }
            scheduler::block_for(None);
        }
    }

    /// A program reads the terminal: a line, or what's typed (at least
    /// VMIN bytes, or what came within VTIME tenths of a second); nothing
    /// once the master has gone.
    pub fn slave_read(&self, buffer: &mut [u8], nonblocking: bool, slot: usize) -> Result<usize, Errno> {
        if buffer.is_empty() {
            return Ok(0);
        }
        let mut deadline = None;
        loop {
            {
                let mut state = self.inner.lock();
                if state.has_ready() {
                    let count = if state.canonical() {
                        let line = state.lines.pop_front().unwrap_or(0);
                        let count = line.min(buffer.len());
                        if count < line {
                            state.lines.push_front(line - count);
                        }
                        count
                    } else {
                        state.ready.len().min(buffer.len())
                    };
                    for (to, byte) in buffer.iter_mut().zip(state.ready.drain(..count)) {
                        *to = byte;
                    }
                    let waiting = core::mem::take(&mut state.waiting);
                    drop(state);
                    wake(waiting);
                    return Ok(count);
                }
                if !state.master {
                    return Ok(0);
                }
                // Raw: VMIN 0 doesn't wait (VTIME 0) or waits a while.
                if !state.canonical() && state.settings.cc[VMIN] == 0 {
                    let tenths = state.settings.cc[VTIME] as u64;
                    if tenths == 0 {
                        return Ok(0);
                    }
                    let until = *deadline.get_or_insert(interrupts::ticks() + tenths * interrupts::TIMER_HZ / 10);
                    if interrupts::ticks() >= until {
                        return Ok(0);
                    }
                }
                if nonblocking {
                    return Err(EAGAIN);
                }
                state.wait();
            }
            if signals::interrupted(slot) {
                return Err(ERESTART);
            }
            if scheduler::should_stop() {
                return Err(EINTR);
            }
            scheduler::block_for(deadline);
        }
    }

    /// Readable, writable, hung up: the master's.
    pub fn master_readiness(&self) -> (bool, bool, bool) {
        let state = self.inner.lock();
        let gone = state.opened && state.slaves == 0;
        (!state.output.is_empty() || gone, state.ready.len() + state.line.len() < ROOM, gone)
    }

    /// And the terminal's.
    pub fn slave_readiness(&self) -> (bool, bool, bool) {
        let state = self.inner.lock();
        (state.has_ready() || !state.master, state.output.len() < ROOM || !state.master, !state.master)
    }

    pub fn watch(&self) {
        self.inner.lock().wait();
    }

    /// What's waiting to be read from the terminal (FIONREAD), and by the
    /// master.
    fn available(&self, master: bool) -> usize {
        let state = self.inner.lock();
        if master {
            state.output.len()
        } else if state.canonical() {
            state.lines.front().copied().unwrap_or(0)
        } else {
            state.ready.len()
        }
    }

    /// The terminal's `ioctl`s (and the master's: TIOCGPTN, TIOCSPTLCK,
    /// TIOCGPTPEER).
    pub fn ioctl(this: &Arc<Pty>, process: &Process, slot: usize, master: bool, request: u64, argument: u64) -> Result<u64, Errno> {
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
        const TIOCGPTN: u64 = 0x8004_5430;
        const TIOCSPTLCK: u64 = 0x4004_5431;
        const TIOCGPTLCK: u64 = 0x8004_5439;
        const TIOCGPTPEER: u64 = 0x5441;
        let me = processes::entry(slot);
        match request {
            TCGETS => put(argument, &this.inner.lock().settings).map(|()| 0),
            TCSETS | TCSETSW | TCSETSF => {
                let settings: Termios = get(argument)?;
                let mut state = this.inner.lock();
                if request == TCSETSF {
                    state.flush_input();
                }
                state.set(settings);
                Ok(0)
            }
            TCSBRK | TCSBRKP | TCXONC => Ok(0),
            TIOCOUTQ => put(argument, &0u32).map(|()| 0),
            TCFLSH => {
                let mut state = this.inner.lock();
                if argument != 1 {
                    state.flush_input();
                }
                if argument != 0 {
                    state.output.clear();
                }
                Ok(0)
            }
            TIOCGWINSZ => put(argument, &this.inner.lock().size).map(|()| 0),
            TIOCSWINSZ => {
                let size: [u16; 4] = get(argument)?;
                let changed = {
                    let mut state = this.inner.lock();
                    let changed = state.size != size;
                    state.size = size;
                    changed
                };
                if changed {
                    this.signal_foreground(SIGWINCH);
                }
                Ok(0)
            }
            TIOCSCTTY => {
                let mut state = this.inner.lock();
                state.session = me.session;
                state.foreground = me.group;
                Ok(0)
            }
            TIOCNOTTY => {
                let mut state = this.inner.lock();
                if state.session == me.session {
                    state.session = 0;
                    state.foreground = 0;
                }
                Ok(0)
            }
            TIOCGPGRP => {
                let group = this.inner.lock().foreground;
                put(argument, &(if group == 0 { me.group } else { group })).map(|()| 0)
            }
            TIOCSPGRP => {
                let group: u32 = get(argument)?;
                if !processes::group_exists(group) {
                    return Err(EPERM);
                }
                this.inner.lock().foreground = group;
                Ok(0)
            }
            TIOCGSID => {
                let session = this.inner.lock().session;
                if session == 0 {
                    return Err(ENOTTY);
                }
                put(argument, &session).map(|()| 0)
            }
            FIONREAD => put(argument, &(this.available(master) as u32)).map(|()| 0),
            TIOCGPTN if master => put(argument, &this.number).map(|()| 0),
            TIOCSPTLCK if master => {
                let lock: u32 = get(argument)?;
                this.inner.lock().locked = lock != 0;
                Ok(0)
            }
            TIOCGPTLCK if master => put(argument, &(this.inner.lock().locked as u32)).map(|()| 0),
            TIOCGPTPEER if master => {
                let file = open_slave(this)?;
                let mut files = process.files.lock();
                let fd = files.add_shared(file, 0).map_err(super::errno)?;
                files.set_close_on_exec(fd, argument & 0o2000000 != 0);
                Ok(fd)
            }
            _ => Err(if request >> 8 & 0xFF == 0x54 { EINVAL } else { ENOTTY }),
        }
    }
}

/// /dev/ptmx: a new pseudo-terminal, its master end.
pub fn open_master() -> Result<Shared, Errno> {
    let mut ptys = PTYS.lock();
    let number = ptys.iter().position(Option::is_none).ok_or(EAGAIN)?;
    let state = State {
        settings: COOKED,
        size: [24, 80, 0, 0],
        line: Vec::new(),
        ready: VecDeque::new(),
        lines: VecDeque::new(),
        output: VecDeque::new(),
        locked: true,
        master: true,
        slaves: 0,
        opened: false,
        session: 0,
        foreground: 0,
        waiting: Vec::new(),
    };
    let pty = Arc::new(Pty { number: number as u32, inner: Mutex::new(state) });
    ptys[number] = Some(pty.clone());
    Ok(crate::files::shared_with(OpenFile::PtyMaster(Master(pty)), 0))
}

fn open_slave(pty: &Arc<Pty>) -> Result<Shared, Errno> {
    let mut state = pty.inner.lock();
    if state.locked || !state.master {
        return Err(EIO);
    }
    state.slaves += 1;
    state.opened = true;
    drop(state);
    Ok(crate::files::shared_with(OpenFile::PtySlave(Slave(pty.clone())), 0))
}

/// /dev/pts/N: pseudo-terminal N's terminal, which becomes its session's
/// if the opener leads a session that has none (`setsid` first), unless it
/// says not to (O_NOCTTY).
pub fn open_terminal(number: &str, slot: usize, take: bool) -> Result<Shared, Errno> {
    let number: usize = number.parse().map_err(|_| super::ENOENT)?;
    let pty = PTYS.lock().get(number).cloned().flatten().ok_or(super::ENOENT)?;
    let file = open_slave(&pty)?;
    let me = processes::entry(slot);
    if take && me.session == me.pid {
        let mut state = pty.inner.lock();
        if state.session == 0 {
            state.session = me.session;
            state.foreground = me.group;
        }
    }
    Ok(file)
}

/// The terminal of session `session`, if it's a pseudo-terminal's (/dev/tty
/// there).
pub fn of_session(session: u32) -> Option<Shared> {
    let ptys: Vec<Arc<Pty>> = PTYS.lock().iter().flatten().cloned().collect();
    let pty = ptys.into_iter().find(|pty| {
        let state = pty.inner.lock();
        state.session == session && session != 0 && state.master
    })?;
    open_slave(&pty).ok()
}

/// The pseudo-terminals' numbers (/dev/pts).
pub fn numbers() -> Vec<String> {
    PTYS.lock().iter().flatten().map(|pty| alloc::format!("{}", pty.number)).collect()
}
