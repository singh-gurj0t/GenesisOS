//! Equal pages of several programs, which the kernel keeps once (see its
//! process/merge.rs): nobody may be able to tell, but by how much memory is
//! free. What one program writes, itself or through a system call, another
//! never sees; threads that keep writing lose nothing, however often their
//! pages are kept once meanwhile; and the memory comes back in the end.

use core::ffi::CStr;
use core::sync::atomic::{AtomicU32, AtomicU64, Ordering::SeqCst};

use super::*;

const PAGE: u64 = 4096;
const MADV_MERGEABLE: u64 = 12;

/// Private memory of `pages` pages.
fn private(pages: u64) -> u64 {
    sys(MMAP, &[0, pages * PAGE, 3, 0x22, u64::MAX, 0]) as u64
}

/// A word of memory the kernel may change the page of at any time.
fn word(at: u64) -> &'static AtomicU64 {
    unsafe { &*(at as *const AtomicU64) }
}

/// Asks the kernel to look for equal pages soon.
fn look_soon(at: u64, pages: u64) -> i64 {
    sys(MADVISE, &[at, pages * PAGE, MADV_MERGEABLE])
}

/// One of the numbers in /sys/kernel/mm/ksm.
fn number(path: &CStr) -> u64 {
    let fd = sys(OPEN, &[path.as_ptr() as u64, 0, 0]);
    let mut text = [0u8; 32];
    let got = sys(READ, &[fd as u64, text.as_mut_ptr() as u64, 32]).max(0) as usize;
    sys(CLOSE, &[fd as u64]);
    core::str::from_utf8(&text[..got]).ok().and_then(|text| text.trim().parse().ok()).unwrap_or(0)
}

/// How many pages more there would be, but for those kept once.
fn saved() -> u64 {
    number(c"/sys/kernel/mm/ksm/pages_sharing")
}

/// Waits till the kernel has looked for them once: it has its notes for that
/// then, which take a little memory (for as long as Linux programs run).
pub fn looked_once() {
    let page = private(1);
    let had = rounds();
    wait_till(page, 1, || rounds() > had);
    sys(MUNMAP, &[page, PAGE]);
}

/// How long the kernel has been looking for them, on a processor.
pub fn worked_ms() -> u64 {
    number(c"/sys/kernel/mm/ksm/genesis_microseconds") / 1000
}

pub fn rounds() -> u64 {
    number(c"/sys/kernel/mm/ksm/full_scans")
}

/// Waits (up to 40 s) till `done`, asking for equal pages to be looked for
/// all the while. How it ended.
fn wait_till(at: u64, pages: u64, done: impl Fn() -> bool) -> bool {
    for _ in 0..400 {
        if done() {
            return true;
        }
        look_soon(at, pages);
        nap(100);
    }
    done()
}

/// What word `i` of page `page` holds in memory that's to be equal in two
/// programs: other pages than any others there are.
fn pattern(page: u64, i: u64) -> u64 {
    (page + 1).wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ (i << 32 | 0x5EED)
}

pub fn fill(at: u64, pages: u64) {
    for page in 0..pages {
        for i in 0..512 {
            word(at + page * PAGE + i * 8).store(pattern(page, i), SeqCst);
        }
    }
}

/// How many words aren't as `fill` left them.
pub fn wrong(at: u64, pages: u64) -> u64 {
    (0..pages).map(|page| (0..512).filter(|&i| word(at + page * PAGE + i * 8).load(SeqCst) != pattern(page, i)).count() as u64).sum()
}

