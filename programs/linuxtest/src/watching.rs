//! Hearing what's done to files (inotify): what's told, and in what order,
//! of a file made, written, read, moved and deleted, to who watches it and
//! to who watches its folder; by poll and epoll; and what another process
//! does.
//!
//! `linuxtest watch` hears what Genesis's own programs do: it watches /data,
//! and what's done there to files named `told...` (typed in Genesis's
//! terminal, meanwhile) is held to what such a program would hear on Linux.

use super::*;

const INOTIFY_INIT: u64 = 253;
const INOTIFY_ADD_WATCH: u64 = 254;
const INOTIFY_RM_WATCH: u64 = 255;
const INOTIFY_INIT1: u64 = 294;
const CHMOD: u64 = 90;
const FIONREAD: u64 = 0x541B;
const NONBLOCK: u64 = 0o4000;
const O_WRONLY: u64 = 0o1;
const O_CREAT: u64 = 0o100;
const EBADF: i64 = 9;

/// Everything that can be asked for, and the flags beside it.
const ALL: u64 = 0xFFF;
const ONLY_FOLDER: u64 = 0x100_0000;
const ONLY_NEW: u64 = 0x1000_0000;
const TOO: u64 = 0x2000_0000;
const ONCE: u64 = 0x8000_0000;

const NAMES: [&str; 16] = [
    "read", "written", "attributes", "closed-written", "closed", "opened", "moved-from", "moved-to", "made", "deleted", "self-deleted", "self-moved", "?", "unmounted",
    "lost", "ended",
];

/// What was heard, in words: `folder:made+folder sub, file:self-moved`...
struct Heard {
    text: Out,
    /// The numbers that go with moves: each pair's the same, and not 0.
    pairs: [u32; 2],
}

impl Heard {
    fn text(&self) -> &str {
        core::str::from_utf8(&self.text.line[..self.text.len]).unwrap_or("?")
    }
}

/// Reads all that waits at `fd`, its watches named as `watches` says; only
/// what's done to names that start with `only`.
fn hear_only(fd: i64, watches: &[(i64, &str)], only: &str) -> Heard {
    let mut heard = Heard { text: Out::new(), pairs: [0; 2] };
    let mut buffer = [0u32; 256];
    loop {
        let got = sys(READ, &[fd as u64, buffer.as_mut_ptr() as u64, 1024]);
        if got <= 0 {
            return heard;
        }
        let mut at = 0;
        while at + 4 <= got as usize / 4 {
            let [id, what, pair, len] = [buffer[at], buffer[at + 1], buffer[at + 2], buffer[at + 3]];
            let name = if len > 0 { unsafe { text(buffer.as_ptr().add(at + 4) as u64) } } else { "" };
            at += 4 + len as usize / 4;
            if !name.starts_with(only) {
                continue;
            }
            let who = watches.iter().find(|(watch, _)| *watch == id as i32 as i64).map_or("?", |(_, who)| who);
            let _ = write!(heard.text, "{}{who}:", if heard.text.len > 0 { ", " } else { "" });
            for (bit, word) in NAMES.iter().enumerate().filter(|(bit, _)| what & 1 << bit != 0) {
                let _ = write!(heard.text, "{word}");
                if bit == 6 || bit == 7 {
                    heard.pairs[bit - 6] = pair;
                }
            }
            let _ = write!(heard.text, "{}{}{name}", if what & 0x4000_0000 != 0 { "+folder" } else { "" }, if name.is_empty() { "" } else { " " });
        }
    }
}

fn hear(fd: i64, watches: &[(i64, &str)]) -> Heard {
    hear_only(fd, watches, "")
}

fn watch(fd: i64, path: &core::ffi::CStr, what: u64) -> i64 {
    sys(INOTIFY_ADD_WATCH, &[fd as u64, path.as_ptr() as u64, what])
}

/// Makes the file at `path` and writes to it, in two goes.
fn write_file(path: &core::ffi::CStr) {
    let fd = sys(OPEN, &[path.as_ptr() as u64, O_WRONLY | O_CREAT, 0o644]) as u64;
    for _ in 0..2 {
        sys(WRITE, &[fd, b"some words\n".as_ptr() as u64, 11]);
    }
    sys(CLOSE, &[fd]);
}

fn heard_as(heard: &Heard, wanted: &str, what: &str) {
    match heard.text() == wanted {
        true => check(true, format_args!("inotify: {what}: {wanted}")),
        false => check(false, format_args!("inotify: {what}: heard {:?}, not {wanted:?}", heard.text())),
    }
}

