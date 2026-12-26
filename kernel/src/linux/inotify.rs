//! Hearing what's done to files (`inotify`): a descriptor that watches
//! files and folders, read for what's been done to them, or waited on with
//! `poll`, `select` or epoll. A desktop's file manager and settings, a build
//! tool that builds again, `tail -f` and `inotifywait` use it. Who tells it,
//! and what, is `fs::watch`'s; here are Linux's calls and records.

use alloc::string::String;
use alloc::sync::Arc;

use super::{EAGAIN, EBADF, EEXIST, EINTR, EINVAL, ENOSPC, ENOTDIR, ERESTART, Errno, exists, find, paths, signals};
use crate::files::OpenFile;
use crate::fs::watch::{self, Again, Event, Watcher};
use crate::process::Process;
use crate::{fs, scheduler};

/// `inotify_add_watch`'s flags, besides what's to be told (`watch::ALL`):
/// only a folder, not where a link points, the old watch's too, and only if
/// there's none.
const IN_ONLYDIR: u32 = 0x100_0000;
const IN_DONT_FOLLOW: u32 = 0x200_0000;
/// (Not of what's in the folder once it's deleted: here, never.)
const IN_EXCL_UNLINK: u32 = 0x400_0000;
const IN_MASK_CREATE: u32 = 0x1000_0000;
const IN_MASK_ADD: u32 = 0x2000_0000;
/// All that may be asked for (what's told unasked too, as on Linux).
const KNOWN: u32 = watch::ALL | watch::UNMOUNTED | watch::LOST | watch::ENDED | watch::FOLDER | watch::ONCE | IN_ONLYDIR | IN_DONT_FOLLOW | IN_EXCL_UNLINK | IN_MASK_CREATE | IN_MASK_ADD;

/// An `inotify_event`, before the name.
const RECORD: usize = 16;

/// `inotify_init1` (and `inotify_init`): a descriptor that watches nothing
/// yet.
pub fn create(process: &Process, flags: u64) -> Result<u64, Errno> {
    const IN_NONBLOCK: u64 = 0o4000;
    const IN_CLOEXEC: u64 = 0o2000000;
    if flags & !(IN_NONBLOCK | IN_CLOEXEC) != 0 {
        return Err(EINVAL);
    }
    let mut files = process.files.lock();
    let file = crate::files::shared_with(OpenFile::Watcher(Arc::new(Watcher::new())), (flags & IN_NONBLOCK) as u32);
    let fd = files.add_shared(file, 0).map_err(super::errno)?;
    files.set_close_on_exec(fd, flags & IN_CLOEXEC != 0);
    Ok(fd)
}

fn watcher_of(process: &Process, fd: u64) -> Result<Arc<Watcher>, Errno> {
    let file = process.files.lock().get(fd).map_err(|_| EBADF)?;
    match &*file.lock() {
        OpenFile::Watcher(watcher) => Ok(watcher.clone()),
        _ => Err(EINVAL),
    }
}

/// `inotify_add_watch`: watches the file or folder named at `path` for what
/// `mask` says. Returns the watch's number.
pub fn add(process: &Process, fd: u64, path: u64, mask: u32) -> Result<u64, Errno> {
    if mask == 0 || mask & !KNOWN != 0 || mask & (IN_MASK_ADD | IN_MASK_CREATE) == IN_MASK_ADD | IN_MASK_CREATE {
        return Err(EINVAL);
    }
    let watcher = watcher_of(process, fd)?;
    let path = find(&super::asked_at(process, super::AT_FDCWD, path)?, mask & IN_DONT_FOLLOW == 0)?;
    exists(process, &path)?;
    if mask & IN_ONLYDIR != 0 && !fs::is_dir(&path) && !super::is_folder(process, &path) {
        return Err(ENOTDIR);
    }
    // (What's made at the top is made in the Linux folder.)
    let place = if path == "/" { paths::LINUX_FOLDER } else { &path };
    let again = match mask {
        _ if mask & IN_MASK_ADD != 0 => Again::Too,
        _ if mask & IN_MASK_CREATE != 0 => Again::Refuse,
        _ => Again::Instead,
    };
    watcher.watch(place, mask & (watch::ALL | watch::ONCE), again).map(|id| id as u64).map_err(|problem| match problem {
        watch::ALREADY => EEXIST,
        _ => ENOSPC,
    })
}

/// `inotify_rm_watch`: ends the watch with the number `id`.
pub fn remove(process: &Process, fd: u64, id: i32) -> Result<u64, Errno> {
    match watcher_of(process, fd)?.end(id) {
        true => Ok(0),
        false => Err(EINVAL),
    }
}

/// The name an event gives, as the program knows it, and how much room its
/// record takes: the name, and NULs up to a whole number of 16 bytes.
fn name_and_size(event: &Event) -> (String, usize) {
    let name = paths::unescape(&event.name);
    let size = RECORD + if name.is_empty() { 0 } else { (name.len() + 1).next_multiple_of(RECORD) };
    (name, size)
}

/// Reads the events that wait into `buffer`: as many whole ones as fit.
pub fn read(watcher: &Watcher, buffer: &mut [u8], nonblocking: bool, slot: usize) -> Result<usize, Errno> {
    loop {
        let mut used = 0;
        let taken = watcher.read(|event| {
            let (name, size) = name_and_size(event);
            let Some(record) = buffer.get_mut(used..used + size) else { return false };
            record.fill(0);
            for (at, word) in [event.id as u32, event.what, event.pair, (size - RECORD) as u32].iter().enumerate() {
                record[at * 4..at * 4 + 4].copy_from_slice(&word.to_le_bytes());
            }
            record[RECORD..RECORD + name.len()].copy_from_slice(name.as_bytes());
            used += size;
            true
        });
        match taken {
            // (Not even one fits.)
            Some(0) => return Err(EINVAL),
            Some(_) => return Ok(used),
            None if nonblocking => return Err(EAGAIN),
            None => {}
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

/// How many bytes reading all that waits would give (`FIONREAD`).
pub fn available(watcher: &Watcher) -> usize {
    let mut bytes = 0;
    watcher.each(|event| bytes += name_and_size(event).1);
    bytes
}
