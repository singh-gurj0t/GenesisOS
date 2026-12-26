//! Files several programs have open at once, as Linux has them: what one
//! writes the others read at once, whichever opened it first; lines added
//! by two to one log both stay; a file keeps being the same file (its
//! number, from `fstat`) while it's written; and it can be renamed,
//! replaced or deleted while it's open, with a whole file at its name at
//! every moment. Locks on files, all three of Linux's kinds:
//! a process's own (`fcntl`'s F_SETLK), an opening's (F_OFD_SETLK), and
//! `flock`'s. The clock never stepping back. More threads at once than a
//! big program needs (a browser has some hundreds). And one program reading
//! and writing another's memory.

use core::ffi::CStr;
use core::sync::atomic::{AtomicU32, Ordering::SeqCst};

use super::*;

const O_WRONLY: u64 = 0o1;
const O_RDWR: u64 = 0o2;
const O_CREAT: u64 = 0o100;
const O_EXCL: u64 = 0o200;
const O_TRUNC: u64 = 0o1000;
const O_APPEND: u64 = 0o2000;
const EACCES: i64 = 13;
const EISDIR: i64 = 21;
const ENOTDIR: i64 = 20;
const RENAMEAT2: u64 = 316;
const MAP_SHARED: u64 = 1;
const EBADF: i64 = 9;
const EINVAL: i64 = 22;
const ENOSPC: i64 = 28;

const F_GETLK: u64 = 5;
const F_SETLK: u64 = 6;
const F_SETLKW: u64 = 7;
const F_OFD_SETLK: u64 = 37;
const F_RDLCK: i16 = 0;
const F_WRLCK: i16 = 1;
const F_UNLCK: i16 = 2;

const LOCK_SH: u64 = 1;
const LOCK_EX: u64 = 2;
const LOCK_NB: u64 = 4;
const LOCK_UN: u64 = 8;

const FILE: &CStr = c"/data/linuxtest-share.txt";
const MOVED: &CStr = c"/data/linuxtest-moved.txt";
const FOLDER: &CStr = c"/data/linuxtest-folder";
const INSIDE: &CStr = c"/data/linuxtest-folder/moved.txt";

fn open(path: &CStr, flags: u64) -> i64 {
    sys(OPEN, &[path.as_ptr() as u64, flags, 0o644])
}

fn close(fd: i64) {
    sys(CLOSE, &[fd as u64]);
}

fn write(fd: i64, text: &[u8]) -> i64 {
    sys(WRITE, &[fd as u64, text.as_ptr() as u64, text.len() as u64])
}

fn write_at(fd: i64, text: &[u8], at: u64) -> i64 {
    sys(PWRITE64, &[fd as u64, text.as_ptr() as u64, text.len() as u64, at])
}

/// Whether the file open at `fd` holds `text`, all of it and no more (read
/// from its start, wherever the descriptor is).
fn holds(fd: i64, text: &[u8]) -> bool {
    let mut data = [0u8; 64];
    let got = sys(PREAD64, &[fd as u64, data.as_mut_ptr() as u64, 64, 0]);
    got >= 0 && &data[..got as usize] == text
}

/// The number (st_ino) and size of what's open at `fd`.
fn number(fd: i64) -> (u64, u64) {
    let mut stat = [0u64; 18];
    sys(FSTAT, &[fd as u64, stat.as_mut_ptr() as u64]);
    (stat[1], stat[6])
}

fn number_at(path: &CStr) -> u64 {
    let mut stat = [0u64; 18];
    sys(STAT, &[path.as_ptr() as u64, stat.as_mut_ptr() as u64]);
    stat[1]
}

fn there(path: &CStr) -> bool {
    sys(STAT, &[path.as_ptr() as u64, [0u64; 18].as_mut_ptr() as u64]) == 0
}

fn rename(from: &CStr, to: &CStr) -> i64 {
    sys(RENAME, &[from.as_ptr() as u64, to.as_ptr() as u64])
}

/// Makes the file at `path` hold `text`.
fn make(path: &CStr, text: &[u8]) {
    let fd = open(path, O_WRONLY | O_CREAT | O_TRUNC);
    write(fd, text);
    close(fd);
}

/// Whether that's what it holds.
fn made(path: &CStr, text: &[u8]) -> bool {
    let (data, len) = contents(path);
    &data[..len] == text
}

/// Linux's `struct flock`.
#[repr(C)]
#[derive(Clone, Copy)]
struct Lock {
    kind: i16,
    whence: i16,
    start: i64,
    len: i64,
    pid: i32,
}

/// Asks for (or about) a lock on `len` bytes from `start`.
fn lock(fd: i64, command: u64, kind: i16, start: i64, len: i64) -> (i64, Lock) {
    let mut lock = Lock { kind, whence: 0, start, len, pid: 0 };
    let result = sys(FCNTL, &[fd as u64, command, &raw mut lock as u64]);
    (result, lock)
}

fn flock(fd: i64, how: u64) -> i64 {
    sys(FLOCK, &[fd as u64, how])
}

/// A pipe for one process to tell another to go on.
pub struct Go([i32; 2]);

impl Go {
    pub fn new() -> Go {
        let mut ends = [0i32; 2];
        sys(PIPE, &[ends.as_mut_ptr() as u64]);
        Go(ends)
    }

    pub fn say(&self) {
        sys(WRITE, &[self.0[1] as u64, b"!".as_ptr() as u64, 1]);
    }

    pub fn wait(&self) {
        let mut byte = [0u8; 1];
        sys(READ, &[self.0[0] as u64, byte.as_mut_ptr() as u64, 1]);
    }

    pub fn close(&self) {
        close(self.0[0] as i64);
        close(self.0[1] as i64);
    }
}

/// A page of memory a child made after has too (each sees what the other
/// writes in it).
fn shared_page() -> i64 {
    let fd = sys(MEMFD_CREATE, &[c"linuxtest".as_ptr() as u64, 0]);
    sys(FTRUNCATE, &[fd as u64, 4096]);
    let page = sys(MMAP, &[0, 4096, 3, 1, fd as u64, 0]);
    close(fd);
    page
}

