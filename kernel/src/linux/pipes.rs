//! Pipes between Linux programs (`pipe`): what one writes, another reads,
//! through up to 64 KiB held in the kernel, while both run. A reader waits
//! for something to read, or for the writing end to close (the end); a
//! writer waits for room, or is told EPIPE (and sent SIGPIPE) once the
//! reading end has closed.
//!
//! Also waiting for any of several files to be ready (`poll`, `select`):
//! pipes, the terminal, and files (always ready).

use alloc::collections::VecDeque;
use alloc::sync::Arc;
use alloc::vec::Vec;

use crate::sync::Mutex;
use super::signals::{self, SIGPIPE};
use super::{EAGAIN, EBADF, EFAULT, EINTR, EINVAL, EPIPE, ERESTART, Errno, get, processes, put, terminal};
use crate::files::{OpenFile, Shared};
use crate::process::Process;
use crate::scheduler::{self, ThreadId};
use crate::{interrupts, time};

/// How much a pipe holds before a writer waits.
const SIZE: usize = 64 * 1024;
/// Writes up to this big go in whole, never mixed with another's.
const ATOMIC: usize = 4096;

pub struct Pipe {
    inner: Mutex<Inner>,
}

struct Inner {
    data: VecDeque<u8>,
    /// Whether the reading and the writing ends are still open.
    reading: bool,
    writing: bool,
    /// Threads waiting for it to change.
    waiting: Vec<ThreadId>,
}

/// A pipe's reading end, and its writing end: when one closes (its last
/// descriptor, in any process), the other end hears.
pub struct PipeReader(pub Arc<Pipe>);
pub struct PipeWriter(pub Arc<Pipe>);

impl Drop for PipeReader {
    fn drop(&mut self) {
        self.0.close(true);
    }
}

impl Drop for PipeWriter {
    fn drop(&mut self) {
        self.0.close(false);
    }
}

impl Inner {
    /// Notes the running thread as waiting for the pipe to change.
    fn wait(&mut self) {
        let me = scheduler::current();
        if !self.waiting.contains(&me) {
            self.waiting.push(me);
        }
    }
}

fn wake(waiting: Vec<ThreadId>) {
    for thread in waiting {
        scheduler::wake(thread);
    }
}

impl Pipe {
    pub fn new() -> Arc<Pipe> {
        Arc::new(Pipe { inner: Mutex::new(Inner { data: VecDeque::new(), reading: true, writing: true, waiting: Vec::new() }) })
    }

    fn close(&self, reading_end: bool) {
        let mut inner = self.inner.lock();
        if reading_end {
            inner.reading = false;
            inner.data = VecDeque::new();
        } else {
            inner.writing = false;
        }
        let waiting = core::mem::take(&mut inner.waiting);
        drop(inner);
        wake(waiting);
    }

    /// Notes the running thread as waiting for the pipe to change.
    pub fn watch(&self) {
        self.inner.lock().wait();
    }

    /// Reads into `buffer`: what's there, or waits for something (0 at the
    /// end: the writing end closed).
    pub fn read(&self, buffer: &mut [u8], nonblocking: bool, slot: usize) -> Result<usize, Errno> {
        let len = buffer.len();
        let mut copy = |at: usize, piece: &[u8]| {
            buffer[at..at + piece.len()].copy_from_slice(piece);
            true
        };
        self.read_with(len, nonblocking, slot, &mut copy)
    }

    /// Reads up to `len` bytes, as `read`, handing them to `copy` a piece
    /// at a time (where in what's read it goes, and the bytes), which says
    /// whether it could put it in place (into a program's memory, which may
    /// be gone). What it couldn't stays in the pipe; EFAULT if that's all.
    pub fn read_with(&self, len: usize, nonblocking: bool, slot: usize, copy: &mut dyn FnMut(usize, &[u8]) -> bool) -> Result<usize, Errno> {
        if len == 0 {
            return Ok(0);
        }
        loop {
            {
                let mut inner = self.inner.lock();
                if !inner.data.is_empty() {
                    let count = len.min(inner.data.len());
                    let (first, second) = inner.data.as_slices();
                    let first = &first[..count.min(first.len())];
                    let second = &second[..count - first.len()];
                    let taken = if !copy(0, first) {
                        0
                    } else if second.is_empty() || copy(first.len(), second) {
                        count
                    } else {
                        first.len()
                    };
                    if taken == 0 {
                        return Err(EFAULT);
                    }
                    inner.data.drain(..taken);
                    let waiting = core::mem::take(&mut inner.waiting);
                    drop(inner);
                    wake(waiting);
                    return Ok(taken);
                }
                if !inner.writing {
                    return Ok(0);
                }
                if nonblocking {
                    return Err(EAGAIN);
                }
                // Waiting, said under the lock: a writer from now on wakes it.
                inner.wait();
            }
            if signals::interrupted(slot) {
                return Err(ERESTART);
            }
            if scheduler::should_stop() {
                return Ok(0);
            }
            scheduler::block_for(None);
        }
    }