/// Two programs' equal pages, and pages of zeros: kept once, and then
/// written to from either side, by the program and by the kernel for it.
pub fn equal_pages() {
    const PAGES: u64 = 2048;
    const ZEROS: u64 = 1024;
    // (What programs that have ended had is still in the kernel's count till
    // it has looked again.)
    looked_once();
    let before = free_ram();
    let mine = private(PAGES);
    let (ready, go, done) = (sharing::Go::new(), sharing::Go::new(), sharing::Go::new());
    let theirs_at = mine + (1 << 30);
    let child = fork_with(|| {
        // At an address the parent knows.
        let theirs = sys(MMAP, &[theirs_at, PAGES * PAGE, 3, 0x32, u64::MAX, 0]) as u64;
        fill(theirs, PAGES);
        ready.say();
        go.wait();
        // The parent wrote to pages 0 to 9 of its own, and into this one's
        // page 20 with `process_vm_writev`; no other word changed.
        let peer = word(theirs + 20 * PAGE + 8);
        let from_parent = peer.swap(pattern(20, 1), SeqCst);
        let mut bad = wrong(theirs, PAGES) + (from_parent != 77) as u64;
        // Pages 30 to 39 are this one's to change.
        for page in 30..40 {
            word(theirs + page * PAGE + 16).store(1, SeqCst);
        }
        done.say();
        go.wait();
        for page in 30..40 {
            bad += (word(theirs + page * PAGE + 16).swap(pattern(page, 2), SeqCst) != 1) as u64;
        }
        (bad + wrong(theirs, PAGES)).min(99)
    });
    ready.wait();
    fill(mine, PAGES);
    let zeros = private(ZEROS);
    for page in 0..ZEROS {
        word(zeros + page * PAGE).store(0, SeqCst);
    }
    let (filled, had) = (free_ram(), saved());
    let asked = look_soon(mine, PAGES);
    let wanted = had + (PAGES + ZEROS) * 9 / 10;
    let kept = wait_till(mine, PAGES, || saved() >= wanted);
    let (free, saving) = (free_ram(), saved().saturating_sub(had));
    let more = free.saturating_sub(filled) / 1024;
    check(
        asked == 0 && kept && more >= (PAGES + ZEROS) * 4 * 8 / 10,
        format_args!("equal pages of two programs, {PAGES}, and {ZEROS} of zeros, are kept once: {saving} fewer pages in use, {more} KiB more free"),
    );
    let same = wrong(mine, PAGES) == 0 && (0..ZEROS).all(|page| (0..512).all(|i| word(zeros + page * PAGE + i * 8).load(SeqCst) == 0));

    // Written to: by the program, by a `read` into it, by another program
    // into the child's.
    for page in 0..5 {
        word(mine + page * PAGE).fetch_add(1, SeqCst);
    }
    let mut pipe = [0i32; 2];
    sys(PIPE, &[pipe.as_mut_ptr() as u64]);
    let text = [9u8; 8];
    sys(WRITE, &[pipe[1] as u64, text.as_ptr() as u64, 8]);
    let read = sys(READ, &[pipe[0] as u64, mine + 5 * PAGE, 8]);
    sys(CLOSE, &[pipe[0] as u64]);
    sys(CLOSE, &[pipe[1] as u64]);
    let value = 77u64;
    let ours = [&raw const value as u64, 8];
    let theirs = [theirs_at + 20 * PAGE + 8, 8];
    let wrote = sys(PROCESS_VM_WRITEV, &[child as u64, ours.as_ptr() as u64, 1, theirs.as_ptr() as u64, 1, 0]);
    word(zeros).store(5, SeqCst);
    go.say();
    done.wait();
    let as_written = (0..5).all(|page| word(mine + page * PAGE).swap(pattern(page, 0), SeqCst) == pattern(page, 0) + 1) && word(mine + 5 * PAGE).swap(pattern(5, 0), SeqCst) == u64::from_ne_bytes(text);
    let mine_ok = as_written && wrong(mine, PAGES) == 0 && word(zeros).load(SeqCst) == 5 && (1..ZEROS).all(|page| word(zeros + page * PAGE).load(SeqCst) == 0);
    go.say();
    let status = wait(child).1;
    check(
        same && read == 8 && wrote == 8 && mine_ok && status == 0,
        format_args!("written to since, by either program, a read, or process_vm_writev: the other's stay as they were (child {status:#x})"),
    );
    ready.close();
    go.close();
    done.close();

    // The child gone, they're this program's own again, and given back.
    let still = wrong(mine, PAGES) == 0;
    sys(MUNMAP, &[mine, PAGES * PAGE]);
    sys(MUNMAP, &[zeros, ZEROS * PAGE]);
    let small = private(1);
    let back = wait_till(small, 1, || free_ram() + (4 << 20) >= before);
    sys(MUNMAP, &[small, PAGE]);
    check(still && back, format_args!("both gone, the memory's back ({} KiB free before, {} after)", before / 1024, free_ram() / 1024));
}

/// What `under_threads`' threads work on: memory whose every word belongs to
/// one thread, which writes the round's number there and minds that what it
/// wrote the round before is still there. Two programs do the same, so their
/// pages are often equal.
struct Work {
    at: AtomicU64,
    stop: AtomicU32,
    lost: AtomicU64,
    rounds: AtomicU64,
}