pub fn shared_files() {
    sys(UNLINK, &[FILE.as_ptr() as u64]);
    sys(UNLINK, &[MOVED.as_ptr() as u64]);

    // Being written: another opening reads what's written so far, and what
    // is written after that.
    let writer = open(FILE, O_WRONLY | O_CREAT | O_TRUNC);
    write(writer, b"one ");
    let reader = open(FILE, 0);
    let first = holds(reader, b"one ");
    write(writer, b"two ");
    let second = holds(reader, b"one two ");
    // A third, to change it: both see that.
    let third = open(FILE, O_RDWR);
    let changed = write_at(third, b"ONE", 0);
    let ok = reader >= 0 && third >= 0 && first && second && changed == 3 && holds(reader, b"ONE two ");
    check(ok, format_args!("a file being written, opened by others: they read what's written so far ({first}), then more ({second}), and what a third changes"));

    // It's one file, whoever asks, while it's written and by its name.
    let (a, b, c, d) = (number(writer), number(reader), number(third), number_at(FILE));
    check(a == b && b == c && a.0 == d && a.1 == 8, format_args!("fstat of a file being written: the same number for each opening, and by its name; its size {}", a.1));

    // Opened to read, it can't be written through that.
    let refused = write(reader, b"no");
    let refused_at = write_at(reader, b"no", 0);
    // Opened to write, it can't be read, nor mapped.
    let unread = sys(READ, &[writer as u64, [0u8; 4].as_mut_ptr() as u64, 4]);
    let unmapped = sys(MMAP, &[0, 4096, 1, 2, writer as u64, 0]);
    check(refused == -EBADF && refused_at == -EBADF && unread == -EBADF && unmapped == -EACCES, format_args!("written through a descriptor opened to read: {refused}, {refused_at} (EBADF); read through one opened to write: {unread} (EBADF), and mapped: {unmapped} (EACCES)"));
    close(writer);
    close(third);
    let after = holds(reader, b"ONE two ");
    close(reader);
    let (data, len) = contents(FILE);
    check(after && &data[..len] == b"ONE two ", format_args!("its writers done: who reads it goes on ({after}), and it's on the disk"));

    // The other way round: open to read first, then opened to change, then
    // written anew, by another process.
    let reader = open(FILE, 0);
    let before = holds(reader, b"ONE two ");
    let (go, done) = (Go::new(), Go::new());
    let child = fork_with(|| {
        let fd = open(FILE, O_RDWR);
        let wrote = write_at(fd, b"1", 0);
        done.say();
        go.wait();
        close(fd);
        let fd = open(FILE, O_WRONLY | O_TRUNC);
        let anew = write(fd, b"anew");
        done.say();
        go.wait();
        close(fd);
        (wrote == 1 && anew == 4) as u64
    });
    done.wait();
    let changed = holds(reader, b"1NE two ");
    go.say();
    done.wait();
    let anew = holds(reader, b"anew");
    go.say();
    let (_, status) = wait(child);
    let kept = holds(reader, b"anew");
    close(reader);
    go.close();
    done.close();
    check(before && changed && anew && kept && status == 1 << 8, format_args!("open to read, then changed by another process ({changed}), and written anew by it ({anew}): read as it is each time"));

    // Two processes adding to one log: every line is there, whole.
    close(open(FILE, O_WRONLY | O_CREAT | O_TRUNC));
    const LINES: usize = 200;
    let add = |letter: u8| {
        let fd = open(FILE, O_WRONLY | O_CREAT | O_APPEND);
        let mut wrote = 0;
        for i in 0..LINES {
            wrote += write(fd, &[letter, letter, letter, b'\n']);
            if i % 16 == 0 {
                sys(SCHED_YIELD, &[]);
            }
        }
        close(fd);
        (fd >= 0 && wrote == 4 * LINES as i64) as u64
    };
    let child = fork_with(|| add(b'a'));
    let ours = add(b'b');
    let (_, status) = wait(child);
    let fd = open(FILE, 0);
    let (mut a, mut b, mut other) = (0, 0, 0);
    let mut line = [0u8; 4];
    while sys(READ, &[fd as u64, line.as_mut_ptr() as u64, 4]) == 4 {
        match &line {
            b"aaa\n" => a += 1,
            b"bbb\n" => b += 1,
            _ => other += 1,
        }
    }
    close(fd);
    check(ours == 1 && status == 1 << 8 && a == LINES && b == LINES && other == 0, format_args!("two processes adding lines to one file (O_APPEND): {a} and {b} of {LINES}, {other} mixed up"));

    // Again and again from the start, one line at a time: each opens the
    // file while the other's just writing to it, or closing it.
    let page = shared_page();
    let turn = unsafe { &*(page as *const [AtomicU32; 3]) };
    const OPENINGS: u32 = 300;
    let add = |me: usize, letter: u8| {
        for round in 0..OPENINGS {
            turn[me].store(round + 1, SeqCst);
            while turn[1 - me].load(SeqCst) < round + 1 {
                sys(SCHED_YIELD, &[]);
            }
            let fd = open(FILE, O_WRONLY | O_CREAT | O_APPEND);
            for _ in 0..3 {
                write(fd, &[letter, letter, letter, b'\n']);
            }
            close(fd);
        }
        0
    };
    close(open(FILE, O_WRONLY | O_CREAT | O_TRUNC));
    let child = fork_with(|| add(1, b'a'));
    add(0, b'b');
    wait(child);
    sys(MUNMAP, &[page as u64, 4096]);
    let fd = open(FILE, 0);
    let (mut a, mut b, mut other) = (0, 0, 0);
    while sys(READ, &[fd as u64, line.as_mut_ptr() as u64, 4]) == 4 {
        match &line {
            b"aaa\n" => a += 1,
            b"bbb\n" => b += 1,
            _ => other += 1,
        }
    }
    close(fd);
    let whole = OPENINGS * 3;
    check(a == whole && b == whole && other == 0, format_args!("the same, opened and closed {OPENINGS} times by each, both at once: {a} and {b} of {whole}, {other} mixed up"));

    // Two processes making the same file with O_EXCL, as a lock, again and
    // again: one of them does each time, never both.
    let page = shared_page();
    let words = unsafe { &*(page as *const [AtomicU32; 3]) };
    const ROUNDS: u32 = 100;
    let make_it = |me: usize| {
        for round in 0..ROUNDS {
            // (Both start each round together; the last to come cleans up
            // what they made in the one before.)
            if words[2].fetch_add(1, SeqCst) % 2 == 1 {
                sys(UNLINK, &[MOVED.as_ptr() as u64]);
                words[2].fetch_add(1, SeqCst);
                words[2].fetch_add(1, SeqCst);
            }
            while words[2].load(SeqCst) < (round + 1) * 4 {
                sys(SCHED_YIELD, &[]);
            }
            let fd = open(MOVED, O_WRONLY | O_CREAT | O_EXCL);
            if fd >= 0 {
                words[me].fetch_add(1, SeqCst);
                close(fd);
            }
        }
        0
    };
    let child = fork_with(|| make_it(1));
    make_it(0);
    wait(child);
    let (a, b) = (words[0].load(SeqCst), words[1].load(SeqCst));
    check(a + b == ROUNDS, format_args!("two processes making one file with O_EXCL at once, {ROUNDS} times: {a} by one, {b} by the other, once each time"));
    sys(MUNMAP, &[page as u64, 4096]);
    sys(UNLINK, &[MOVED.as_ptr() as u64]);

    // Renamed while it's being written: the rest goes to it where it is.
    let writer = open(FILE, O_WRONLY | O_CREAT | O_TRUNC);
    write(writer, b"start");
    let before = number(writer).0;
    let renamed = rename(FILE, MOVED);
    write(writer, b", end");
    // (The same file by its number, which another made in its old place
    // hasn't got.)
    let new = open(FILE, O_WRONLY | O_CREAT | O_EXCL);
    let same = number(writer).0 == before && number_at(MOVED) == before && number(new).0 != before && number_at(FILE) == number(new).0;
    close(new);
    sys(UNLINK, &[FILE.as_ptr() as u64]);
    close(writer);
    let (data, len) = contents(MOVED);
    let gone = sys(STAT, &[FILE.as_ptr() as u64, [0u64; 18].as_mut_ptr() as u64]);
    check(renamed == 0 && same && &data[..len] == b"start, end" && gone == -ENOENT, format_args!("renamed ({renamed}) while it's being written: what's written after is in it too, and it keeps its number ({same})"));

    // Deleted while it's open: its name is free at once, for a new file
    // that has nothing to do with it.
    let old = open(MOVED, O_RDWR);
    let deleted = sys(UNLINK, &[MOVED.as_ptr() as u64]);
    let new = open(MOVED, O_RDWR | O_CREAT | O_EXCL);
    write(new, b"new");
    let ours = write_at(old, b"START", 0);
    let apart = holds(old, b"START, end") && holds(new, b"new");
    close(old);
    close(new);
    let (data, len) = contents(MOVED);
    let cleared = !lists(c"/data", b".genesis-replaced-");
    check(deleted == 0 && new >= 0 && ours == 5 && apart && &data[..len] == b"new" && cleared, format_args!("deleted ({deleted}) while it's open, and another made with its name ({new}): two files, the new one stays"));
    sys(UNLINK, &[MOVED.as_ptr() as u64]);
}

