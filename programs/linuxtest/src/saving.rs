//! What's saved on the drive, and when: `fsync`, `fdatasync`, `msync` and
//! `sync`. `linuxtest saving N` measures them: N small files made one after
//! another (as a package manager unpacks them), with `fsync` and without,
//! and N changes to a database, each noted in a journal first (as SQLite
//! makes them).

use super::*;

const O_RDWR: u64 = 0o2;
const O_WRONLY: u64 = 0o1;
const O_CREAT: u64 = 0o100;
const O_TRUNC: u64 = 0o1000;
const FSYNC: u64 = 74;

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