static WORK: Work = Work { at: AtomicU64::new(0), stop: AtomicU32::new(0), lost: AtomicU64::new(0), rounds: AtomicU64::new(0) };
const WRITERS: u64 = 3;
const WORK_PAGES: u64 = 256;
/// The word of each page that all threads add to, together.
const COUNTED: u64 = 500;

extern "C" fn writer(me: u64) {
    let at = WORK.at.load(SeqCst);
    let mut round = 0;
    while WORK.stop.load(SeqCst) == 0 {
        round += 1;
        for page in 0..WORK_PAGES {
            // Some pages are left alone for a while, so they're kept once.
            if (page + round) % 4 != 0 {
                continue;
            }
            let mine = word(at + page * PAGE + (me + page % 32 * WRITERS) * 8);
            let next = mine.load(SeqCst) + 1;
            if mine.swap(next, SeqCst) + 1 != next {
                WORK.lost.fetch_add(1, SeqCst);
            }
            word(at + page * PAGE + COUNTED * 8).fetch_add(1, SeqCst);
        }
        nap(if round % 8 == 0 { 120 } else { 1 });
    }
    WORK.rounds.fetch_add(round, SeqCst);
}

/// Memory mapped, filled, made read-only, checked and given back, again and
/// again, as others are kept once.
extern "C" fn mapper(_: u64) {
    const PAGES: u64 = 64;
    while WORK.stop.load(SeqCst) == 0 {
        let at = private(PAGES);
        fill(at, PAGES);
        nap(60);
        sys(MPROTECT, &[at, PAGES * PAGE, 1]);
        let mut bad = wrong(at, PAGES);
        sys(MPROTECT, &[at, PAGES * PAGE, 3]);
        word(at + 8).fetch_add(1, SeqCst);
        // A copy of the program finds it as it is, and its own writes stay
        // its own.
        let child = fork_with(|| {
            let ok = word(at + 8).load(SeqCst) == pattern(0, 1) + 1 && word(at + PAGE).load(SeqCst) == pattern(1, 0);
            word(at + 8).store(0, SeqCst);
            !ok as u64
        });
        bad += (wait(child).1 != 0) as u64;
        bad += (word(at + 8).swap(pattern(0, 1), SeqCst) != pattern(0, 1) + 1) as u64;
        WORK.lost.fetch_add(bad + wrong(at, PAGES), SeqCst);
        sys(MUNMAP, &[at, PAGES * PAGE]);
    }
}

/// Threads of two programs that keep writing to pages that are often equal,
/// for `seconds`, while the kernel keeps them once as fast as it can.
pub fn under_threads(seconds: u64) {
    let work = || {
        let at = private(WORK_PAGES);
        for page in 0..WORK_PAGES {
            word(at + page * PAGE + 511 * 8).store(page, SeqCst);
        }
        WORK.at.store(at, SeqCst);
        let mut tids = [0u32; WRITERS as usize + 1];
        for me in 0..WRITERS {
            spawn(writer, me, stack(), &raw mut tids[me as usize]);
        }
        spawn(mapper, 0, stack(), &raw mut tids[WRITERS as usize]);
        let (from, mut most) = (now_ms(), 0);
        while now_ms() < from + seconds * 1000 {
            look_soon(at, WORK_PAGES);
            nap(50);
            most = most.max(saved());
        }
        WORK.stop.store(1, SeqCst);
        for tid in &mut tids {
            join(tid);
        }
        // Every word adds up: what each thread wrote, and all of them.
        let (mut alone, mut together) = (0, 0);
        for page in 0..WORK_PAGES {
            let of = |i: u64| word(at + page * PAGE + i * 8).load(SeqCst);
            alone += (0..WRITERS).map(|me| of(me + page % 32 * WRITERS)).sum::<u64>();
            together += of(COUNTED);
            WORK.lost.fetch_add((of(511) != page) as u64, SeqCst);
        }
        (alone, together, WORK.lost.load(SeqCst), most)
    };
    let before = rounds();
    let child = fork_with(|| {
        let (alone, together, lost, _) = work();
        (alone != together || alone == 0 || lost != 0) as u64
    });
    let (alone, together, lost, most) = work();
    let status = wait(child).1;
    let looked = rounds() - before;
    check(
        alone == together && alone > 0 && lost == 0 && status == 0 && most > 0 && looked > 2,
        format_args!("threads of two programs writing to equal pages for {seconds} s, kept once {looked} times over (up to {most} pages): {alone} writes, {} lost (child {status:#x})", lost + alone.abs_diff(together)),
    );
}