/// Renaming files others have open, onto files others have open: what
/// programs do that save by writing a new file and giving it the old one's
/// name.
pub fn renames() {
    for path in [FILE, MOVED, INSIDE] {
        sys(UNLINK, &[path.as_ptr() as u64]);
    }
    sys(MKDIR, &[FOLDER.as_ptr() as u64, 0o755]);

    // Open to read, by another process: renamed, it's read on where it is
    // then; and the same into another folder, while it's written.
    make(FILE, b"0123456789");
    let (go, done) = (Go::new(), Go::new());
    let child = fork_with(|| {
        let fd = open(FILE, 0);
        let mut byte = [0u8; 4];
        sys(READ, &[fd as u64, byte.as_mut_ptr() as u64, 4]);
        done.say();
        go.wait();
        let got = sys(READ, &[fd as u64, byte.as_mut_ptr() as u64, 4]);
        let read = got == 4 && &byte == b"4567";
        let adding = open(MOVED, O_WRONLY | O_APPEND);
        write(adding, b"AB");
        done.say();
        go.wait();
        write(adding, b"CD");
        close(adding);
        (read as u64) | ((holds(fd, b"0123456789ABCD") as u64) << 1)
    });
    done.wait();
    let first = rename(FILE, MOVED);
    go.say();
    done.wait();
    let second = rename(MOVED, INSIDE);
    go.say();
    let (_, status) = wait(child);
    let ok = first == 0 && second == 0 && status == 3 << 8 && !there(FILE) && !there(MOVED) && made(INSIDE, b"0123456789ABCD");
    check(ok, format_args!("a file another process reads and writes, renamed ({first}), then moved to another folder ({second}): it goes on with it ({:#x})", status >> 8));

    // Onto a file another process has open: that one goes on with the old
    // one, and the name is the new one's.
    make(MOVED, b"old contents");
    let child = fork_with(|| {
        let fd = open(MOVED, O_RDWR);
        done.say();
        go.wait();
        let still = holds(fd, b"old contents");
        let wrote = write_at(fd, b"OLD", 0);
        let changed = holds(fd, b"OLD contents");
        let new = open(MOVED, 0);
        let apart = holds(new, b"new contents");
        (still as u64) | ((wrote == 3 && changed) as u64) << 1 | (apart as u64) << 2
    });
    done.wait();
    let writer = open(FILE, O_WRONLY | O_CREAT | O_TRUNC);
    write(writer, b"new ");
    let replaced = rename(FILE, MOVED);
    write(writer, b"contents");
    go.say();
    let (_, status) = wait(child);
    close(writer);
    let cleared = !lists(c"/data", b".genesis-replaced-") && !lists(c"/data", b".genesis-moving-");
    let ok = replaced == 0 && status == 7 << 8 && made(MOVED, b"new contents") && !there(FILE) && cleared;
    check(ok, format_args!("a file being written, renamed onto one another process has open ({replaced}): that one keeps the old ({:#x}), which goes when it's closed ({cleared})", status >> 8));

    // Mapped shared, then closed and replaced: what's written to the memory
    // after that isn't the new file's.
    make(MOVED, b"mapped");
    let fd = open(MOVED, O_RDWR);
    let page = sys(MMAP, &[0, 4096, 3, MAP_SHARED, fd as u64, 0]);
    close(fd);
    make(FILE, b"another");
    let replaced = rename(FILE, MOVED);
    unsafe { (page as *mut [u8; 6]).write_volatile(*b"MAPPED") };
    sys(MUNMAP, &[page as u64, 4096]);
    let kept = made(MOVED, b"another");
    // And renamed while it's mapped: there it is the file's.
    let fd = open(MOVED, O_RDWR);
    let page = sys(MMAP, &[0, 4096, 3, MAP_SHARED, fd as u64, 0]);
    close(fd);
    let renamed = rename(MOVED, FILE);
    unsafe { (page as *mut [u8; 7]).write_volatile(*b"ANOTHER") };
    sys(MUNMAP, &[page as u64, 4096]);
    let ok = replaced == 0 && kept && renamed == 0 && made(FILE, b"ANOTHER") && !there(MOVED);
    check(ok, format_args!("a file mapped shared: replaced, its memory doesn't go to the new one ({kept}); renamed, it goes with it"));

    // A lock follows the file, not the name.
    let fd = open(FILE, O_RDWR);
    flock(fd, LOCK_EX);
    lock(fd, F_SETLK, F_WRLCK, 0, 0);
    rename(FILE, MOVED);
    make(FILE, b"unlocked");
    let child = fork_with(|| {
        let (same, other) = (open(MOVED, O_RDWR), open(FILE, O_RDWR));
        let kept = flock(same, LOCK_EX | LOCK_NB) == -EAGAIN && lock(same, F_SETLK, F_WRLCK, 0, 0).0 == -EAGAIN;
        let free = flock(other, LOCK_EX | LOCK_NB) == 0 && lock(other, F_SETLK, F_WRLCK, 0, 0).0 == 0;
        (kept as u64) | (free as u64) << 1
    });
    let (_, status) = wait(child);
    close(fd);
    check(status == 3 << 8, format_args!("a locked file, renamed, is still locked, and a new one with its old name isn't ({:#x})", status >> 8));

    // What can't be done changes nothing.
    make(FILE, b"from");
    make(MOVED, b"to");
    let onto_folder = rename(FILE, FOLDER);
    let folder_onto = rename(FOLDER, FILE);
    let nowhere = rename(FILE, c"/data/linuxtest-none/x");
    let at = -100i64 as u64;
    let no_replace = sys(RENAMEAT2, &[at, FILE.as_ptr() as u64, at, MOVED.as_ptr() as u64, 1]);
    let ok = onto_folder == -EISDIR && folder_onto == -ENOTDIR && nowhere == -ENOENT && no_replace == -EEXIST;
    let as_before = made(FILE, b"from") && made(MOVED, b"to") && made(INSIDE, b"0123456789ABCD");
    check(ok && as_before, format_args!("renames that can't be: onto a folder ({onto_folder}), a folder onto a file ({folder_onto}), into no folder ({nowhere}), onto a file with RENAME_NOREPLACE ({no_replace}); all as it was ({as_before})"));

    // To its own name in capitals: the same file, listed so.
    let capitals = rename(MOVED, c"/data/LINUXTEST-MOVED.txt");
    let listed = lists(c"/data", b"LINUXTEST-MOVED.txt") && !lists(c"/data", b"linuxtest-moved");
    check(capitals == 0 && listed && made(MOVED, b"to"), format_args!("renamed to its name in capitals ({capitals}): listed so ({listed})"));

    // Saved again and again, by a new file and a rename, while another
    // process opens it: that finds a whole file each time, never none.
    const ROUNDS: u64 = 300;
    let page = shared_page();
    let over = unsafe { &*(page as *const AtomicU32) };
    make(MOVED, &[b'a'; 40]);
    let child = fork_with(|| {
        let (mut looks, mut bad) = (0u64, 0u64);
        while over.load(SeqCst) == 0 {
            let (data, len) = contents(MOVED);
            bad += (len != 40 || data[..40].iter().any(|&b| b != data[0])) as u64;
            looks += 1;
        }
        if bad > 0 { 100 + bad.min(100) } else { looks.min(99) }
    });
    let start = now_ms();
    let mut failed = 0;
    for i in 0..ROUNDS {
        make(FILE, &[b'a' + (i % 26) as u8; 40]);
        failed += (rename(FILE, MOVED) != 0) as u64;
    }
    let took = now_ms() - start;
    over.store(1, SeqCst);
    let (_, status) = wait(child);
    let looks = status >> 8;
    check(failed == 0 && (1..100).contains(&looks), format_args!("saved {ROUNDS} times by renaming a new file onto it ({failed} failed, {took} ms), while another process reads it: whole each time ({looks})"));
    sys(MUNMAP, &[page as u64, 4096]);
    let cleared = !lists(c"/data", b".genesis-replaced-");
    check(cleared, format_args!("nothing left of the files replaced"));

    go.close();
    done.close();
    for path in [FILE, MOVED, INSIDE] {
        sys(UNLINK, &[path.as_ptr() as u64]);
    }
    sys(RMDIR, &[FOLDER.as_ptr() as u64]);
}

/// Files changed through their memory (mapped shared), which is let go of
/// before the file is closed, or after: what was written there is the
/// file's, wherever it's been moved by then, and no one else's.
pub fn mapped_files() {
    for path in [FILE, MOVED, INSIDE] {
        sys(UNLINK, &[path.as_ptr() as u64]);
    }
    let map = |fd: i64| sys(MMAP, &[0, 4096, 3, MAP_SHARED, fd as u64, 0]);
    let put = |page: i64| unsafe { (page as *mut [u8; 6]).write_volatile(*b"mapped") };
    let unmap = |page: i64| sys(MUNMAP, &[page as u64, 4096]);
    // A file open to change, written through its memory, not mapped now.
    let change = |path: &CStr| {
        make(path, b"before");
        let fd = open(path, O_RDWR);
        let page = map(fd);
        put(page);
        unmap(page);
        fd
    };
    // Whether a new file made at `path` is empty, for one who may write to
    // it too.
    let clean = |path: &CStr| {
        let fd = open(path, O_RDWR | O_CREAT);
        let empty = holds(fd, b"") && number(fd).1 == 0;
        close(fd);
        empty && made(path, b"")
    };

    let fd = change(FILE);
    let renamed = rename(FILE, MOVED);
    close(fd);
    let kept = made(MOVED, b"mapped");
    let apart = clean(FILE);
    check(renamed == 0 && kept && apart, format_args!("changed through its memory, renamed ({renamed}), then closed: that's in it ({kept}), and not in a new file with its old name ({apart})"));

    sys(UNLINK, &[FILE.as_ptr() as u64]);
    let fd = change(FILE);
    let deleted = sys(UNLINK, &[FILE.as_ptr() as u64]);
    close(fd);
    let apart = clean(FILE);
    check(deleted == 0 && apart, format_args!("the same, deleted ({deleted}) before it's closed: a new file with its name is empty ({apart})"));

    let fd = change(MOVED);
    make(FILE, b"newer");
    let replaced = rename(FILE, MOVED);
    close(fd);
    let new = made(MOVED, b"newer");
    let fd = open(MOVED, O_RDWR);
    let new_to_write = holds(fd, b"newer");
    close(fd);
    let still = made(MOVED, b"newer");
    check(replaced == 0 && new && new_to_write && still, format_args!("the same, replaced ({replaced}) before it's closed: the new one is as it was ({new}, {new_to_write}, {still})"));

    // Mapped still, its descriptor closed: written anew by its name.
    make(FILE, b"before");
    let fd = open(FILE, O_RDWR);
    let page = map(fd);
    close(fd);
    put(page);
    let through = made(FILE, b"mapped");
    let fd = open(FILE, O_WRONLY | O_TRUNC);
    write(fd, b"anew");
    close(fd);
    unmap(page);
    let anew = made(FILE, b"anew");
    check(through && anew, format_args!("mapped, its descriptor closed: who opens it reads what's in the memory ({through}); written anew, it stays so when the memory goes ({anew})"));

    // The folder it's in renamed: it goes with it.
    sys(MKDIR, &[FOLDER.as_ptr() as u64, 0o755]);
    make(INSIDE, b"before");
    let fd = open(INSIDE, O_RDWR);
    let page = map(fd);
    close(fd);
    put(page);
    let other = c"/data/linuxtest-folder-2";
    let renamed = rename(FOLDER, other);
    unmap(page);
    let there = if renamed == 0 { c"/data/linuxtest-folder-2/moved.txt" } else { INSIDE };
    let kept = made(there, b"mapped");
    let into_itself = rename(if renamed == 0 { other } else { FOLDER }, if renamed == 0 { c"/data/linuxtest-folder-2/a" } else { c"/data/linuxtest-folder/a" });
    check(renamed == 0 && kept && into_itself == -EINVAL, format_args!("mapped, and its folder renamed ({renamed}): what was written is kept ({kept}); a folder into itself: {into_itself} (EINVAL)"));
    for path in [FILE, MOVED, there] {
        sys(UNLINK, &[path.as_ptr() as u64]);
    }
    sys(RMDIR, &[if renamed == 0 { other } else { FOLDER }.as_ptr() as u64]);
}

