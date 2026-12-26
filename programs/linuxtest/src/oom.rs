//! Memory running out: the program that has the most of it is ended with
//! SIGKILL, as on Linux, however it asked for it; the others go on, with
//! their memory as it was, and what it had is free again.

use super::*;

const PAGE: u64 = 4096;
const SIGKILL: u32 = 9;

/// Fills `size` bytes at `at`, more than there is, each page with something
/// else: itself, or (`by_calls`) by having the kernel copy it there. Never
/// comes to its end.
fn fill(at: u64, size: u64, by_calls: bool) -> u64 {
    const PIECE: usize = 16;
    let mut piece = [[0u64; 512]; PIECE];
    let me = sys(GETPID, &[]) as u64;
    for start in (0..size).step_by(PIECE * PAGE as usize) {
        for (i, page) in piece.iter_mut().enumerate() {
            let to = start + i as u64 * PAGE;
            if by_calls {
                (page[0], page[300]) = (at + to, !to);
            } else {
                unsafe {
                    core::ptr::write_volatile((at + to) as *mut u64, at + to);
                    core::ptr::write_volatile((at + to + 2400) as *mut u64, !to);
                }
            }
        }
        if by_calls {
            let (ours, theirs) = ([at + start, PIECE as u64 * PAGE], [piece.as_ptr() as u64, PIECE as u64 * PAGE]);
            let got = sys(PROCESS_VM_READV, &[me, ours.as_ptr() as u64, 1, theirs.as_ptr() as u64, 1, 0]);
            if got != PIECE as i64 * PAGE as i64 {
                return 2;
            }
        }
    }
    1
}

pub fn run() {
    let mut info = [0u64; 14];
    sys(SYSINFO, &[info.as_mut_ptr() as u64]);
    let all = info[4] / PAGE * PAGE;
    let before = free_ram();
    let hog = |flags: u64, by_calls: bool| {
        fork_with(|| {
            let at = sys(MMAP, &[0, all, 3, flags, u64::MAX, 0]);
            if at <= 0 { 3 } else { fill(at as u64, all, by_calls) }
        })
    };

    // One that has a quarter of what's free, and goes on: with it there,
    // there's none left before the other has all that one may.
    let keeps = before / 4 / PAGE;
    let go = sharing::Go::new();
    let ready = sharing::Go::new();
    let bystander = fork_with(|| {
        let at = sys(MMAP, &[0, keeps * PAGE, 3, 0x22, u64::MAX, 0]) as u64;
        merging::fill(at, keeps);
        ready.say();
        go.wait();
        let own = sys(MMAP, &[0, 64 * PAGE, 3, 0x22, u64::MAX, 0]) as u64;
        merging::fill(own, 64);
        (merging::wrong(at, keeps) + merging::wrong(own, 64)).min(99)
    });
    ready.wait();
    for (how, flags, by_calls) in [("touching memory of its own", 0x22u64, false), ("system calls filling it", 0x22, true), ("touching memory it could share", 0x21, false)] {
        let (from, rounds, worked) = (now_ms(), merging::rounds(), merging::worked_ms());
        let status = wait(hog(flags, by_calls)).1;
        check(status == SIGKILL, format_args!("memory running out, by {how} ({} MiB of it, {} free): the one with the most is ended ({status:#x}, after {} ms; equal pages looked for {} times, {} ms)", all >> 20, before >> 20, now_ms() - from, merging::rounds() - rounds, merging::worked_ms() - worked));
    }
    go.say();
    let status = wait(bystander).1;
    let mut waited = 0;
    while free_ram() + (8 << 20) < before && waited < 100 {
        nap(100);
        waited += 1;
    }
    check(status == 0 && waited < 100, format_args!("another goes on, its {} MiB as they were ({status:#x}), and theirs are free again ({} MiB)", keeps * PAGE >> 20, free_ram() >> 20));
    let status = wait(hog(0x22, false)).1;
    check(status == SIGKILL, format_args!("one alone that wants more than a program may have is ended too ({status:#x})"));
    go.close();
    ready.close();
}
