//! What's saved on the drive, and when: `fsync`, `fdatasync`, `msync` and
//! `sync`.
//!
//! `linuxtest saved make` changes files in every way there is and has each
//! saved with one of those calls, changes them some more, and stays, with
//! all of them open. The computer is stopped then as if the power went, and
//! once it's started again, `linuxtest saved check` finds what was saved in
//! each: all of it, and nothing of what came after.
//!
//! `linuxtest saving N` measures: N small files made one after another (as a
//! package manager unpacks them), with `fsync` and without, and N changes to
//! a database, each noted in a journal first (as SQLite makes them).

use super::*;

const O_RDWR: u64 = 0o2;
const UNLINKAT: u64 = 263;
const O_WRONLY: u64 = 0o1;
const O_CREAT: u64 = 0o100;
const O_TRUNC: u64 = 0o1000;
const O_APPEND: u64 = 0o2000;
const O_SYNC: u64 = 0o4010000;
const FSYNC: u64 = 74;
const FDATASYNC: u64 = 75;
const MSYNC: u64 = 26;
const SYNC: u64 = 162;
const SYNCFS: u64 = 306;
const MS_ASYNC: u64 = 1;
const MS_SYNC: u64 = 4;
const EBADF: i64 = 9;

const FOLDER: &core::ffi::CStr = c"/data/linuxtest-saving";

/// A path in `FOLDER`: `name` and a number, ending with NUL.
fn path(name: &str, number: u64) -> [u8; 64] {
    let mut out = Out::new();
    let _ = write!(out, "/data/linuxtest-saving/{name}{number}\0");
    let mut path = [0; 64];
    path.copy_from_slice(&out.line[..64]);
    path
}

/// `linuxtest saving N`: see the top.
pub fn measure(times: u64) {
    let khz = time::counter_khz().unwrap_or(2_688_000);
    let page = [0x5Au8; 4096];
    sys(MKDIR, &[FOLDER.as_ptr() as u64, 0o755]);
    for sync in [false, true] {
        let mut failed = 0;
        let from = time::cycles();
        for i in 0..times {
            let (made, last) = (path("new", i), path("file", i));
            let fd = sys(OPEN, &[made.as_ptr() as u64, O_WRONLY | O_CREAT | O_TRUNC, 0o644]);
            let wrote = sys(WRITE, &[fd as u64, page.as_ptr() as u64, 4096]);
            let synced = if sync { sys(FSYNC, &[fd as u64]) } else { 0 };
            let closed = sys(CLOSE, &[fd as u64]);
            let moved = sys(RENAME, &[made.as_ptr() as u64, last.as_ptr() as u64]);
            failed += (wrote != 4096 || synced != 0 || closed != 0 || moved != 0) as u32;
        }
        let took = time::us(time::cycles() - from, khz);
        say!("linuxtest: saving: {times} files of 4 KiB written{}, closed and renamed: {} us each, {failed} failed", if sync { ", fsync'ed" } else { "" }, took / times.max(1));
    }
    (0..times).for_each(|i| {
        sys(UNLINK, &[path("file", i).as_ptr() as u64]);
    });

    // Databases of 256 KiB, 4 MiB and 32 MiB.
    for size in [64u64, 1024, 8192] {
        let (database, journal) = (path("database", size), path("journal", size));
        let fd = sys(OPEN, &[database.as_ptr() as u64, O_RDWR | O_CREAT | O_TRUNC, 0o644]) as u64;
        let mut failed = 0;
        for i in 0..size {
            failed += (sys(PWRITE64, &[fd, page.as_ptr() as u64, 4096, i * 4096]) != 4096) as u32;
        }
        let mut longest = 0;
        let from = time::cycles();
        for i in 0..times {
            let begun = time::cycles();
            let log = sys(OPEN, &[journal.as_ptr() as u64, O_RDWR | O_CREAT | O_TRUNC, 0o644]) as u64;
            failed += (sys(WRITE, &[log, page.as_ptr() as u64, 4096]) != 4096) as u32;
            failed += (sys(FSYNC, &[log]) != 0) as u32;
            failed += (sys(PWRITE64, &[fd, i.to_le_bytes().as_ptr() as u64, 8, i * 7919 % size * 4096]) != 8) as u32;
            failed += (sys(FSYNC, &[fd]) != 0) as u32;
            sys(CLOSE, &[log]);
            sys(UNLINK, &[journal.as_ptr() as u64]);
            longest = longest.max(time::cycles() - begun);
        }
        let took = time::us(time::cycles() - from, khz);
        sys(CLOSE, &[fd]);
        sys(UNLINK, &[database.as_ptr() as u64]);
        say!("linuxtest: saving: {times} changes to a database of {} KiB, with a journal, fsync'ed: {} us each, the longest {}, {failed} failed", size * 4, took / times.max(1), time::us(longest, khz));
    }
    sys(RMDIR, &[FOLDER.as_ptr() as u64]);
}