pub fn run() {
    let (folder, first, second, third, sub) = (c"/data/linuxtest-watched", c"/data/linuxtest-watched/first", c"/data/linuxtest-watched/second", c"/data/linuxtest-watched/third", c"/data/linuxtest-watched/sub");
    let at = |path: &core::ffi::CStr| path.as_ptr() as u64;
    [first, second, third].iter().for_each(|path| {
        sys(UNLINK, &[at(path)]);
    });
    sys(MKDIR, &[at(folder), 0o755]);

    let fd = sys(INOTIFY_INIT1, &[NONBLOCK]);
    let mut byte = [0u8; 64];
    let empty = sys(READ, &[fd as u64, byte.as_mut_ptr() as u64, 64]);
    let on_folder = watch(fd, folder, ALL);
    check(fd >= 0 && empty == -EAGAIN && on_folder == 1, format_args!("inotify: a descriptor ({fd}) with nothing to read ({empty}), and its first watch ({on_folder})"));
    let mut watches = [(on_folder, "folder"), (0, "first"), (0, "third")];

    write_file(first);
    heard_as(&hear(fd, &watches), "folder:made first, folder:opened first, folder:written first, folder:closed-written first", "a file made and written");

    watches[1].0 = watch(fd, first, ALL);
    let file = sys(OPEN, &[at(first), 0, 0]) as u64;
    sys(READ, &[file, byte.as_mut_ptr() as u64, 5]);
    sys(CLOSE, &[file]);
    let wanted = "folder:opened first, first:opened, folder:read first, first:read, folder:closed first, first:closed";
    heard_as(&hear(fd, &watches), wanted, "a file read");

    let moved = sys(RENAME, &[at(first), at(second)]);
    let heard = hear(fd, &watches);
    heard_as(&heard, "folder:moved-from first, folder:moved-to second, first:self-moved", "a file moved");
    check(moved == 0 && heard.pairs[0] != 0 && heard.pairs[0] == heard.pairs[1], format_args!("inotify: a move's halves have one number ({:?})", heard.pairs));

    // (Watched on, under its new name.)
    sys(CHMOD, &[at(second), 0o600]);
    heard_as(&hear(fd, &watches), "folder:attributes second, first:attributes", "its attributes set");

    // Another file takes its name; then that's deleted.
    write_file(third);
    hear(fd, &watches);
    watches[2].0 = watch(fd, third, ALL);
    sys(RENAME, &[at(third), at(second)]);
    let wanted = "folder:moved-from third, folder:moved-to second, first:attributes, third:self-moved, first:self-deleted, first:ended";
    heard_as(&hear(fd, &watches), wanted, "a file replaced by another");
    sys(UNLINK, &[at(second)]);
    heard_as(&hear(fd, &watches), "third:attributes, folder:deleted second, third:self-deleted, third:ended", "a file deleted");

    // One deleted while it's open: gone once it's closed.
    write_file(first);
    hear(fd, &watches);
    watches[1].0 = watch(fd, first, 0x400);
    let file = sys(OPEN, &[at(first), 0, 0]) as u64;
    hear(fd, &watches);
    sys(UNLINK, &[at(first)]);
    let still = hear(fd, &watches);
    sys(CLOSE, &[file]);
    heard_as(&still, "folder:deleted first", "a file deleted while it's open");
    heard_as(&hear(fd, &watches), "first:self-deleted, first:ended", "that file closed");

    sys(MKDIR, &[at(sub), 0o755]);
    sys(RMDIR, &[at(sub)]);
    heard_as(&hear(fd, &watches), "folder:made+folder sub, folder:deleted+folder sub", "a folder made and deleted");

    refusals(fd, on_folder, folder, first);
    waiting(folder, first);

    // The folder itself, and all with it.
    let on_folder = watch(fd, folder, ALL);
    sys(RMDIR, &[at(folder)]);
    heard_as(&hear(fd, &[(on_folder, "folder")]), "folder:self-deleted, folder:ended", "the folder deleted");
    sys(CLOSE, &[fd as u64]);
}

