//! Threads and processes waking each other, many times over, as programs
//! built on async runtimes do (Rust's async-io and zbus, GLib's main loop):
//! a futex passed back and forth; an eventfd written to, heard by a thread
//! waiting in epoll, and armed again by another (EPOLLONESHOT, as
//! async-io's reactor works); the same with poll; and two processes
//! talking over a socket pair, each with a thread waiting in epoll and
//! another reading, answering and arming it again.
//!
//! Every wait is at most two seconds: one that runs out when what it waits
//! for has already happened is a wake-up lost, counted, and the test goes
//! on (a stall shows as a number, not a hang). Several copies run at once,
//! each in a process of its own, so threads outnumber the processors and
//! really sleep; now and then one gives way (sched_yield), to vary when.

use core::sync::atomic::{AtomicU32, AtomicU64, Ordering::SeqCst};

use super::*;

const MSG_DONTWAIT: u64 = 0x40;
const EPOLLIN: u32 = 1;
const EPOLLONESHOT: u32 = 1 << 30;
const ETIMEDOUT: i64 = 110;
const EAGAIN: i64 = 11;
/// The longest any wait here should take.
const PATIENCE_MS: u64 = 2000;

/// Gives way now and then (round `i`), to vary who runs when.
fn jiggle(i: u32) {
    if i.wrapping_mul(2_654_435_761) >> 30 == 0 {
        sys(SCHED_YIELD, &[]);
    }
}

fn futex_wait(word: &AtomicU32, was: u32, ms: u64) -> i64 {
    let time = [ms / 1000, ms % 1000 * 1_000_000];
    sys(FUTEX, &[word.as_ptr() as u64, 0x80, was as u64, time.as_ptr() as u64])
}

fn futex_wake(word: &AtomicU32) {
    sys(FUTEX, &[word.as_ptr() as u64, 0x81, i32::MAX as u64]);
}

/// Waits for `word` to reach `want` (or pass it): false if it didn't in
/// time. A wait that runs out though the word had changed counts in
/// `lost`.
fn wait_until(word: &AtomicU32, want: u32, lost: &AtomicU32) -> bool {
    loop {
        let now = word.load(SeqCst);
        if now >= want {
            return true;
        }
        if futex_wait(word, now, PATIENCE_MS) == -ETIMEDOUT {
            if word.load(SeqCst) != now {
                lost.fetch_add(1, SeqCst);
                continue;
            }
            return false;
        }
    }
}

fn epoll_add(epfd: i64, fd: i64, events: u32, op: u64) -> i64 {
    let mut event = [0u8; 12];
    event[0..4].copy_from_slice(&events.to_le_bytes());
    event[4..12].copy_from_slice(&(fd as u64).to_le_bytes());
    sys(EPOLL_CTL, &[epfd as u64, op, fd as u64, event.as_ptr() as u64])
}

fn epoll_wait_one(epfd: i64, ms: u64) -> i64 {
    let mut events = [0u8; 12];
    sys(EPOLL_WAIT, &[epfd as u64, events.as_mut_ptr() as u64, 1, ms])
}

// 1. A futex passed back and forth between two threads.

static TURN: AtomicU32 = AtomicU32::new(0);
static PING_LOST: AtomicU32 = AtomicU32::new(0);
static PING_STUCK: AtomicU32 = AtomicU32::new(0);
static ROUNDS: AtomicU64 = AtomicU64::new(0);

extern "C" fn ponger(_: u64) {
    let rounds = ROUNDS.load(SeqCst) as u32;
    for i in 0..rounds {
        if !wait_until(&TURN, 2 * i + 1, &PING_LOST) {
            PING_STUCK.fetch_add(1, SeqCst);
            return;
        }
        jiggle(i);
        TURN.store(2 * i + 2, SeqCst);
        futex_wake(&TURN);
    }
}

fn futex_ping_pong(rounds: u32) {
    TURN.store(0, SeqCst);
    ROUNDS.store(rounds as u64, SeqCst);
    let started = now_ms();
    let mut tid = 0u32;
    spawn(ponger, 0, stack(), &raw mut tid);
    let mut done = 0;
    for i in 0..rounds {
        TURN.store(2 * i + 1, SeqCst);
        futex_wake(&TURN);
        if !wait_until(&TURN, 2 * i + 2, &PING_LOST) {
            PING_STUCK.fetch_add(1, SeqCst);
            break;
        }
        done += 1;
    }
    join(&raw mut tid);
    let (lost, stuck) = (PING_LOST.load(SeqCst), PING_STUCK.load(SeqCst));
    check(done == rounds && lost == 0 && stuck == 0, format_args!("wake-ups: a futex between two threads, {done} of {rounds} rounds in {} ms; lost {lost}, stuck {stuck}", now_ms() - started));
}

// 2 and 3. An eventfd written to by one thread, heard by another waiting
// in epoll (or poll), and armed again by a third.