/// The calls' answers, in the regular run.
pub fn run() {
    let mut ends = [0i32; 2];
    sys(PIPE, &[ends.as_mut_ptr() as u64]);
    let refused = [sys(FSYNC, &[ends[0] as u64]), sys(FDATASYNC, &[ends[1] as u64]), sys(FSYNC, &[999]), sys(SYNCFS, &[999])];
    ends.iter().for_each(|&end| {
        sys(CLOSE, &[end as u64]);
    });
    check(refused == [-EINVAL, -EINVAL, -EBADF, -EBADF], format_args!("fsync of a pipe and of what isn't open: {refused:?}"));

    let path = c"/data/linuxtest-synced".as_ptr() as u64;
    let fd = sys(OPEN, &[path, O_RDWR | O_CREAT | O_TRUNC, 0o644]) as u64;
    let mut page = [0u8; 4096];
    let mut good = true;
    for i in 0..3u64 {
        fill(&mut page, i, i * 4096);
        good &= sys(WRITE, &[fd, page.as_ptr() as u64, 4096]) == 4096 && sys(FDATASYNC, &[fd]) == 0;
    }
    // (Written on after it was saved, and read back through itself.)
    for i in 0..3u64 {
        good &= sys(PREAD64, &[fd, page.as_mut_ptr() as u64, 4096, i * 4096]) == 4096 && holds(&page, i, i * 4096);
    }
    let folder = sys(OPEN, &[c"/data".as_ptr() as u64, 0, 0]) as u64;
    good &= sys(FSYNC, &[fd]) == 0 && sys(FSYNC, &[folder]) == 0 && sys(SYNCFS, &[folder]) == 0 && sys(SYNC, &[]) == 0;
    sys(CLOSE, &[folder]);
    check(good, format_args!("a file saved as it's written, a folder, and everything"));

    let memory = sys(MMAP, &[0, 3 * 4096, 3, 1, fd, 0]) as u64;
    unsafe { (memory as *mut u8).add(5000).write_volatile(0x77) };
    let done = [
        sys(MSYNC, &[memory, 3 * 4096, MS_SYNC]),
        sys(MSYNC, &[memory, 3 * 4096, MS_ASYNC]),
        sys(MSYNC, &[memory + 1, 4096, MS_SYNC]),
        sys(MSYNC, &[memory, 4096, MS_SYNC | MS_ASYNC]),
        sys(MUNMAP, &[memory + 2 * 4096, 4096]),
        sys(MSYNC, &[memory, 3 * 4096, MS_SYNC]),
        sys(MSYNC, &[memory, 0, MS_SYNC]),
    ];
    sys(MUNMAP, &[memory, 2 * 4096]);
    sys(CLOSE, &[fd]);
    sys(UNLINK, &[path]);
    check(done == [0, 0, -EINVAL, -EINVAL, 0, -ENOMEM, 0], format_args!("msync: {done:?}"));
}

/// Fills `page` with version `version` of what a file holds from `at` on.
fn fill(page: &mut [u8], version: u64, at: u64) {
    for (i, word) in page.chunks_mut(8).enumerate() {
        let value = ((at / 8 + i as u64 + 1).wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ version.wrapping_mul(0x0101_0101_0101_0101)).to_le_bytes();
        word.copy_from_slice(&value[..word.len()]);
    }
}

fn holds(page: &[u8], version: u64, at: u64) -> bool {
    let mut right = [0u8; 4096];
    let right = &mut right[..page.len()];
    fill(right, version, at);
    page == right
}

const SAVED: &core::ffi::CStr = c"/data/linuxtest-saved";
/// The files `saved` makes: how each is changed and saved.
const FILES: [(&core::ffi::CStr, &str); 11] = [
    (c"/data/linuxtest-saved/stream", "written from its start, fsync"),
    (c"/data/linuxtest-saved/log", "added to three times, fdatasync each time"),
    (c"/data/linuxtest-saved/small", "a small file changed inside, fdatasync"),
    (c"/data/linuxtest-saved/big", "three pages of a big file changed, fsync, and again"),
    (c"/data/linuxtest-saved/grown", "a big file changed and grown, fsync"),
    (c"/data/linuxtest-saved/cut", "a big file cut short, fsync"),
    (c"/data/linuxtest-saved/mapped", "written through its memory, msync"),
    (c"/data/linuxtest-saved/every", "changed, sync"),
    (c"/data/linuxtest-saved/each", "written with O_SYNC"),
    (c"/data/linuxtest-saved/name", "written, fsync, moved over an old one, its folder fsync'ed"),
    (c"/data/linuxtest-saved/never", "changed, and never saved"),
];
const BIG: u64 = 6 << 20;