/// What's refused, and the flags that change how a watch is made.
fn refusals(fd: i64, on_folder: i64, folder: &core::ffi::CStr, file: &core::ffi::CStr) {
    write_file(file);
    hear(fd, &[]);
    let wrong = [
        sys(INOTIFY_INIT1, &[1]),
        watch(fd, folder, 0),
        watch(0, folder, ALL),
        watch(999, folder, ALL),
        watch(fd, c"/data/linuxtest-watched/none", ALL),
        watch(fd, file, ALL | ONLY_FOLDER),
        watch(fd, folder, ALL | ONLY_NEW),
        watch(fd, folder, ALL | ONLY_NEW | TOO),
        sys(INOTIFY_RM_WATCH, &[fd as u64, 77]),
        sys(INOTIFY_RM_WATCH, &[0, 1]),
    ];
    let wanted = [-EINVAL, -EINVAL, -EINVAL, -EBADF, -ENOENT, -ENOTDIR, -EEXIST, -EINVAL, -EINVAL, -EINVAL];
    check(wrong == wanted, format_args!("inotify: what's refused: {wrong:?}"));

    // The same watch again: its number stays, what it's for changes.
    let again = [watch(fd, folder, 0x100), watch(fd, folder, 0x200 | TOO)];
    sys(UNLINK, &[file.as_ptr() as u64]);
    write_file(file);
    let mut bytes = 0i32;
    sys(IOCTL, &[fd as u64, FIONREAD, &raw mut bytes as u64]);
    let mut small = [0u8; 20];
    let short = sys(READ, &[fd as u64, small.as_mut_ptr() as u64, 20]);
    check(again == [on_folder; 2] && bytes == 64 && short == -EINVAL, format_args!("inotify: a watch changed keeps its number ({again:?}); {bytes} bytes wait; too short a read is refused ({short})"));
    heard_as(&hear(fd, &[(on_folder, "folder")]), "folder:deleted first, folder:made first", "only what's asked for");

    // Once, and ended.
    let once = watch(fd, file, 0x20 | ONCE);
    for _ in 0..2 {
        sys(CLOSE, &[sys(OPEN, &[file.as_ptr() as u64, 0, 0]) as u64]);
    }
    let removed = [sys(INOTIFY_RM_WATCH, &[fd as u64, on_folder as u64]), sys(INOTIFY_RM_WATCH, &[fd as u64, on_folder as u64])];
    sys(UNLINK, &[file.as_ptr() as u64]);
    heard_as(&hear(fd, &[(on_folder, "folder"), (once, "once")]), "once:opened, once:ended, folder:ended", "a watch for one time, and one taken away");
    check(removed == [0, -EINVAL], format_args!("inotify: a watch taken away, and again: {removed:?}"));
}

/// Waits for what another process does: with poll, with epoll, and in read.
fn waiting(folder: &core::ffi::CStr, file: &core::ffi::CStr) {
    let fd = sys(INOTIFY_INIT, &[]);
    let id = watch(fd, folder, 0x100);
    let mut polled = [fd as u64 & 0xFFFF_FFFF | 1 << 32];
    let idle = sys(POLL, &[polled.as_mut_ptr() as u64, 1, 0]);
    let epfd = sys(EPOLL_CREATE1, &[0]);
    let wanted = epoll_event(1, 0x77);
    sys(EPOLL_CTL, &[epfd as u64, 1, fd as u64, wanted.as_ptr() as u64]);
    let (idle_too, _, _) = epoll_wait(epfd, 0);
    let mut buffer = [0u32; 64];
    let mut good = [false; 3];
    for (way, good) in good.iter_mut().enumerate() {
        let child = fork_with(|| {
            nap(60);
            write_file(file);
            sys(UNLINK, &[file.as_ptr() as u64]) as u64
        });
        let ready = match way {
            0 => sys(POLL, &[polled.as_mut_ptr() as u64, 1, 10_000]),
            1 => epoll_wait(epfd, 10_000).0,
            _ => 1,
        };
        let got = sys(READ, &[fd as u64, buffer.as_mut_ptr() as u64, 256]);
        *good = ready == 1 && got == 32 && buffer[0] as i64 == id && buffer[1] == 0x100;
        wait(child);
    }
    sys(CLOSE, &[epfd as u64]);
    sys(CLOSE, &[fd as u64]);
    check(idle == 0 && idle_too == 0 && good == [true; 3], format_args!("inotify: another process's file is heard of by poll, by epoll and in read: {good:?}"));
}

/// `linuxtest watch`: see the top. It ends once `told-last` is deleted.
pub fn others() {
    let fd = sys(INOTIFY_INIT1, &[0]);
    let id = watch(fd, c"/data", 0xFC8);
    say!("linuxtest: watching /data ({id})");
    let mut all = Out::new();
    let until = time::now() + 240_000_000_000;
    while !core::str::from_utf8(&all.line[..all.len]).unwrap_or("").contains("deleted told-last") && time::now() < until {
        let mut polled = [fd as u64 & 0xFFFF_FFFF | 1 << 32];
        if sys(POLL, &[polled.as_mut_ptr() as u64, 1, 1000]) != 1 {
            continue;
        }
        // (One read's worth: `hear` reads till nothing waits.)
        sys(FCNTL, &[fd as u64, 4, NONBLOCK]);
        let heard = hear_only(fd, &[(id, "data")], "told");
        if heard.text.len > 0 {
            say!("linuxtest: heard {}", heard.text());
            let _ = write!(all, "{}, ", heard.text());
        }
    }
    let all = core::str::from_utf8(&all.line[..all.len]).unwrap_or("");
    let mut rest = all;
    // (In this order; what's between them depends on how each is written.)
    let wanted = ["made+folder told-folder", "made told-first", "closed-written told-first", "moved-from told-first", "moved-to told-last", "deleted+folder told-folder", "deleted told-last"];
    let missing = wanted.iter().find(|&&want| match rest.find(want) {
        Some(at) => {
            rest = &rest[at + want.len()..];
            false
        }
        None => true,
    });
    check(missing.is_none(), format_args!("inotify: what Genesis's own programs do is heard of (missing: {missing:?})"));
}