static EFD: AtomicU64 = AtomicU64::new(0);
static EPFD: AtomicU64 = AtomicU64::new(0);
/// Written, heard (by the waiting thread), taken (read and armed again).
static WRITTEN: AtomicU32 = AtomicU32::new(0);
static HEARD: AtomicU32 = AtomicU32::new(0);
static TAKEN: AtomicU32 = AtomicU32::new(0);
static EVENT_LOST: AtomicU32 = AtomicU32::new(0);
static STOP: AtomicU32 = AtomicU32::new(0);
/// Whether the waiting thread uses poll (else epoll).
static WITH_POLL: AtomicU32 = AtomicU32::new(0);

/// Waits, and says when something's ready; a wait that runs out while
/// something's written and not heard counts as lost.
extern "C" fn reactor(_: u64) {
    let (efd, epfd) = (EFD.load(SeqCst) as i64, EPFD.load(SeqCst) as i64);
    while STOP.load(SeqCst) == 0 {
        let heard_before = HEARD.load(SeqCst);
        let taken = TAKEN.load(SeqCst);
        let written = WRITTEN.load(SeqCst);
        let ready = if WITH_POLL.load(SeqCst) != 0 {
            let mut fds = [efd as u32, 1];
            sys(POLL, &[fds.as_mut_ptr() as u64, 1, PATIENCE_MS])
        } else {
            epoll_wait_one(epfd, PATIENCE_MS)
        };
        if ready > 0 {
            HEARD.store(heard_before + 1, SeqCst);
            futex_wake(&HEARD);
            // (Polled, it's taken before it's waited on again.)
            if WITH_POLL.load(SeqCst) != 0 {
                wait_until(&TAKEN, taken + 1, &EVENT_LOST);
            }
        } else if ready == 0 && written > taken && STOP.load(SeqCst) == 0 {
            EVENT_LOST.fetch_add(1, SeqCst);
        }
    }
}

/// Takes what was written, once heard, and arms the eventfd again.
extern "C" fn taker(_: u64) {
    let (efd, epfd) = (EFD.load(SeqCst) as i64, EPFD.load(SeqCst) as i64);
    let mut heard = 0;
    while STOP.load(SeqCst) == 0 {
        if !wait_until(&HEARD, heard + 1, &EVENT_LOST) {
            continue;
        }
        heard = HEARD.load(SeqCst);
        let mut count = 0u64;
        while sys(READ, &[efd as u64, &raw mut count as u64, 8]) == 8 {}
        if WITH_POLL.load(SeqCst) == 0 {
            epoll_add(epfd, efd, EPOLLIN | EPOLLONESHOT, 3);
        }
        TAKEN.fetch_add(1, SeqCst);
        futex_wake(&TAKEN);
    }
}

fn eventfd_rounds(rounds: u32, with_poll: bool) {
    let efd = sys(EVENTFD2, &[0, 0o4000 | 0o2000000]);
    let epfd = sys(EPOLL_CREATE1, &[0]);
    epoll_add(epfd, efd, EPOLLIN | EPOLLONESHOT, 1);
    EFD.store(efd as u64, SeqCst);
    EPFD.store(epfd as u64, SeqCst);
    for word in [&WRITTEN, &HEARD, &TAKEN, &EVENT_LOST, &STOP] {
        word.store(0, SeqCst);
    }
    WITH_POLL.store(with_poll as u32, SeqCst);
    let started = now_ms();
    let mut tids = [0u32; 2];
    spawn(reactor, 0, stack(), &raw mut tids[0]);
    spawn(taker, 0, stack(), &raw mut tids[1]);
    let mut done = 0;
    for i in 0..rounds {
        jiggle(i);
        WRITTEN.store(i + 1, SeqCst);
        sys(WRITE, &[efd as u64, (&1u64 as *const u64) as u64, 8]);
        if !wait_until(&TAKEN, i + 1, &EVENT_LOST) {
            break;
        }
        done += 1;
    }
    STOP.store(1, SeqCst);
    // (The others look at STOP within their next wait.)
    sys(WRITE, &[efd as u64, (&1u64 as *const u64) as u64, 8]);
    futex_wake(&HEARD);
    futex_wake(&TAKEN);
    join(&raw mut tids[0]);
    join(&raw mut tids[1]);
    sys(CLOSE, &[efd as u64]);
    sys(CLOSE, &[epfd as u64]);
    let lost = EVENT_LOST.load(SeqCst);
    let how = if with_poll { "poll" } else { "epoll, armed again by another thread" };
    check(done == rounds && lost == 0, format_args!("wake-ups: an eventfd heard by a thread in {how}, {done} of {rounds} rounds in {} ms; lost {lost}", now_ms() - started));
}

// 4. Two processes over a socket pair, each with a thread waiting in epoll
// and another reading, answering and arming it again (as zbus works).