/// Writes `pages` pages' worth of `version` into `fd` from page `from` on.
fn put(fd: u64, version: u64, from: u64, pages: u64) -> bool {
    let mut page = [0u8; 4096];
    (from..from + pages).all(|i| {
        fill(&mut page, version, i * 4096);
        sys(PWRITE64, &[fd, page.as_ptr() as u64, 4096, i * 4096]) == 4096
    })
}

fn open(which: usize, flags: u64) -> u64 {
    sys(OPEN, &[FILES[which].0.as_ptr() as u64, flags, 0o644]) as u64
}

/// The file `which` as it was before, `size` long, closed, then opened to
/// change.
fn old(which: usize, size: u64) -> u64 {
    let fd = open(which, O_WRONLY | O_CREAT | O_TRUNC);
    check(put(fd, 0, 0, size / 4096) && sys(CLOSE, &[fd]) == 0, format_args!("made: {}", FILES[which].1));
    open(which, O_RDWR)
}

/// The pages of `big` changed the first and the second time.
const FIRST: [u64; 3] = [0, 700, 1535];
const SECOND: [u64; 3] = [1, 700, 1200];

/// `linuxtest saved make`: see the top.
pub fn make() -> ! {
    sys(MKDIR, &[SAVED.as_ptr() as u64, 0o755]);
    let said = |which: usize, good: bool| check(good, format_args!("saved: {}", FILES[which].1));

    // What's written after it's saved must not be there. (`sync` first: it
    // saves all that's been written to any file.)
    let fd = old(7, 5 * 4096);
    let other = open(7, O_RDWR);
    said(7, put(fd, 1, 0, 2) && sys(SYNC, &[]) == 0 && put(other, 2, 1, 1));

    let fd = open(0, O_WRONLY | O_CREAT | O_TRUNC);
    said(0, put(fd, 1, 0, 600) && sys(FSYNC, &[fd]) == 0 && put(fd, 2, 600, 400));

    let fd = open(1, O_WRONLY | O_CREAT | O_APPEND);
    let mut line = [0u8; 1000];
    said(1, (0..3).all(|i| {
        fill(&mut line, 1, i * 1000);
        sys(WRITE, &[fd, line.as_ptr() as u64, 1000]) == 1000 && sys(FDATASYNC, &[fd]) == 0
    }) && sys(WRITE, &[fd, line.as_ptr() as u64, 1000]) == 1000);

    let fd = old(2, 5 * 4096);
    said(2, put(fd, 1, 2, 1) && sys(FDATASYNC, &[fd]) == 0 && put(fd, 2, 3, 1));

    let fd = old(3, BIG);
    said(3, FIRST.iter().all(|&i| put(fd, 1, i, 1)) && sys(FSYNC, &[fd]) == 0 && SECOND.iter().all(|&i| put(fd, 2, i, 1)) && sys(FSYNC, &[fd]) == 0 && put(fd, 3, 5, 9));

    let fd = old(4, BIG);
    let mut end = [0u8; 100];
    fill(&mut end, 1, BIG + 6 * 4096);
    said(4, put(fd, 1, 9, 1) && put(fd, 1, BIG / 4096, 6) && sys(PWRITE64, &[fd, end.as_ptr() as u64, 100, BIG + 6 * 4096]) == 100 && sys(FSYNC, &[fd]) == 0 && put(fd, 2, 0, 12));

    let fd = old(5, BIG);
    said(5, put(fd, 1, 1, 1) && sys(FTRUNCATE, &[fd, 300 * 4096]) == 0 && sys(FSYNC, &[fd]) == 0 && put(fd, 2, 0, 12));

    let fd = old(6, 512 * 4096);
    let memory = sys(MMAP, &[0, 512 * 4096, 3, 1, fd, 0]) as u64;
    let write = |page: u64, version: u64| fill(unsafe { core::slice::from_raw_parts_mut((memory + page * 4096) as *mut u8, 4096) }, version, page * 4096);
    [0, 100, 511].iter().for_each(|&page| write(page, 1));
    // (Its descriptor closed: it's the memory that has it open.)
    sys(CLOSE, &[fd]);
    let synced = sys(MSYNC, &[memory, 512 * 4096, MS_SYNC]) == 0;
    [0, 100, 200].iter().for_each(|&page| write(page, 2));
    said(6, memory as i64 > 0 && synced);

    let fd = open(8, O_WRONLY | O_CREAT | O_TRUNC | O_SYNC);
    said(8, put(fd, 1, 0, 3));

    let fd = old(9, 5 * 4096);
    let new = c"/data/linuxtest-saved/name.new".as_ptr() as u64;
    let made = sys(OPEN, &[new, O_WRONLY | O_CREAT | O_TRUNC, 0o644]) as u64;
    let folder = sys(OPEN, &[SAVED.as_ptr() as u64, 0, 0]) as u64;
    said(9, put(made, 1, 0, 5) && sys(FSYNC, &[made]) == 0 && sys(RENAME, &[new, FILES[9].0.as_ptr() as u64]) == 0 && sys(FSYNC, &[folder]) == 0 && put(fd, 2, 0, 1));

    let fd = old(10, BIG);
    said(10, put(fd, 1, 0, 3));

    say!("linuxtest: saved: {}, to be stopped now", if unsafe { FAILED } { "FAIL" } else { "ready" });
    loop {
        nap(1000);
    }
}

