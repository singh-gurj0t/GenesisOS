//! Waiting Linux's newer ways: on many files at once, with a set kept in
//! the kernel (epoll: `epoll_create1`, `epoll_ctl`, `epoll_wait`), as most
//! programs' event loops do; and files that are only for waiting on: a
//! counter (`eventfd`), and a timer (`timerfd`).
//!
//! An epoll set notes which descriptors to watch and for what, and when
//! waited on, looks at each as `poll` does (see pipes.rs), sleeping until
//! one changes. It doesn't keep the files open: one closed is let go of, as
//! on Linux. Edge-triggered watching (EPOLLET) reports a file when it
//! becomes ready, not again while it stays so.

use alloc::collections::BTreeMap;
use alloc::sync::{Arc, Weak};
use alloc::vec::Vec;

use crate::sync::Mutex;
use super::pipes::{self, Waiting};
use super::{EAGAIN, EBADF, EEXIST, EINTR, EINVAL, ENOENT, EPERM, ERESTART, Errno, get, put, signals};
use crate::files::{Cell, OpenFile, Shared};
use crate::interrupts;
use crate::process::Process;
use crate::scheduler::{self, ThreadId};

const EPOLLIN: u32 = 0x1;
const EPOLLPRI: u32 = 0x2;
const EPOLLOUT: u32 = 0x4;
const EPOLLHUP: u32 = 0x10;
const EPOLLRDNORM: u32 = 0x40;
const EPOLLWRNORM: u32 = 0x100;
const EPOLLRDHUP: u32 = 0x2000;
const EPOLLONESHOT: u32 = 1 << 30;
const EPOLLET: u32 = 1 << 31;

/// The most events one `epoll_wait` hands back, and descriptors one set
/// watches.
const MAX_EVENTS: u64 = 1024;
const MAX_WATCHED: usize = 4096;

/// What an epoll set watches.
pub struct Epoll {
    watched: Mutex<BTreeMap<u64, Watched>>,
    /// The threads waiting in it: what's added or changed is looked at
    /// again (a file armed again while another thread waits, as an async
    /// runtime does, may be ready already).
    sleepers: Mutex<Vec<ThreadId>>,
}

struct Watched {
    file: Weak<Cell>,
    /// What for (EPOLLIN, EPOLLOUT, ... and how: EPOLLET, EPOLLONESHOT),
    /// and the program's word to hand back with it.
    events: u32,
    data: u64,
    /// Reported once (EPOLLONESHOT), until changed again.
    disabled: bool,
    /// What it was ready for when last looked at (for EPOLLET).
    was: u32,
}

/// `epoll_create1`: a new, empty set.
pub fn create(process: &Process, flags: u64) -> Result<u64, Errno> {
    const EPOLL_CLOEXEC: u64 = 0o2000000;
    if flags & !EPOLL_CLOEXEC != 0 {
        return Err(EINVAL);
    }
    let epoll = Arc::new(Epoll { watched: Mutex::new(BTreeMap::new()), sleepers: Mutex::new(Vec::new()) });
    let mut files = process.files.lock();
    let fd = files.add(OpenFile::Epoll(epoll)).map_err(super::errno)?;
    files.set_close_on_exec(fd, flags & EPOLL_CLOEXEC != 0);
    Ok(fd)
}

fn epoll_of(process: &Process, fd: u64) -> Result<Arc<Epoll>, Errno> {
    let file = process.files.lock().get(fd).map_err(|_| EBADF)?;
    match &*file.lock() {
        OpenFile::Epoll(epoll) => Ok(epoll.clone()),
        _ => Err(EINVAL),
    }
}