/// Programs that make, move, replace and lengthen the same files at the
/// same moment, round after round: whichever's first, what comes of it is
/// one of the two orders, whole. `times` as many rounds as in a usual run:
/// what goes wrong only when two do it within a moment takes many
/// (`linuxtest races 10`).
pub fn at_once(times: u32) {
    const LINK: &CStr = c"/data/linuxtest-link";
    const NEW_LINK: &CStr = c"/data/linuxtest-link-new";
    const LINKED: &CStr = c"/data/linuxtest-linked";
    const THROUGH: &CStr = c"/data/linuxtest-linked/moved.txt";
    let clear = || {
        for path in [FILE, MOVED, INSIDE, LINK, NEW_LINK, LINKED] {
            sys(UNLINK, &[path.as_ptr() as u64]);
        }
    };
    clear();
    sys(MKDIR, &[FOLDER.as_ptr() as u64, 0o755]);
    let page = shared_page();
    let words = unsafe { &*(page as *const [AtomicU32; 4]) };
    let reset = || words.iter().for_each(|word| word.store(0, SeqCst));
    // Both start `round` together (as closely as may be).
    let together = |round: u32| {
        words[3].fetch_add(1, SeqCst);
        let mut looks = 0;
        while words[3].load(SeqCst) < (round + 1) * 2 {
            looks += 1;
            if looks > 20_000 {
                sys(SCHED_YIELD, &[]);
            }
            core::hint::spin_loop();
        }
    };
    // Waits a moment, longer or shorter each time.
    let moment = |n: u32| (0..n.wrapping_mul(7) % 32 * 1500).for_each(|_| core::hint::spin_loop());
    // How many times the child, which tells it in its end, found it wrong.
    let wrong = |child: i64| match wait(child).1 {
        status if status & 0xff == 0 => status >> 8,
        _ => 255,
    };

    // Two write past the end of a file that's mapped, each its own part.
    const PIECE: usize = 64;
    let pieces = 8000 * times;
    let fd = open(FILE, O_RDWR | O_CREAT | O_TRUNC);
    write(fd, &[1; PIECE]);
    let mapped = sys(MMAP, &[0, 4096, 3, MAP_SHARED, fd as u64, 0]);
    let byte = |piece: u32| (piece % 250) as u8 + 1;
    let extend = |me: u32| {
        let mut failed = 0u64;
        for round in 0..pieces {
            let piece = 1 + round * 2 + me;
            together(round);
            failed += (write_at(fd, &[byte(piece); PIECE], piece as u64 * PIECE as u64) != PIECE as i64) as u64;
        }
        failed.min(200)
    };
    let child = fork_with(|| extend(1));
    let failed = extend(0) + wrong(child) as u64;
    let mut lost = 0;
    for piece in 1..=pieces * 2 {
        let mut data = [0u8; PIECE];
        let got = sys(PREAD64, &[fd as u64, data.as_mut_ptr() as u64, PIECE as u64, piece as u64 * PIECE as u64]);
        lost += (got != PIECE as i64 || data != [byte(piece); PIECE]) as u32;
    }
    sys(MUNMAP, &[mapped as u64, 4096]);
    close(fd);
    check(failed == 0 && lost == 0, format_args!("two writing past the end of a file that's mapped, {pieces} pieces each, both at once: {lost} lost, {failed} refused"));
    clear();

    // A link replaced by another, again and again: who opens it finds what
    // one of them leads to, and never the link itself, or nothing.
    let links = 200 * times;
    reset();
    make(FILE, b"one");
    make(INSIDE, b"two");
    let point = |link: &CStr, to: &CStr| {
        let made = sys(SYMLINK, &[to.as_ptr() as u64, NEW_LINK.as_ptr() as u64]);
        (made != 0 || rename(NEW_LINK, link) != 0) as u64
    };
    let failed = point(LINK, FILE) + point(LINKED, FOLDER);
    let child = fork_with(|| {
        let mut failed = 0;
        for round in 0..links {
            failed += point(LINK, if round % 2 == 0 { INSIDE } else { FILE }) + point(LINKED, FOLDER);
        }
        words[0].store(1, SeqCst);
        failed.min(200)
    });
    let (mut looks, mut bad) = (0, 0);
    while words[0].load(SeqCst) == 0 {
        let (data, len) = contents(LINK);
        bad += (&data[..len] != b"one" && &data[..len] != b"two") as u32;
        bad += !made(THROUGH, b"two") as u32;
        looks += 2;
    }
    let failed = failed + wrong(child) as u64;
    check(failed == 0 && bad == 0 && looks > 0, format_args!("links replaced {} times ({failed} failed), while another process opens files through them {looks} times: {bad} found something else", links * 2));
    clear();

    // Three taking turns with a lock file (O_EXCL), asking again and again
    // while it's there: one has it at a time.
    let turns = 60 * times;
    reset();
    let take_turns = || {
        let mut shared = 0;
        for _ in 0..turns {
            let fd = loop {
                let fd = open(MOVED, O_WRONLY | O_CREAT | O_EXCL);
                if fd >= 0 {
                    break fd;
                }
                if fd != -EEXIST {
                    return 200;
                }
            };
            shared += (words[1].fetch_add(1, SeqCst) != 0) as u64;
            sys(SCHED_YIELD, &[]);
            words[1].fetch_sub(1, SeqCst);
            close(fd);
            sys(UNLINK, &[MOVED.as_ptr() as u64]);
        }
        shared.min(100)
    };
    let children = [fork_with(take_turns), fork_with(take_turns)];
    let shared = take_turns() + children.map(wrong).iter().sum::<u32>() as u64;
    check(shared == 0, format_args!("three processes taking turns with a lock file, {turns} times each: {shared} times two had it at once"));

    // A finished file moved to a name just as another process opens that,
    // to make it if it isn't there (but not to empty it).
    let moves = 150 * times;
    reset();
    let child = fork_with(|| {
        let mut failed = 0;
        for round in 0..moves {
            make(MOVED, b"whole");
            together(round * 2);
            failed += (rename(MOVED, FILE) != 0) as u64;
            together(round * 2 + 1);
        }
        failed.min(200)
    });
    let (mut failed, mut cut) = (0, 0);
    for round in 0..moves {
        sys(UNLINK, &[FILE.as_ptr() as u64]);
        together(round * 2);
        moment(round);
        let fd = open(FILE, O_CREAT | [O_RDWR, O_WRONLY, 0][round as usize % 3]);
        failed += (fd < 0) as u32;
        close(fd);
        together(round * 2 + 1);
        cut += !made(FILE, b"whole") as u32;
    }
    let failed = failed + wrong(child);
    check(failed == 0 && cut == 0, format_args!("a file moved to a name while another process makes one there if there's none, {moves} times: {cut} emptied, {failed} refused"));

    // The same with RENAME_NOREPLACE and O_EXCL: one of the two is there
    // first, and stays.
    reset();
    let child = fork_with(|| {
        let at = -100i64 as u64;
        for round in 0..moves {
            make(MOVED, b"moved");
            together(round * 3);
            let moved = sys(RENAMEAT2, &[at, MOVED.as_ptr() as u64, at, FILE.as_ptr() as u64, 1]);
            words[2].store((moved == 0) as u32 | ((moved != 0 && moved != -EEXIST) as u32) << 1, SeqCst);
            together(round * 3 + 1);
            together(round * 3 + 2);
        }
        0
    });
    let mut bad = 0;
    let mut first = 0;
    for round in 0..moves {
        sys(UNLINK, &[FILE.as_ptr() as u64]);
        together(round * 3);
        moment(round);
        let fd = open(FILE, O_WRONLY | O_CREAT | O_EXCL);
        if fd >= 0 {
            write(fd, b"made");
            close(fd);
        }
        together(round * 3 + 1);
        let moved = words[2].load(SeqCst);
        first += (moved == 1) as u32;
        let right = match (fd >= 0, moved) {
            (true, 0) => made(FILE, b"made"),
            (false, 1) => fd == -EEXIST && made(FILE, b"moved"),
            _ => false,
        };
        bad += !right as u32;
        together(round * 3 + 2);
    }
    let bad = bad + wrong(child);
    check(bad == 0, format_args!("a file moved to a name if it's free (RENAME_NOREPLACE) while another process makes one there (O_EXCL), {moves} times: one does each time ({first} moved), {bad} not so"));
    clear();

    // One opening stays with one file, saved in place and replaced as it's
    // read: each file says which it is.
    let files = 150 * times;
    reset();
    let name = |n: u32| [b'a' + (n / 26 % 26) as u8, b'a' + (n % 26) as u8, b'.', b'1'];
    make(FILE, &name(0));
    let child = fork_with(|| {
        let mut failed = 0;
        for n in 1..=files {
            let fd = open(FILE, O_RDWR);
            failed += (write_at(fd, b"2", 3) != 1) as u64;
            close(fd);
            make(MOVED, &name(n));
            failed += (rename(MOVED, FILE) != 0) as u64;
        }
        words[0].store(1, SeqCst);
        failed.min(200)
    });
    let (mut openings, mut other) = (0, 0);
    while words[0].load(SeqCst) == 0 {
        let fd = open(FILE, 0);
        let mut first = [0u8; 4];
        let mut good = sys(PREAD64, &[fd as u64, first.as_mut_ptr() as u64, 4, 0]) == 4;
        for n in 0..8 {
            moment(openings + n);
            let mut again = [0u8; 4];
            good &= sys(PREAD64, &[fd as u64, again.as_mut_ptr() as u64, 4, 0]) == 4 && again[..3] == first[..3];
        }
        close(fd);
        openings += 1;
        other += !good as u32;
    }
    let failed = wrong(child);
    check(failed == 0 && other == 0 && openings > 0, format_args!("a file saved in place, then replaced, {files} times ({failed} failed), while another process reads each it opens 9 times: {other} of {openings} turned into another"));

    // Run while it's open to write (ETXTBSY), and once only a reader has it
    // (then it's what it says that's wrong).
    make(FILE, b"#!/data/linuxtest-none\n");
    let writer = open(FILE, O_RDWR);
    let reader = open(FILE, 0);
    let run = || {
        let argv = [FILE.as_ptr() as u64, 0];
        let child = fork_with(|| -sys(EXECVE, &[FILE.as_ptr() as u64, argv.as_ptr() as u64, argv[1..].as_ptr() as u64]) as u64);
        wait(child).1 >> 8
    };
    let written = run();
    close(writer);
    let read = run();
    close(reader);
    check(written == 26 && read == ENOENT as u32, format_args!("a program that's open to write isn't run ({written}: ETXTBSY); open to read, it is ({read}: its interpreter isn't there)"));

    // A new file, opened to write too, mapped private.
    clear();
    let fd = open(FILE, O_RDWR | O_CREAT);
    write(fd, b"mapped");
    let private = sys(MMAP, &[0, 4096, 1, 2, fd as u64, 0]);
    let shows = private > 0 && unsafe { *(private as *const [u8; 6]) } == *b"mapped";
    sys(MUNMAP, &[private as u64, 4096]);
    close(fd);
    check(shows, format_args!("a file just made, mapped private: what's written to it is there ({shows})"));

    sys(MUNMAP, &[page as u64, 4096]);
    clear();
    sys(RMDIR, &[FOLDER.as_ptr() as u64]);
}