    /// Writes `len` bytes, waiting for room as it's read; EPIPE (and
    /// SIGPIPE) if nobody reads it any more. `copy` puts them into the pipe
    /// a piece at a time as room comes (where in what's written the piece
    /// starts, and where it goes), saying whether it could (from a
    /// program's memory, which may be gone). If it couldn't, what went
    /// before counts; EFAULT if nothing did.
    pub fn write_with(&self, len: usize, nonblocking: bool, slot: usize, copy: &mut dyn FnMut(usize, &mut [u8]) -> bool) -> Result<usize, Errno> {
        let mut done = 0;
        loop {
            {
                let mut inner = self.inner.lock();
                if !inner.reading {
                    drop(inner);
                    let pid = processes::entry(slot).pid;
                    let _ = processes::send(processes::Target::Pid(pid), SIGPIPE);
                    return if done > 0 { Ok(done) } else { Err(EPIPE) };
                }
                let room = SIZE - inner.data.len();
                let left = len - done;
                // A small write goes in whole or waits.
                if room > 0 && (left > ATOMIC || room >= left) {
                    let count = room.min(left);
                    let at = inner.data.len();
                    inner.data.resize(at + count, 0);
                    // The new bytes, at the end: in the deque's second
                    // stretch, or the end of its first and all its second.
                    let (first, second) = inner.data.as_mut_slices();
                    let copied = if at >= first.len() {
                        copy(done, &mut second[at - first.len()..])
                    } else {
                        let split = first.len() - at;
                        copy(done, &mut first[at..]) && (second.is_empty() || copy(done + split, second))
                    };
                    if !copied {
                        inner.data.truncate(at);
                        return if done > 0 { Ok(done) } else { Err(EFAULT) };
                    }
                    done += count;
                    let waiting = core::mem::take(&mut inner.waiting);
                    drop(inner);
                    wake(waiting);
                    if done == len {
                        return Ok(done);
                    }
                    continue;
                }
                if nonblocking {
                    return if done > 0 { Ok(done) } else { Err(EAGAIN) };
                }
                inner.wait();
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

    /// Writes what fits now, without waiting or a signal (for the kernel,
    /// writing to a program): how much went; EPIPE if nobody reads it.
    pub fn try_write(&self, data: &[u8]) -> Result<usize, Errno> {
        let mut inner = self.inner.lock();
        if !inner.reading {
            return Err(EPIPE);
        }
        let count = (SIZE - inner.data.len()).min(data.len());
        inner.data.extend(&data[..count]);
        let waiting = core::mem::take(&mut inner.waiting);
        drop(inner);
        wake(waiting);
        Ok(count)
    }

    /// What a reader may take without waiting.
    pub fn available(&self) -> usize {
        self.inner.lock().data.len()
    }

    /// Readable now: something's there, or it has ended. And whether the
    /// writing end is gone.
    pub(super) fn readable(&self) -> (bool, bool) {
        let inner = self.inner.lock();
        (!inner.data.is_empty() || !inner.writing, !inner.writing)
    }

    /// Writable now: there's room, or nobody reads (a write fails at once).
    /// And whether the reading end is gone.
    pub(super) fn writable(&self) -> (bool, bool) {
        let inner = self.inner.lock();
        (inner.data.len() < SIZE || !inner.reading, !inner.reading)
    }
}

/// What an open file is ready for now: reading, writing, and whether its
/// other end has gone (a pipe's, a socket's).
pub(super) fn readiness(file: &Shared) -> (bool, bool, bool) {
    let pipe = match &*file.lock() {
        OpenFile::PipeIn(reader) => Some((reader.0.clone(), true)),
        OpenFile::PipeOut(writer) => Some((writer.0.clone(), false)),
        OpenFile::Keyboard | OpenFile::Screen => None,
        OpenFile::Socket(socket) => return super::sockets::readiness(socket),
        OpenFile::Counter(counter) => {
            let (readable, writable) = counter.readiness();
            return (readable, writable, false);
        }
        OpenFile::Timer(timer) => return (timer.readiness().0, false, false),
        OpenFile::Watcher(watcher) => return (watcher.ready(), false, false),
        OpenFile::Epoll(epoll) => return (super::events::epoll_ready(epoll), false, false),
        OpenFile::PtyMaster(master) => return master.0.master_readiness(),
        OpenFile::PtySlave(slave) => return slave.0.slave_readiness(),
        OpenFile::SoundPcm(pcm) => return pcm.readiness(),
        // (A sound card's control device: no events to read.)
        OpenFile::SoundControl => return (false, true, false),
        OpenFile::RenderNode(_) => return (false, false, false),
        _ => return (true, true, false),
    };
    match pipe {
        Some((pipe, true)) => {
            let (readable, ended) = pipe.readable();
            (readable, false, ended)
        }
        Some((pipe, false)) => {
            let (writable, gone) = pipe.writable();
            (false, writable, gone)
        }
        None => (terminal::readable(), true, false),
    }
}

/// What a wait notes as it goes: the earliest a timer watched goes off (in
/// timer ticks), to wake then.
#[derive(Default)]
pub struct Waiting {
    pub wake_at: Option<u64>,
}

/// Notes the running thread as waiting for `file` to change. Returns
/// whether it's the terminal (waiting for a key).
pub(super) fn watch(file: &Shared, waiting: &mut Waiting) -> bool {
    let pipe = match &*file.lock() {
        OpenFile::Counter(counter) => {
            counter.watch();
            None
        }
        OpenFile::Watcher(watcher) => {
            watcher.wait();
            None
        }
        OpenFile::Timer(timer) => {
            if let Some(at) = timer.watch() {
                waiting.wake_at = Some(waiting.wake_at.map_or(at, |was| was.min(at)));
            }
            None
        }
        OpenFile::Epoll(epoll) => {
            super::events::epoll_watch(epoll, waiting);
            None
        }
        OpenFile::PtyMaster(super::pty::Master(pty)) | OpenFile::PtySlave(super::pty::Slave(pty)) => {
            pty.watch();
            None
        }
        OpenFile::PipeIn(reader) => Some(reader.0.clone()),
        OpenFile::PipeOut(writer) => Some(writer.0.clone()),
        OpenFile::Keyboard | OpenFile::Screen => {
            terminal::watch();
            return true;
        }
        OpenFile::Socket(socket) => {
            super::sockets::watch(socket);
            None
        }
        OpenFile::SoundPcm(pcm) => {
            pcm.watch(waiting);
            None
        }
        _ => None,
    };
    if let Some(pipe) = pipe {
        pipe.watch();
    }
    false
}

/// The tick a wait of so many nanoseconds (if given) ends at: not before
/// they've passed.
pub fn deadline(wait: Option<u64>) -> Option<u64> {
    wait.map(time::tick_after)
}

/// Waits until `check` finds something ready (returning how many), the
/// time runs out (0), or a signal comes (EINTR). `check` is given a
/// `Waiting` when it's to note the thread as waiting on each file instead
/// (then it returns whether one is the terminal: the cursor shows while it
/// waits).
pub(super) fn wait_for(slot: usize, until: Option<u64>, mut check: impl FnMut(Option<&mut Waiting>) -> Result<u64, Errno>) -> Result<u64, Errno> {
    loop {
        // Waiting is said first, then each file looked at: whatever changes
        // after it's looked at then ends the wait at once.
        let mut waiting = Waiting::default();
        let typing = check(Some(&mut waiting))? > 0;
        let ready = check(None)?;
        let out_of_time = until.is_some_and(|until| until <= interrupts::ticks());
        if ready > 0 || out_of_time {
            return Ok(ready);
        }
        if signals::interrupted(slot) {
            return Err(EINTR);
        }
        if scheduler::should_stop() {
            return Ok(0);
        }
        if typing {
            crate::console::show_cursor(true);
        }
        // (Or when a timer watched goes off.)
        let wake = match (until, waiting.wake_at) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        };
        scheduler::block_for(wake);
        if typing {
            crate::console::show_cursor(false);
        }
    }
}

const POLLIN: u16 = 0x1;
const POLLOUT: u16 = 0x4;
const POLLERR: u16 = 0x8;
const POLLHUP: u16 = 0x10;
const POLLNVAL: u16 = 0x20;
const POLLRDNORM: u16 = 0x40;
const POLLWRNORM: u16 = 0x100;

/// `poll`: waits for any of `count` descriptors (Linux's `pollfd`s at
/// `address`) to be ready as each asks, for up to `wait` nanoseconds.
pub fn poll(process: &Process, slot: usize, address: u64, count: u64, wait: Option<u64>) -> Result<u64, Errno> {
    if count > crate::files::MAX_OPEN as u64 * 4 {
        return Err(EINVAL);
    }
    let until = deadline(wait);
    wait_for(slot, until, |mut waiting| {
        let watching = waiting.is_some();
        let mut ready = 0;
        for i in 0..count {
            let at = address + i * 8;
            let [fd, events]: [u32; 2] = get(at)?;
            let events = events as u16;
            let mut revents = 0;
            if (fd as i32) >= 0 {
                let file = process.files.lock().get(fd as u64);
                match file {
                    Err(_) => revents = POLLNVAL,
                    Ok(file) if watching => ready += waiting.as_deref_mut().is_some_and(|waiting| watch(&file, waiting)) as u64,
                    Ok(file) => {
                        let (readable, writable, hung_up) = readiness(&file);
                        if readable {
                            revents |= events & (POLLIN | POLLRDNORM);
                        }
                        if writable {
                            revents |= events & (POLLOUT | POLLWRNORM);
                        }
                        if hung_up {
                            revents |= if events & (POLLOUT | POLLWRNORM) != 0 { POLLERR } else { POLLHUP };
                        }
                    }
                }
            }
            if !watching {
                put(at + 6, &revents)?;
                ready += (revents != 0) as u64;
            }
            // (While watching, `ready` counts the terminal.)
        }
        Ok(ready)
    })
}

/// `select`: waits for any of the descriptors below `count` in the sets at
/// `read`, `write` and `except` (bits in 64-bit words; any may be absent)
/// to be ready, for up to `wait` nanoseconds, then leaves just the ready
/// ones in the sets.
pub fn select(process: &Process, slot: usize, count: u64, read: u64, write: u64, except: u64, wait: Option<u64>) -> Result<u64, Errno> {
    if count > 1024 {
        return Err(EINVAL);
    }
    let words = count.div_ceil(64) as usize;
    let load = |address: u64| -> Result<Vec<u64>, Errno> {
        (0..words).map(|i| if address == 0 { Ok(0) } else { get::<u64>(address + i as u64 * 8) }).collect()
    };
    let (asked_read, asked_write) = (load(read)?, load(write)?);
    let files: Vec<Option<Shared>> = {
        let table = process.files.lock();
        (0..count).map(|fd| table.get(fd).ok()).collect()
    };
    for fd in 0..count as usize {
        let asked = (asked_read[fd / 64] | asked_write[fd / 64]) & (1 << (fd % 64)) != 0;
        if asked && files[fd].is_none() {
            return Err(EBADF);
        }
    }
    let until = deadline(wait);
    let mut found = (alloc::vec![0u64; words], alloc::vec![0u64; words]);
    let ready = wait_for(slot, until, |mut waiting| {
        let mut ready = 0;
        for (fd, file) in files.iter().enumerate() {
            let Some(file) = file else { continue };
            let (wants_read, wants_write) = (asked_read[fd / 64] & (1 << (fd % 64)) != 0, asked_write[fd / 64] & (1 << (fd % 64)) != 0);
            if !wants_read && !wants_write {
                continue;
            }
            if let Some(waiting) = waiting.as_deref_mut() {
                ready += watch(file, waiting) as u64;
                continue;
            }
            let (readable, writable, hung_up) = readiness(file);
            if wants_read && (readable || hung_up) {
                found.0[fd / 64] |= 1 << (fd % 64);
                ready += 1;
            }
            if wants_write && (writable || hung_up) {
                found.1[fd / 64] |= 1 << (fd % 64);
                ready += 1;
            }
        }
        Ok(ready)
    })?;
    let store = |address: u64, set: &[u64]| -> Result<(), Errno> {
        if address != 0 {
            for (i, word) in set.iter().enumerate() {
                put(address + i as u64 * 8, word)?;
            }
        }
        Ok(())
    };
    store(read, &found.0)?;
    store(write, &found.1)?;
    store(except, &alloc::vec![0u64; words])?;
    Ok(ready)
}