/// `epoll_ctl`: watches descriptor `fd` (1, EPOLL_CTL_ADD), stops (2,
/// DEL), or changes what for (3, MOD); `event` is an `epoll_event` (its
/// events and data, packed: 12 bytes).
pub fn control(process: &Process, epfd: u64, op: u64, fd: u64, event: u64) -> Result<u64, Errno> {
    let epoll = epoll_of(process, epfd)?;
    let file = process.files.lock().get(fd).map_err(|_| EBADF)?;
    let pollable = match &*file.lock() {
        // Files on a drive are always ready: Linux won't watch them.
        OpenFile::Reading { .. } | OpenFile::Writing(_) | OpenFile::Editing { .. } | OpenFile::Folder { .. } => false,
        OpenFile::Epoll(other) => !Arc::ptr_eq(other, &epoll),
        _ => true,
    };
    if !pollable {
        return Err(if fd == epfd { EINVAL } else { EPERM });
    }
    let read_event = || -> Result<(u32, u64), Errno> {
        let raw: [u8; 12] = get(event)?;
        Ok((u32::from_le_bytes(raw[0..4].try_into().unwrap()), u64::from_le_bytes(raw[4..12].try_into().unwrap())))
    };
    let mut watched = epoll.watched.lock();
    // (One whose file has gone since is as good as not there.)
    if watched.get(&fd).is_some_and(|w| w.file.upgrade().is_none_or(|f| !Arc::ptr_eq(&f, &file))) {
        watched.remove(&fd);
    }
    match op {
        1 => {
            if watched.contains_key(&fd) {
                return Err(EEXIST);
            }
            if watched.len() >= MAX_WATCHED {
                return Err(super::ENOSPC);
            }
            let (events, data) = read_event()?;
            watched.insert(fd, Watched { file: Arc::downgrade(&file), events, data, disabled: false, was: 0 });
        }
        2 => {
            watched.remove(&fd).ok_or(ENOENT)?;
        }
        3 => {
            let (events, data) = read_event()?;
            let entry = watched.get_mut(&fd).ok_or(ENOENT)?;
            (entry.events, entry.data, entry.disabled, entry.was) = (events, data, false, 0);
        }
        _ => return Err(EINVAL),
    }
    drop(watched);
    // Those waiting look again (at what's added, or armed again).
    if op != 2 {
        for &thread in epoll.sleepers.lock().iter() {
            scheduler::wake(thread);
        }
    }
    Ok(0)
}

/// `epoll_wait` (and `epoll_pwait`): waits up to `ms` (forever if none)
/// for any watched descriptor to be ready, and puts up to `most` events
/// (each 12 bytes: what it's ready for, and its data) at `address`.
pub fn wait(process: &Process, slot: usize, epfd: u64, address: u64, most: u64, ms: Option<u64>) -> Result<u64, Errno> {
    if most == 0 || most > MAX_EVENTS {
        return Err(EINVAL);
    }
    let epoll = epoll_of(process, epfd)?;
    let until = pipes::deadline(ms);
    let mut found: Vec<(u32, u64)> = Vec::new();
    let me = scheduler::current();
    let waited = pipes::wait_for(slot, until, |mut waiting| {
        if waiting.is_some() {
            let mut sleepers = epoll.sleepers.lock();
            if !sleepers.contains(&me) {
                sleepers.push(me);
            }
        }
        let mut watched = epoll.watched.lock();
        watched.retain(|_, w| w.file.strong_count() > 0);
        let mut terminal = 0;
        found.clear();
        for entry in watched.values_mut() {
            let Some(file) = entry.file.upgrade() else { continue };
            if let Some(waiting) = waiting.as_deref_mut() {
                terminal += pipes::watch(&file, waiting) as u64;
                continue;
            }
            if entry.disabled || found.len() as u64 >= most {
                continue;
            }
            let (readable, writable, hung_up) = pipes::readiness(&file);
            let mut ready = 0;
            if readable {
                ready |= entry.events & (EPOLLIN | EPOLLRDNORM | EPOLLPRI);
            }
            if writable {
                ready |= entry.events & (EPOLLOUT | EPOLLWRNORM);
            }
            if hung_up {
                ready |= EPOLLHUP | (entry.events & EPOLLRDHUP);
            }
            let report = if entry.events & EPOLLET != 0 { ready & !entry.was } else { ready };
            entry.was = ready;
            if report != 0 {
                found.push((report, entry.data));
                if entry.events & EPOLLONESHOT != 0 {
                    entry.disabled = true;
                }
            }
        }
        Ok(if waiting.is_some() { terminal } else { found.len() as u64 })
    });
    epoll.sleepers.lock().retain(|&thread| thread != me);
    waited?;
    for (i, &(events, data)) in found.iter().enumerate() {
        let mut raw = [0u8; 12];
        raw[0..4].copy_from_slice(&events.to_le_bytes());
        raw[4..12].copy_from_slice(&data.to_le_bytes());
        put(address + i as u64 * 12, &raw)?;
    }
    Ok(found.len() as u64)
}