/// Catches `signal`, a call it comes in the middle of going on after.
fn catch_and_go_on(signal: u64) {
    const SA_SIGINFO: u64 = 4;
    const SA_RESTORER: u64 = 0x0400_0000;
    const SA_RESTART: u64 = 0x1000_0000;
    let action = [handler as *const () as u64, SA_SIGINFO | SA_RESTORER | SA_RESTART, restorer as *const () as u64, 0];
    sys(RT_SIGACTION, &[signal, action.as_ptr() as u64, 0, 8]);
}

/// Waits for child `pid` as `wait` does, for some seconds at most: then
/// it's killed.
fn wait_a_while(pid: i64) -> u32 {
    let start = now_ms();
    while now_ms() < start + 4000 {
        let mut status = 0u32;
        if sys(WAIT4, &[pid as u64, &raw mut status as u64, 1, 0]) == pid {
            return status;
        }
        nap(5);
    }
    sys(KILL, &[pid as u64, 9]);
    wait(pid).1
}

const LOCKED: &CStr = c"/data/linuxtest-lock.txt";

/// A program killed just as the lock its threads wait for is let go of,
/// `rounds` times: none of them has it after that.
pub fn killed_waiting(rounds: u32) {
    const THREADS: usize = 12;
    extern "C" fn waits_for_it(fd: u64) {
        lock(fd as i64, F_SETLKW, F_WRLCK, 0, 0);
        nap(500);
    }
    let fd = open(LOCKED, O_RDWR | O_CREAT);
    let ready = Go::new();
    let mut left = 0;
    for _ in 0..rounds {
        lock(fd, F_SETLK, F_WRLCK, 0, 0);
        let child = fork_with(|| {
            let own = open(LOCKED, O_RDWR);
            let mut tids = [0u32; THREADS];
            for tid in &mut tids {
                spawn(waits_for_it, own as u64, stack(), tid);
            }
            nap(4);
            ready.say();
            nap(900);
            0
        });
        ready.wait();
        sys(KILL, &[child as u64, 9]);
        lock(fd, F_SETLK, F_UNLCK, 0, 0);
        wait(child);
        let (_, holder) = lock(fd, F_GETLK, F_WRLCK, 0, 0);
        left += (holder.kind != F_UNLCK) as u32;
    }
    check(left == 0, format_args!("a program killed while its threads wait for a lock: it's free then ({rounds} times, {THREADS} threads each; {left} times not)"));
    ready.close();
    close(fd);
}

/// Waiting for locks: signals that come meanwhile, two that wait for each
/// other, and programs that end while they wait.
pub fn waiting_for_locks() {
    let fd = open(LOCKED, O_RDWR | O_CREAT | O_TRUNC);
    let ready = Go::new();

    // A signal whose handler asks for it (SA_RESTART) doesn't end the wait.
    flock(fd, LOCK_EX);
    lock(fd, F_SETLK, F_WRLCK, 0, 0);
    let waits = |of_process: bool| {
        fork_with(|| {
            catch_and_go_on(SIGINT);
            let own = open(LOCKED, O_RDWR);
            ready.say();
            let got = if of_process { lock(own, F_SETLKW, F_WRLCK, 0, 0).0 } else { flock(own, LOCK_EX) };
            (got == 0) as u64 | (caught(SIGINT) as u64) << 1
        })
    };
    let children = [waits(false), waits(true)];
    ready.wait();
    ready.wait();
    nap(50);
    for child in children {
        sys(KILL, &[child as u64, SIGINT]);
    }
    nap(50);
    flock(fd, LOCK_UN);
    lock(fd, F_SETLK, F_UNLCK, 0, 0);
    let [by_flock, by_fcntl] = children.map(|child| wait_a_while(child) >> 8);
    check(by_flock == 3 && by_fcntl == 3, format_args!("a signal caught with SA_RESTART while waiting for a lock: the wait goes on, till it has it (flock: {by_flock}, fcntl: {by_fcntl})"));

    // Two that read, both to write: each lets go of what it has to wait.
    let go = Go::new();
    let upgrade = || {
        fork_with(|| {
            let own = open(LOCKED, O_RDWR);
            let first = flock(own, LOCK_SH);
            ready.say();
            go.wait();
            let second = flock(own, LOCK_EX);
            nap(5);
            flock(own, LOCK_UN);
            (first == 0 && second == 0) as u64
        })
    };
    let children = [upgrade(), upgrade()];
    ready.wait();
    ready.wait();
    go.say();
    go.say();
    let [a, b] = children.map(|child| wait_a_while(child));
    check(a == 1 << 8 && b == 1 << 8, format_args!("two that have a lock to read, both asking for it to write: one after the other gets it ({a:#x}, {b:#x})"));

    // One who had a lock to write waits to lock more, to read: who waits
    // to read what it had is told.
    let mut told = 0;
    let has_it = Go::new();
    while told < 10 {
        lock(fd, F_SETLK, F_WRLCK, 10, 10);
        // (It keeps what it has till the other has it too.)
        let had = fork_with(|| {
            let own = open(LOCKED, O_RDWR);
            lock(own, F_SETLK, F_WRLCK, 0, 10);
            ready.say();
            go.wait();
            let got = lock(own, F_SETLKW, F_RDLCK, 0, 20).0;
            has_it.wait();
            (got == 0) as u64
        });
        ready.wait();
        let reads = fork_with(|| {
            let own = open(LOCKED, O_RDWR);
            ready.say();
            let got = lock(own, F_SETLKW, F_RDLCK, 0, 5).0;
            has_it.say();
            (got == 0) as u64
        });
        ready.wait();
        // (Waiting before the other, it's told of the end of this one's
        // lock first, and finds the other's still there.)
        nap(20);
        go.say();
        nap(20);
        lock(fd, F_SETLK, F_UNLCK, 0, 0);
        let ends = [reads, had].map(wait_a_while);
        if ends != [1 << 8; 2] {
            break;
        }
        told += 1;
    }
    has_it.close();
    check(told == 10, format_args!("a lock to write made one to read, after a wait: who waits to read is told ({told} times of 10)"));

    killed_waiting(60);
    close(fd);
    ready.close();
    go.close();
    sys(UNLINK, &[LOCKED.as_ptr() as u64]);
}