static SOCKET: AtomicU64 = AtomicU64::new(0);
static ARRIVED: AtomicU32 = AtomicU32::new(0);
static TALK_LOST: AtomicU32 = AtomicU32::new(0);
static TALK_DONE: AtomicU32 = AtomicU32::new(0);

extern "C" fn talk_reactor(_: u64) {
    let epfd = EPFD.load(SeqCst) as i64;
    while TALK_DONE.load(SeqCst) == 0 {
        if epoll_wait_one(epfd, PATIENCE_MS) > 0 {
            ARRIVED.fetch_add(1, SeqCst);
            futex_wake(&ARRIVED);
        }
    }
}

/// One side: reads what arrives (until EAGAIN), arms the socket again,
/// and answers each message (the first side starts, and sends the next
/// once answered): how many it got, and how many wake-ups were lost.
fn talk_side(socket: i64, rounds: u32, first: bool) -> (u32, u32) {
    let epfd = sys(EPOLL_CREATE1, &[0]);
    epoll_add(epfd, socket, EPOLLIN | EPOLLONESHOT, 1);
    EPFD.store(epfd as u64, SeqCst);
    SOCKET.store(socket as u64, SeqCst);
    for word in [&ARRIVED, &TALK_LOST, &TALK_DONE] {
        word.store(0, SeqCst);
    }
    let mut tid = 0u32;
    spawn(talk_reactor, 0, stack(), &raw mut tid);
    let send = |n: u64| sys(SENDTO, &[socket as u64, (&n as *const u64) as u64, 8, 0, 0, 0]);
    if first {
        send(0);
    }
    let mut got = 0u32;
    let mut seen = 0;
    while got < rounds {
        let arrived = ARRIVED.load(SeqCst);
        let heard = arrived > seen || futex_wait(&ARRIVED, arrived, PATIENCE_MS) != -ETIMEDOUT || ARRIVED.load(SeqCst) != arrived;
        seen = ARRIVED.load(SeqCst);
        let mut buffer = [0u8; 256];
        let mut any = false;
        loop {
            let read = sys(RECVFROM, &[socket as u64, buffer.as_mut_ptr() as u64, buffer.len() as u64, MSG_DONTWAIT, 0, 0]);
            if read == -EAGAIN || read <= 0 {
                break;
            }
            any = true;
            for _ in 0..read / 8 {
                got += 1;
                jiggle(got);
                if got < rounds || !first {
                    send(got as u64);
                }
            }
        }
        // Something was there, and nobody said so: a wake-up lost.
        if any && !heard {
            TALK_LOST.fetch_add(1, SeqCst);
        }
        epoll_add(epfd, socket, EPOLLIN | EPOLLONESHOT, 3);
        if !any && !heard {
            break;
        }
    }
    TALK_DONE.store(1, SeqCst);
    join(&raw mut tid);
    sys(CLOSE, &[epfd as u64]);
    (got, TALK_LOST.load(SeqCst))
}

fn socket_talk(rounds: u32) {
    let mut ends = [0i32; 2];
    sys(SOCKETPAIR, &[1, 1, 0, ends.as_mut_ptr() as u64]);
    let started = now_ms();
    let child = fork_with(|| {
        sys(CLOSE, &[ends[0] as u64]);
        let (got, lost) = talk_side(ends[1] as i64, rounds, false);
        // (What it got, and lost, as its exit code says.)
        (got == rounds) as u64 | (lost.min(127) as u64) << 1
    });
    sys(CLOSE, &[ends[1] as u64]);
    let (got, lost) = talk_side(ends[0] as i64, rounds, true);
    sys(CLOSE, &[ends[0] as u64]);
    let (_, status) = wait(child);
    let code = (status >> 8) & 0xFF;
    let (child_ok, child_lost) = (code & 1 == 1, code >> 1);
    check(got == rounds && child_ok && lost == 0 && child_lost == 0, format_args!("wake-ups: two processes over a socket pair, each with an epoll thread and a reader, {got} of {rounds} answers in {} ms; lost {lost} and {child_lost}", now_ms() - started));
}

/// All of them, `rounds` times each, in `copies` processes at once.
pub fn run(rounds: u32, copies: u32) {
    let started = now_ms();
    let mut children = [0i64; 8];
    let copies = copies.clamp(1, 8) as usize;
    for child in children.iter_mut().take(copies) {
        *child = fork_with(|| {
            PING_LOST.store(0, SeqCst);
            PING_STUCK.store(0, SeqCst);
            // (What failed before isn't theirs.)
            unsafe { FAILED = false };
            futex_ping_pong(rounds);
            eventfd_rounds(rounds, false);
            eventfd_rounds(rounds, true);
            socket_talk(rounds);
            unsafe { FAILED as u64 }
        });
    }
    let mut failed = 0;
    for &child in &children[..copies] {
        let (_, status) = wait(child);
        failed += (status != 0) as u32;
    }
    check(failed == 0, format_args!("wake-ups: {copies} copies at once, {rounds} rounds each, in {} ms: {failed} failed", now_ms() - started));
}