/// A set is ready when one it watches is (for a set watched by another).
pub fn epoll_ready(epoll: &Epoll) -> bool {
    let watched = epoll.watched.lock();
    watched.values().any(|w| {
        !w.disabled
            && w.file.upgrade().is_some_and(|file| {
                let (readable, writable, hung_up) = pipes::readiness(&file);
                (readable && w.events & EPOLLIN != 0) || (writable && w.events & EPOLLOUT != 0) || hung_up
            })
    })
}

pub fn epoll_watch(epoll: &Epoll, waiting: &mut Waiting) {
    let files: Vec<Shared> = epoll.watched.lock().values().filter_map(|w| w.file.upgrade()).collect();
    for file in files {
        pipes::watch(&file, waiting);
    }
}

/// A counter to wait on (`eventfd`): written to, it adds; read, it gives
/// its count and goes back to 0 (as a semaphore, 1 at a time).
pub struct Counter {
    inner: Mutex<CounterState>,
}

struct CounterState {
    count: u64,
    semaphore: bool,
    waiting: Vec<ThreadId>,
}

const MAX_COUNT: u64 = u64::MAX - 1;

/// `eventfd2`: a counter starting at `initial`.
pub fn eventfd(process: &Process, initial: u64, flags: u64) -> Result<u64, Errno> {
    const EFD_SEMAPHORE: u64 = 1;
    const EFD_NONBLOCK: u64 = 0o4000;
    const EFD_CLOEXEC: u64 = 0o2000000;
    if flags & !(EFD_SEMAPHORE | EFD_NONBLOCK | EFD_CLOEXEC) != 0 {
        return Err(EINVAL);
    }
    let counter = Arc::new(Counter { inner: Mutex::new(CounterState { count: initial & 0xFFFF_FFFF, semaphore: flags & EFD_SEMAPHORE != 0, waiting: Vec::new() }) });
    let mut files = process.files.lock();
    let fd = files.add_shared(crate::files::shared_with(OpenFile::Counter(counter), (flags & EFD_NONBLOCK) as u32), 0).map_err(super::errno)?;
    files.set_close_on_exec(fd, flags & EFD_CLOEXEC != 0);
    Ok(fd)
}

fn wake(waiting: Vec<ThreadId>) {
    for thread in waiting {
        scheduler::wake(thread);
    }
}