/// What `saves` saves, beside a file that stays as it is (copied first, the
/// folder copied), and what tells it to stop.
const SAVED_IN: &CStr = c"/data/linuxtest-saves";
const SAVED: &CStr = c"/data/linuxtest-saves/big.bin";
const BESIDE: &CStr = c"/data/linuxtest-saves/a.bin";
const STOP: &CStr = c"/data/linuxtest-stop";
const SAVED_PIECE: usize = 64 << 10;
static mut PIECE: [u32; SAVED_PIECE / 4] = [0; SAVED_PIECE / 4];

/// How many pieces version `n` of the file has (8 MiB, or a little more).
fn pieces(n: u32) -> u64 {
    128 + n as u64 % 5
}

/// Saves version `n` of the file at `path`, as a program that has it open to
/// change does. Whether it could.
fn save_version(path: &CStr, n: u32) -> bool {
    let piece = unsafe { &mut *(&raw mut PIECE) };
    piece.fill(n);
    let fd = open(path, O_RDWR | O_CREAT);
    let mut ok = sys(FTRUNCATE, &[fd as u64, pieces(n) * SAVED_PIECE as u64]) == 0;
    for _ in 0..pieces(n) {
        ok &= sys(WRITE, &[fd as u64, piece.as_ptr() as u64, SAVED_PIECE as u64]) == SAVED_PIECE as i64;
    }
    ok & (sys(CLOSE, &[fd as u64]) == 0)
}

/// Which version the file at `path` is (0: none of them, or a mix); None if
/// it isn't there.
fn version_of(path: &[u8]) -> Option<u32> {
    let piece = unsafe { &mut *(&raw mut PIECE) };
    let fd = sys(OPEN, &[path.as_ptr() as u64, 0, 0]);
    if fd < 0 {
        return None;
    }
    let (mut version, mut read, mut same) = (0, 0, true);
    loop {
        let got = sys(READ, &[fd as u64, piece.as_mut_ptr() as u64, SAVED_PIECE as u64]);
        if got <= 0 {
            break;
        }
        if read == 0 {
            version = piece[0];
        }
        same &= piece[..got as usize / 4].iter().all(|&word| word == version);
        read += got as u64;
    }
    close(fd);
    Some(if same && read == pieces(version) * SAVED_PIECE as u64 { version } else { 0 })
}

/// `linuxtest saves`: saves a big file again and again, each time all of it
/// another number, till `linuxtest copies` says to stop: for Genesis's own
/// `copy` to copy meanwhile.
pub fn saves() {
    sys(UNLINK, &[STOP.as_ptr() as u64]);
    sys(MKDIR, &[SAVED_IN.as_ptr() as u64, 0o755]);
    let mut problems = !save_version(BESIDE, 5) as u32;
    let start = now_ms();
    let mut version = 0;
    while !there(STOP) && now_ms() < start + 180_000 {
        version += 1;
        problems += !save_version(SAVED, version) as u32;
        nap(40);
    }
    sys(UNLINK, &[STOP.as_ptr() as u64]);
    check(problems == 0 && version > 1, format_args!("a big file saved {version} times ({problems} problems)"));
}

/// `linuxtest copies N`: stops `linuxtest saves`, and looks at what `copy`
/// made of its folder meanwhile: /data/linuxtest-copy-01 to N (or, a copy of
/// its file alone, just that). Each file is one version of it, whole.
pub fn copies(count: u32) {
    make(STOP, b"stop");
    let start = now_ms();
    while there(STOP) && now_ms() < start + 20_000 {
        nap(20);
    }
    const NAME: &[u8] = b"/data/linuxtest-copy-00";
    let (mut whole, mut mixed, mut missing) = (0, 0, 0);
    for n in 1..=count {
        let mut name = [0u8; 40];
        name[..NAME.len()].copy_from_slice(NAME);
        name[NAME.len() - 2] += (n / 10) as u8;
        name[NAME.len() - 1] += (n % 10) as u8;
        let mut found = [None; 3];
        for (end, found) in [&b"/a.bin\0"[..], b"/big.bin\0", b"\0"].iter().zip(&mut found) {
            name[NAME.len()..NAME.len() + end.len()].copy_from_slice(end);
            *found = version_of(&name);
            sys(UNLINK, &[name.as_ptr() as u64]);
        }
        sys(RMDIR, &[name.as_ptr() as u64]);
        // (A folder opens too, with nothing to read in it.)
        match found {
            [None, None, None] => missing += 1,
            [None, None, Some(version)] if version > 0 => whole += 1,
            [Some(5), Some(version), _] if version > 0 => whole += 1,
            _ => mixed += 1,
        }
    }
    check(whole == count, format_args!("copied {count} times while a program saved what's copied: {whole} whole, {mixed} mixed up or cut short, {missing} not made"));
    for path in [SAVED, BESIDE] {
        sys(UNLINK, &[path.as_ptr() as u64]);
    }
    sys(RMDIR, &[SAVED_IN.as_ptr() as u64]);
}

/// `linuxtest full`: with the drive full (it fills it, so it's a test of
/// its own), a program whose file couldn't be saved is told, by `close` if
/// not before, and what it would have replaced is as it was.
pub fn full_drive() {
    const FILL: &CStr = c"/data/linuxtest-fill.bin";
    for path in [FILE, MOVED] {
        make(path, b"before");
    }
    let mut stat = [0u64; 15];
    sys(STATFS, &[c"/data".as_ptr() as u64, stat.as_mut_ptr() as u64]);
    let (block, free) = (stat[1], stat[4] * stat[1]);
    let left = 200 << 10;
    let mut to_fill = free.saturating_sub(left) / block * block;
    // (FAT's files are 4 GiB at most.)
    to_fill = to_fill.min((4 << 30) - block);
    let piece = unsafe { &*(&raw const PIECE) };
    let fd = open(FILL, O_WRONLY | O_CREAT | O_TRUNC);
    while to_fill > 0 {
        let count = to_fill.min(SAVED_PIECE as u64);
        if sys(WRITE, &[fd as u64, piece.as_ptr() as u64, count]) != count as i64 {
            break;
        }
        to_fill -= count;
    }
    let filled = sys(CLOSE, &[fd as u64]);
    sys(STATFS, &[c"/data".as_ptr() as u64, stat.as_mut_ptr() as u64]);
    let now = stat[4] * stat[1];
    check(filled == 0 && to_fill == 0 && now < 600 << 10, format_args!("the drive filled ({} MiB), {} KiB left", free >> 20, now >> 10));

    // More than fits, waiting to go to the drive when another opens it.
    let too_much = |path: &CStr| {
        let fd = open(path, O_WRONLY | O_TRUNC);
        for _ in 0..10 {
            sys(WRITE, &[fd as u64, piece.as_ptr() as u64, SAVED_PIECE as u64]);
        }
        fd
    };
    let writer = too_much(FILE);
    let reader = open(FILE, 0);
    let more = write(writer, b"more");
    let closed = sys(CLOSE, &[writer as u64]);
    close(reader);
    let kept = made(FILE, b"before");
    check(reader == -ENOSPC && more == -ENOSPC && closed == -ENOSPC && kept, format_args!("no room for what's written when another opens the file: it's told ({reader}), the writer's next write ({more}) and close ({closed}) too; the file is as it was ({kept})"));

    let writer = too_much(FILE);
    let renamed = rename(FILE, MOVED);
    let closed = sys(CLOSE, &[writer as u64]);
    let kept = made(FILE, b"before") && made(MOVED, b"before");
    check(renamed == -ENOSPC && closed == -ENOSPC && kept, format_args!("the same, renamed onto another: rename ({renamed}) and close ({closed}) say so, and both are as they were ({kept})"));

    // Through its memory, and as it's changed in place.
    let fd = open(FILE, O_RDWR);
    let grown = sys(FTRUNCATE, &[fd as u64, 700 << 10]);
    let closed = sys(CLOSE, &[fd as u64]);
    let kept = made(FILE, b"before");
    check(grown == 0 && closed == -ENOSPC && kept, format_args!("changed in place ({grown}), no room to save it: close says so ({closed}), and it's as it was ({kept})"));
    for path in [FILL, FILE, MOVED] {
        sys(UNLINK, &[path.as_ptr() as u64]);
    }
}