/// `linuxtest saved check`: see the top.
pub fn look() {
    let mut page = [0u8; 4096];
    for (which, (path, how)) in FILES.iter().enumerate() {
        let fd = sys(OPEN, &[path.as_ptr() as u64, 0, 0]);
        let (mut at, mut wrong) = (0u64, None);
        while fd >= 0 {
            let count = sys(PREAD64, &[fd as u64, page.as_mut_ptr() as u64, 4096, at]);
            if count <= 0 {
                break;
            }
            let number = at / 4096;
            let version = match which {
                0 | 1 | 8 | 9 => 1,
                2 => (number == 2) as u64,
                3 if SECOND.contains(&number) => 2,
                3 => FIRST.contains(&number) as u64,
                4 => (number == 9 || number >= BIG / 4096) as u64,
                5 => (number == 1) as u64,
                6 => [0, 100, 511].contains(&number) as u64,
                7 => (number < 2) as u64,
                _ => 0,
            };
            if !holds(&page[..count as usize], version, at) {
                wrong = wrong.or(Some(number));
            }
            at += count as u64;
        }
        let size = [600 * 4096, 3000, 5 * 4096, BIG, BIG + 6 * 4096 + 100, 300 * 4096, 512 * 4096, 5 * 4096, 3 * 4096, 5 * 4096, BIG][which];
        check(fd >= 0 && wrong.is_none() && at == size, format_args!("there after the stop: {how}: {at} bytes of {size}, the first page that's wrong {wrong:?}"));
        if fd >= 0 {
            sys(CLOSE, &[fd as u64]);
            sys(UNLINK, &[path.as_ptr() as u64]);
        }
    }
    sys(UNLINK, &[c"/data/linuxtest-saved/name.new".as_ptr() as u64]);
    sys(RMDIR, &[SAVED.as_ptr() as u64]);
    say!("linuxtest: saved: {} replaced file(s) left over from the stop, deleted", forget_replaced());
}

/// The file replaced while it was open is still there, under its hidden name
/// (docs/limits.md): deleted, or `linuxtest`'s checks that none is would find
/// it. Only what holds what `make` wrote: other programs' are left alone.
fn forget_replaced() -> usize {
    let folder = sys(OPEN, &[c"/data".as_ptr() as u64, 0o200000, 0]) as u64;
    let mut entries = [0u8; 4096];
    let mut found = 0;
    loop {
        let got = sys(GETDENTS64, &[folder, entries.as_mut_ptr() as u64, entries.len() as u64]);
        if got <= 0 {
            break;
        }
        let mut at = 0;
        while at < got as usize {
            let length = u16::from_le_bytes([entries[at + 16], entries[at + 17]]) as usize;
            // (The name, up to its zero.)
            let name = &entries[at + 19..at + length];
            at += length;
            let path = name.as_ptr() as u64;
            if name.starts_with(b".genesis-replaced-") && replaced(folder, path) && sys(UNLINKAT, &[folder, path, 0]) == 0 {
                found += 1;
                // (What's listed has changed: from the start again.)
                sys(LSEEK, &[folder, 0, 0]);
                break;
            }
        }
    }
    sys(CLOSE, &[folder]);
    found
}

/// Whether the file is the old one of `FILES[9]`. (Its first page was
/// changed after, which isn't on the drive for certain.)
fn replaced(folder: u64, name: u64) -> bool {
    let fd = sys(OPENAT, &[folder, name, 0, 0]);
    if fd < 0 {
        return false;
    }
    let mut page = [0u8; 4096];
    let ours = (1..5).all(|i| sys(PREAD64, &[fd as u64, page.as_mut_ptr() as u64, 4096, i * 4096]) == 4096 && holds(&page, 0, i * 4096)) && sys(PREAD64, &[fd as u64, page.as_mut_ptr() as u64, 1, 5 * 4096]) == 0;
    sys(CLOSE, &[fd as u64]);
    ours
}