impl Counter {
    pub fn read(&self, buffer: &mut [u8], nonblocking: bool, slot: usize) -> Result<usize, Errno> {
        if buffer.len() < 8 {
            return Err(EINVAL);
        }
        loop {
            {
                let mut inner = self.inner.lock();
                if inner.count > 0 {
                    let value = if inner.semaphore { 1 } else { inner.count };
                    inner.count -= value;
                    buffer[..8].copy_from_slice(&value.to_le_bytes());
                    let waiting = core::mem::take(&mut inner.waiting);
                    drop(inner);
                    wake(waiting);
                    return Ok(8);
                }
                if nonblocking {
                    return Err(EAGAIN);
                }
                let me = scheduler::current();
                if !inner.waiting.contains(&me) {
                    inner.waiting.push(me);
                }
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

    pub fn write(&self, data: &[u8], nonblocking: bool, slot: usize) -> Result<usize, Errno> {
        if data.len() < 8 {
            return Err(EINVAL);
        }
        let value = u64::from_le_bytes(data[..8].try_into().unwrap());
        if value == u64::MAX {
            return Err(EINVAL);
        }
        loop {
            {
                let mut inner = self.inner.lock();
                if inner.count.checked_add(value).is_some_and(|sum| sum <= MAX_COUNT) {
                    inner.count += value;
                    let waiting = core::mem::take(&mut inner.waiting);
                    drop(inner);
                    wake(waiting);
                    return Ok(8);
                }
                if nonblocking {
                    return Err(EAGAIN);
                }
                let me = scheduler::current();
                if !inner.waiting.contains(&me) {
                    inner.waiting.push(me);
                }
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

    /// Readable (it's above 0), writable (it has room for 1 more).
    pub fn readiness(&self) -> (bool, bool) {
        let inner = self.inner.lock();
        (inner.count > 0, inner.count < MAX_COUNT)
    }

    pub fn watch(&self) {
        let me = scheduler::current();
        let mut inner = self.inner.lock();
        if !inner.waiting.contains(&me) {
            inner.waiting.push(me);
        }
    }
}

/// A timer to wait on (`timerfd`): read, it gives how many times it's gone
/// off since last read, waiting for the first. Kept in timer ticks
/// (milliseconds) since Genesis started.
pub struct Timer {
    inner: Mutex<TimerState>,
    /// Its clock is the real time (else, since Genesis started).
    realtime: bool,
}

struct TimerState {
    /// When it next goes off, and every how long after (0: once).
    next: Option<u64>,
    every: u64,
    /// How many times it's gone off unread.
    expired: u64,
    /// Threads waiting on it (in epoll, poll or select): set again, it's
    /// to go off at another time, which they're woken to see.
    waiting: Vec<ThreadId>,
}

impl TimerState {
    /// Counts the times it's gone off up to `now`.
    fn catch_up(&mut self, now: u64) {
        let Some(next) = self.next else { return };
        if now < next {
            return;
        }
        match (now - next).checked_div(self.every) {
            // Every so often: how many times since, and when next.
            Some(since) => {
                let times = since + 1;
                self.expired = self.expired.saturating_add(times);
                self.next = Some(next + times * self.every);
            }
            // Once.
            None => {
                self.expired += 1;
                self.next = None;
            }
        }
    }
}

/// `timerfd_create`: a timer by `clock` (realtime, monotonic or boot
/// time), not set yet.
pub fn timerfd(process: &Process, clock: u64, flags: u64) -> Result<u64, Errno> {
    const TFD_NONBLOCK: u64 = 0o4000;
    const TFD_CLOEXEC: u64 = 0o2000000;
    if flags & !(TFD_NONBLOCK | TFD_CLOEXEC) != 0 || !matches!(clock, 0 | 1 | 7 | 8 | 9) {
        return Err(EINVAL);
    }
    let timer = Arc::new(Timer { inner: Mutex::new(TimerState { next: None, every: 0, expired: 0, waiting: Vec::new() }), realtime: matches!(clock, 0 | 8) });
    let mut files = process.files.lock();
    let fd = files.add_shared(crate::files::shared_with(OpenFile::Timer(timer), (flags & TFD_NONBLOCK) as u32), 0).map_err(super::errno)?;
    files.set_close_on_exec(fd, flags & TFD_CLOEXEC != 0);
    Ok(fd)
}

/// Milliseconds from a `timespec` (seconds, nanoseconds), rounded up.
fn ms_of([seconds, nanos]: [u64; 2]) -> u64 {
    seconds.saturating_mul(1000).saturating_add(nanos.div_ceil(1_000_000))
}

/// An `itimerspec`: every how long, and when next (each a `timespec`).
fn put_spec(at: u64, every: u64, next_in: u64) -> Result<(), Errno> {
    put(at, &[every / 1000, every % 1000 * 1_000_000, next_in / 1000, next_in % 1000 * 1_000_000])
}

impl Timer {
    /// What's left before it goes off, and every how long (ms).
    fn now_and_left(&self, inner: &mut TimerState) -> (u64, u64) {
        let now = interrupts::ticks();
        inner.catch_up(now);
        (now, inner.next.map_or(0, |next| next.saturating_sub(now).max(1)))
    }

    /// `timerfd_settime`: off after the `itimerspec` at `new` says (its
    /// time absolute, with TFD_TIMER_ABSTIME), then every so often; the
    /// old setting at `old`, if given.
    pub fn set(&self, flags: u64, new: u64, old: u64) -> Result<u64, Errno> {
        const TFD_TIMER_ABSTIME: u64 = 1;
        let [every_s, every_n, value_s, value_n]: [u64; 4] = get(new)?;
        if every_n >= 1_000_000_000 || value_n >= 1_000_000_000 {
            return Err(EINVAL);
        }
        let mut inner = self.inner.lock();
        let (now, left) = self.now_and_left(&mut inner);
        if old != 0 {
            put_spec(old, inner.every, left)?;
        }
        let value = ms_of([value_s, value_n]);
        inner.every = ms_of([every_s, every_n]);
        inner.expired = 0;
        inner.next = if value == 0 && value_n == 0 {
            None
        } else if flags & TFD_TIMER_ABSTIME != 0 {
            // By its own clock: what's left till then.
            let clock_now = if self.realtime {
                let (s, n) = super::realtime();
                ms_of([s, n])
            } else {
                now * 1000 / interrupts::TIMER_HZ
            };
            Some(now + value.saturating_sub(clock_now) * interrupts::TIMER_HZ / 1000)
        } else {
            Some(now + value * interrupts::TIMER_HZ / 1000)
        };
        // Those waiting work out when to wake again.
        let waiting = core::mem::take(&mut inner.waiting);
        drop(inner);
        wake(waiting);
        Ok(0)
    }

    /// `timerfd_gettime`.
    pub fn get_time(&self, at: u64) -> Result<u64, Errno> {
        let mut inner = self.inner.lock();
        let (_, left) = self.now_and_left(&mut inner);
        put_spec(at, inner.every, left).map(|()| 0)
    }

    pub fn read(&self, buffer: &mut [u8], nonblocking: bool, slot: usize) -> Result<usize, Errno> {
        if buffer.len() < 8 {
            return Err(EINVAL);
        }
        loop {
            let next = {
                let mut inner = self.inner.lock();
                inner.catch_up(interrupts::ticks());
                if inner.expired > 0 {
                    buffer[..8].copy_from_slice(&core::mem::take(&mut inner.expired).to_le_bytes());
                    return Ok(8);
                }
                inner.next
            };
            if nonblocking {
                return Err(EAGAIN);
            }
            if signals::interrupted(slot) {
                return Err(ERESTART);
            }
            if scheduler::should_stop() {
                return Err(EINTR);
            }
            scheduler::block_for(next);
        }
    }

    /// Readable once it's gone off; and when it next will (to wake for).
    pub fn readiness(&self) -> (bool, Option<u64>) {
        let mut inner = self.inner.lock();
        inner.catch_up(interrupts::ticks());
        (inner.expired > 0, inner.next)
    }

    /// Notes the running thread as waiting on it (it's woken if it's set
    /// again); when it next goes off, to wake then.
    pub fn watch(&self) -> Option<u64> {
        let me = scheduler::current();
        let mut inner = self.inner.lock();
        if !inner.waiting.contains(&me) {
            inner.waiting.push(me);
        }
        inner.catch_up(interrupts::ticks());
        inner.next
    }
}