pub fn locks() {
    let fd = open(FILE, O_RDWR | O_CREAT | O_TRUNC);
    write(fd, b"0123456789");
    let parent = sys(GETPID, &[]) as i32;

    // A process's own lock keeps another process from that part, says who
    // has it, and isn't the child's (nor in its own way).
    let (mine, _) = lock(fd, F_SETLK, F_WRLCK, 2, 4);
    let (again, _) = lock(fd, F_SETLK, F_WRLCK, 0, 0);
    lock(fd, F_SETLK, F_UNLCK, 0, 2);
    lock(fd, F_SETLK, F_UNLCK, 6, 0);
    let child = fork_with(|| {
        let own = open(FILE, O_RDWR);
        let (refused, _) = lock(own, F_SETLK, F_WRLCK, 5, 1);
        let (_, holder) = lock(own, F_GETLK, F_RDLCK, 0, 0);
        let (beside, _) = lock(own, F_SETLK, F_WRLCK, 6, 0);
        let told = holder.kind == F_WRLCK && holder.start == 2 && holder.len == 4 && holder.pid == parent;
        ((refused == -EAGAIN || refused == -EACCES) as u64) | (told as u64) << 1 | ((beside == 0) as u64) << 2
    });
    let (_, status) = wait(child);
    // (The child has ended: what it had locked is free.)
    let (_, free) = lock(fd, F_GETLK, F_WRLCK, 6, 0);
    check(mine == 0 && again == 0 && status == 7 << 8 && free.kind == F_UNLCK, format_args!("fcntl locks: another process is refused that part, told who has it, and gets the part beside it ({:#x}); free once it ends", status >> 8));

    // Waiting for one (F_SETLKW), until it's let go of.
    let (ready, freed) = (Go::new(), AtomicU32::new(0));
    // (Memory shared with the child, to tell it's let go of by then.)
    let page = shared_page();
    let word = unsafe { &*(page as *const AtomicU32) };
    word.store(freed.load(SeqCst), SeqCst);
    let child = fork_with(|| {
        let own = open(FILE, O_RDWR);
        ready.say();
        let (got, _) = lock(own, F_SETLKW, F_WRLCK, 0, 0);
        (got == 0 && word.load(SeqCst) == 1) as u64
    });
    ready.wait();
    nap(50);
    word.store(1, SeqCst);
    // Closing any descriptor for the file lets go of the process's locks.
    close(open(FILE, 0));
    let (_, status) = wait(child);
    check(status == 1 << 8, format_args!("F_SETLKW waits till it's let go of (here by closing another descriptor for the file, as Linux has it)"));

    // A signal ends the wait.
    lock(fd, F_SETLK, F_WRLCK, 0, 0);
    let child = fork_with(|| {
        catch(SIGINT);
        ready.say();
        let own = open(FILE, O_RDWR);
        let (got, _) = lock(own, F_SETLKW, F_WRLCK, 0, 0);
        (got == -EINTR) as u64
    });
    ready.wait();
    nap(50);
    sys(KILL, &[child as u64, SIGINT]);
    let (_, status) = wait(child);
    check(status == 1 << 8, format_args!("a signal ends the wait for a lock (EINTR)"));
    lock(fd, F_SETLK, F_UNLCK, 0, 0);

    // Many may read, one alone may write; and a lock to write asks for a
    // file open to write.
    let child = fork_with(|| {
        let own = open(FILE, O_RDWR);
        lock(own, F_SETLK, F_RDLCK, 0, 0);
        ready.say();
        nap(2000);
        0
    });
    ready.wait();
    let (reading, _) = lock(fd, F_SETLK, F_RDLCK, 0, 0);
    let (writing, _) = lock(fd, F_SETLK, F_WRLCK, 0, 0);
    sys(KILL, &[child as u64, 9]);
    wait(child);
    let (alone, _) = lock(fd, F_SETLK, F_WRLCK, 0, 0);
    let only_read = open(FILE, 0);
    let (unwritable, _) = lock(only_read, F_SETLK, F_WRLCK, 0, 1);
    close(only_read);
    check(reading == 0 && writing == -EAGAIN && alone == 0 && unwritable == -EBADF, format_args!("locks to read are shared ({reading}), to write aren't ({writing}), till the other's killed ({alone}); not on a file open to read ({unwritable})"));

    // An opening's lock: two openings in one process are apart, and a dup
    // of one is the same.
    let other = open(FILE, O_RDWR);
    let (first, _) = lock(fd, F_OFD_SETLK, F_WRLCK, 0, 0);
    let (second, _) = lock(other, F_OFD_SETLK, F_WRLCK, 0, 0);
    let copy = sys(DUP, &[fd as u64]);
    let (through_copy, _) = lock(copy, F_OFD_SETLK, F_WRLCK, 0, 5);
    lock(fd, F_OFD_SETLK, F_UNLCK, 0, 0);
    let (then, _) = lock(other, F_OFD_SETLK, F_WRLCK, 0, 0);
    lock(other, F_OFD_SETLK, F_UNLCK, 0, 0);
    // (Closed while it's locked, too.)
    let third = open(FILE, O_RDWR);
    lock(third, F_OFD_SETLK, F_WRLCK, 0, 0);
    let (kept, _) = lock(other, F_OFD_SETLK, F_WRLCK, 0, 0);
    close(third);
    let (closed, _) = lock(other, F_OFD_SETLK, F_WRLCK, 0, 0);
    lock(other, F_OFD_SETLK, F_UNLCK, 0, 0);
    check(first == 0 && second == -EAGAIN && through_copy == 0 && then == 0 && kept == -EAGAIN && closed == 0, format_args!("an opening's locks (F_OFD_SETLK): kept from another opening ({second}, {kept}), shared by a dup, free once unlocked ({then}) or closed ({closed})"));

    // `flock`: the same, for all of the file, until the last descriptor for
    // the opening is closed.
    let first = flock(fd, LOCK_EX);
    let second = flock(other, LOCK_SH | LOCK_NB);
    close(fd);
    let held = flock(other, LOCK_SH | LOCK_NB);
    close(copy);
    let then = flock(other, LOCK_SH | LOCK_NB);
    let undone = flock(other, LOCK_UN);
    check(first == 0 && second == -EAGAIN && held == -EAGAIN && then == 0 && undone == 0, format_args!("flock: kept from another opening ({second}), also while a dup is open ({held}), free once that's closed ({then})"));
    close(other);
    ready.close();
    sys(MUNMAP, &[page as u64, 4096]);
    sys(UNLINK, &[FILE.as_ptr() as u64]);
}

pub fn clock() {
    // The time of day never steps back, nor falls behind the clock that
    // counts from the start. (Over more than two of its seconds. It may
    // step ahead: in a virtual machine on a busy computer the timer loses
    // time, and the clock chip then puts it right.)
    let read = |clock: u64| {
        let mut time = [0u64; 2];
        sys(CLOCK_GETTIME, &[clock, time.as_mut_ptr() as u64]);
        (time[0] * 1_000_000 + time[1] / 1000) as i64
    };
    let (from, steady) = (read(0), read(1));
    let (mut last, mut back, mut behind, mut ahead) = (from, 0, 0, 0);
    while read(1) - steady < 2_300_000 {
        let now = read(0);
        back = back.max(last - now);
        last = now;
        let apart = (now - from) - (read(1) - steady);
        (behind, ahead) = (behind.max(-apart), ahead.max(apart));
        nap(1);
    }
    check(back == 0 && behind < 100_000, format_args!("the time of day for 2.3 s: never steps back (by at most {back} us), nor falls behind the steady clock (by at most {} ms; ahead by {} ms, put right by the clock chip)", behind / 1000, ahead / 1000));
}

/// Looks a file up again and again (`stat`) until the time at the first
/// word, and adds how often to the second.
extern "C" fn asker(words: u64) {
    let words = unsafe { &*(words as *const [core::sync::atomic::AtomicU64; 2]) };
    let mut done = 0;
    while time_of_day_us() < words[0].load(SeqCst) as i64 {
        let mut record = [0u64; 18];
        done += (sys(STAT, &[c"/etc/passwd".as_ptr() as u64, record.as_mut_ptr() as u64]) == 0) as u64;
    }
    words[1].fetch_add(done, SeqCst);
}

fn time_of_day_us() -> i64 {
    let mut time = [0u64; 2];
    sys(CLOCK_GETTIME, &[0, time.as_mut_ptr() as u64]);
    (time[0] * 1_000_000 + time[1] / 1000) as i64
}

/// Many threads asking the kernel for something at once get, together, about
/// as much done as one alone (or more, with several processors). They all
/// need the same locks in it, for a moment: if one loses its turn while it
/// has a lock, the others mustn't spend theirs waiting for it.
pub fn crowd() {
    use core::sync::atomic::AtomicU64;
    const COUNT: usize = 100;
    const STACK: u64 = 16 << 10;
    static WORDS: [AtomicU64; 2] = [AtomicU64::new(0), AtomicU64::new(0)];
    static mut TIDS: [u32; COUNT] = [0; COUNT];
    let stacks = sys(MMAP, &[0, STACK * COUNT as u64, 3, 0x22, u64::MAX, 0]) as u64;
    let tid = |i: usize| unsafe { (&raw mut TIDS as *mut u32).add(i) };
    let done_by = |threads: usize| {
        WORDS[1].store(0, SeqCst);
        let from = time_of_day_us();
        WORDS[0].store(from as u64 + 1_000_000, SeqCst);
        let started = (0..threads).take_while(|&i| spawn(asker, WORDS.as_ptr() as u64, stacks + STACK * (i as u64 + 1), tid(i)) > 0).count();
        (0..started).for_each(|i| join(tid(i)));
        // (A second, by the time each thread that's had to wait ends.)
        let took = (time_of_day_us() - from).max(1) as u64;
        (if started == threads { WORDS[1].load(SeqCst) * 1_000_000 / took } else { 0 }, took / 1000)
    };
    let (alone, _) = done_by(1);
    let (together, took) = done_by(COUNT);
    sys(MUNMAP, &[stacks, STACK * COUNT as u64]);
    check(alone > 0 && together >= alone / 3, format_args!("a file looked up by one thread {alone} times a second, by {COUNT} at once {together} times in all ({took} ms)"));
}

/// Waits (in a futex) until the word at `gate` isn't 0, having counted
/// itself in the word after it.
extern "C" fn waiter(gate: u64) {
    let words = gate as *const AtomicU32;
    let (gate, count) = unsafe { (&*words, &*words.add(1)) };
    count.fetch_add(1, SeqCst);
    while gate.load(SeqCst) == 0 {
        sys(FUTEX, &[gate.as_ptr() as u64, 0x80, 0, 0]);
    }
    count.fetch_sub(1, SeqCst);
}

pub fn many_threads() {
    const COUNT: usize = 400;
    const STACK: u64 = 16 << 10;
    static WORDS: [AtomicU32; 2] = [AtomicU32::new(0), AtomicU32::new(0)];
    static mut TIDS: [u32; COUNT] = [0; COUNT];
    let stacks = sys(MMAP, &[0, STACK * COUNT as u64, 3, 0x22, u64::MAX, 0]) as u64;
    let tid = |i: usize| unsafe { (&raw mut TIDS as *mut u32).add(i) };
    let free = free_ram();
    let mut started = 0;
    let mut refused = 0;
    for i in 0..COUNT {
        match spawn(waiter, WORDS.as_ptr() as u64, stacks + STACK * (i as u64 + 1), tid(i)) {
            id if id > 0 => started += 1,
            error => {
                refused = error;
                break;
            }
        }
    }
    let since = now_ms();
    while (WORDS[1].load(SeqCst) as usize) < started && now_ms() - since < 5000 {
        nap(5);
    }
    let running = WORDS[1].load(SeqCst) as usize;
    // (The computer's memory: the kernel's part of each thread, and the page
    // or so of its stack it's touched.)
    let each = free.saturating_sub(free_ram()) / 1024 / COUNT as u64;
    let before = now_ms();
    WORDS[0].store(1, SeqCst);
    sys(FUTEX, &[WORDS[0].as_ptr() as u64, 0x81, i32::MAX as u64]);
    (0..started).for_each(|i| join(tid(i)));
    let took = now_ms() - before;
    let left = WORDS[1].load(SeqCst);
    sys(MUNMAP, &[stacks, STACK * COUNT as u64]);
    check(started == COUNT && running == COUNT && left == 0, format_args!("{running} of {COUNT} threads at once in one process ({refused}), about {each} KB of memory each, all woken by one call and ended ({took} ms)"));
}

/// `process_vm_readv` (or, if `write`, `process_vm_writev`): `ours` and
/// `theirs` are pieces of memory, each an address and a size.
fn peer(pid: i64, ours: &[[u64; 2]], theirs: &[[u64; 2]], write: bool) -> i64 {
    let call = if write { PROCESS_VM_WRITEV } else { PROCESS_VM_READV };
    sys(call, &[pid as u64, ours.as_ptr() as u64, ours.len() as u64, theirs.as_ptr() as u64, theirs.len() as u64, 0])
}

pub fn another_programs_memory() {
    const PAGE: u64 = 4096;
    // Three pages to write (the third never touched before the parent does),
    // one only to read, and one that isn't there.
    let pages = sys(MMAP, &[0, 5 * PAGE, 3, 0x22, u64::MAX, 0]) as u64;
    sys(MPROTECT, &[pages + 3 * PAGE, PAGE, 1]);
    sys(MUNMAP, &[pages + 4 * PAGE, PAGE]);
    let across = pages + PAGE - 5;
    let bytes = |at: u64, len: usize| unsafe { core::slice::from_raw_parts_mut(at as *mut u8, len) };
    bytes(across, 12).copy_from_slice(b"the parent's");

    let (ready, go) = (Go::new(), Go::new());
    let pid = fork_with(|| {
        bytes(across, 12).copy_from_slice(b"the child's!");
        ready.say();
        go.wait();
        (bytes(pages + 2 * PAGE + 100, 9) != b"for you, ") as u64 + 2 * (bytes(pages + 9, 5) != b"child") as u64
    });
    ready.wait();

    // Read in two pieces, over the end of a page; the parent's own stays.
    let mut got = [0u8; 12];
    let at = got.as_mut_ptr() as u64;
    let read = peer(pid, &[[at, 3], [at + 3, 0], [at + 3, 9]], &[[across, 12]], false);
    check(read == 12 && &got == b"the child's!" && bytes(across, 12) == b"the parent's", format_args!("process_vm_readv: {read} bytes of a child's memory (\"{}\"), its own as it was", core::str::from_utf8(&got).unwrap_or("?")));

    // Written, one piece into two places.
    let text = b"for you, child";
    let wrote = peer(pid, &[[text.as_ptr() as u64, 14]], &[[pages + 2 * PAGE + 100, 9], [pages + 9, 5]], true);
    let untouched = bytes(pages + 2 * PAGE + 100, 9).iter().all(|&b| b == 0);
    let refused = [
        // Only to be read; not there; no such flags.
        peer(pid, &[[text.as_ptr() as u64, 4]], &[[pages + 3 * PAGE, 4]], true),
        peer(pid, &[[at, 4]], &[[pages + 4 * PAGE, 4]], false),
        sys(PROCESS_VM_READV, &[pid as u64, [[at, 4u64]].as_ptr() as u64, 1, [[across, 4u64]].as_ptr() as u64, 1, 1]),
    ];
    go.say();
    let status = wait(pid).1;
    check(wrote == 14 && untouched && status == 0, format_args!("process_vm_writev: {wrote} bytes into two places in the child's, which finds them there ({status:#x})"));

    // What's there before what isn't counts (its own memory, here).
    let me = sys(GETPID, &[]);
    let mut part = [1u8; 64];
    let some = peer(me, &[[part.as_mut_ptr() as u64, 64]], &[[pages + 4 * PAGE - 40, 64]], false);
    let gone = peer(pid, &[[at, 4]], &[[across, 4]], false);
    check(
        refused == [-EFAULT, -EFAULT, -EINVAL] && some == 40 && part[39] == 0 && part[40] == 1 && gone == -ESRCH,
        format_args!("what the child couldn't write or read itself is refused ({}, {}), as are flags ({}) and one that's ended ({gone}); of memory that ends, what's there ({some} of 64)", refused[0], refused[1], refused[2]),
    );
    sys(MUNMAP, &[pages, 4 * PAGE]);
    ready.close();
    go.close();
}
