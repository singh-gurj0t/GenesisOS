//! Mount points: every top-level folder ("/boot", "/data") is a filesystem
//! on some disk. Paths look like "/data/notes/todo.txt".

use alloc::format;
use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec::Vec;

use spin::Mutex;

use crate::fat::{Entry, Kind, Volume};
use crate::{storage, vault};

pub type Result<T> = core::result::Result<T, &'static str>;

pub struct Mount {
    /// The top-level folder's name, without the slash.
    pub name: String,
    /// The volume it's on, such as "sata0p1".
    pub source: String,
    pub volume: Arc<Volume>,
    pub read_only: bool,
    /// Genesis started from this volume, so its own files on it (the
    /// kernel, the programs, the bootloader) can't be changed.
    pub holds_system: bool,
}

/// Whether `inner` (a path on a volume Genesis started from) is one of
/// Genesis's own files or folders.
fn is_system_path(inner: &str) -> bool {
    let path = inner.trim_matches('/').to_ascii_lowercase();
    matches!(path.as_str(), "genesis" | "genesis/kernel.elf" | "genesis/display.txt" | "efi")
        || path.starts_with("genesis/programs")
        || path.starts_with("genesis/assets")
        || path.starts_with("genesis/fonts")
        || path.starts_with("efi/")
}

impl Mount {
    pub fn kind(&self) -> &'static str {
        match self.volume.kind {
            Kind::Fat16 => "FAT16",
            Kind::Fat32 => "FAT32",
        }
    }
}

static MOUNTS: Mutex<Vec<Arc<Mount>>> = Mutex::new(Vec::new());

/// Mounts every FAT volume on `disk`; returns where they went.
pub fn mount_disk(disk: &storage::Disk) -> Vec<String> {
    storage::volumes(disk).iter().filter_map(|volume| mount(volume).ok()).collect()
}

/// Takes away everything mounted from `disk` (it was unplugged).
pub fn unmount_disk(name: &str) {
    MOUNTS.lock().retain(|m| m.source != name && !m.source.strip_prefix(name).is_some_and(|rest| rest.starts_with('p')));
}

/// Mounts every FAT volume on every disk: the one Genesis started from
/// first, so if it's a GENESIS volume it's the one that becomes "/data".
pub fn mount_all() {
    let volumes: Vec<storage::Volume> = storage::disks().iter().flat_map(|disk| storage::volumes(disk)).collect();
    let (boot, rest): (Vec<_>, Vec<_>) = volumes
        .iter()
        .partition(|volume| Volume::mount(volume.device.clone()).is_ok_and(|fat| fat.stat("genesis/kernel.elf").is_ok()));
    for volume in boot.into_iter().chain(rest) {
        let _ = mount(volume);
    }
}

/// Mounts `volume` if it holds a FAT filesystem and returns its folder
/// name. The volume holding the kernel becomes "/boot", read-only to keep
/// the OS safe. Genesis only writes to volumes labelled GENESIS: those
/// become "/data" (then "/data2" ...). Anything else, such as the EFI
/// partition another OS boots from, is only read: "/disk1", "/disk2" ...
pub fn mount(volume: &storage::Volume) -> Result<String> {
    let fat = Arc::new(Volume::mount(volume.device.clone())?);
    let mut mounts = MOUNTS.lock();
    if mounts.iter().any(|m| m.source == volume.name) {
        return Err("it's already mounted");
    }
    let is_boot = !mounts.iter().any(|m| m.name == "boot") && fat.stat("genesis/kernel.elf").is_ok();
    let is_data = fat.label.eq_ignore_ascii_case("GENESIS");
    let free = |stem: &str, first: &str| {
        (1..)
            .map(|n| if n == 1 && !first.is_empty() { String::from(first) } else { format!("{stem}{n}") })
            .find(|name| !mounts.iter().any(|m| &m.name == name))
            .unwrap()
    };
    // A GENESIS volume Genesis started from (a USB stick, say) is both:
    // "/boot", read-only, and "/data" for the account and files, with
    // Genesis's own files on it protected.
    let name = if is_data { free("data", "data") } else { free("disk", "") };
    if is_boot {
        mounts.push(Arc::new(Mount { name: String::from("boot"), source: volume.name.clone(), volume: fat.clone(), read_only: true, holds_system: true }));
        if !is_data {
            return Ok(String::from("boot"));
        }
    }
    mounts.push(Arc::new(Mount { name: name.clone(), source: volume.name.clone(), volume: fat, read_only: !is_data, holds_system: is_boot }));
    Ok(if is_boot { format!("boot and /{name}") } else { name })
}

pub fn mounts() -> Vec<Arc<Mount>> {
    MOUNTS.lock().clone()
}

/// Turns `path` into an absolute path, relative to the folder `cwd`, and
/// works out any "." and "..".
pub fn absolute(cwd: &str, path: &str) -> String {
    let mut parts: Vec<&str> = if path.starts_with('/') {
        Vec::new()
    } else {
        cwd.split('/').filter(|part| !part.is_empty()).collect()
    };
    for part in path.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            _ => parts.push(part),
        }
    }
    format!("/{}", parts.join("/"))
}

/// The mount `path` is on, and the path inside it.
fn resolve(path: &str) -> Result<(Arc<Mount>, String)> {
    let path = path.trim_start_matches('/');
    let (top, rest) = path.split_once('/').unwrap_or((path, ""));
    let mount = MOUNTS
        .lock()
        .iter()
        .find(|m| m.name.eq_ignore_ascii_case(top))
        .cloned()
        .ok_or("no such file or folder")?;
    Ok((mount, String::from(rest)))
}

/// Like `resolve`, for changes: refuses read-only drives and the top-level
/// folders themselves.
fn resolve_for_change(path: &str) -> Result<(Arc<Mount>, String)> {
    let (mount, inner) = resolve(path)?;
    if mount.read_only {
        return Err("that drive is read-only");
    }
    if is_guarded(&inner) {
        return Err("that's your account (or the key to your files), which only the lock screen and Settings change");
    }
    if mount.holds_system && is_system_path(&inner) {
        return Err("that's part of Genesis itself, so it can't be changed");
    }
    if inner.trim_matches('/').is_empty() {
        return Err("a drive's top folder can't be changed");
    }
    Ok((mount, inner))
}

fn is_root(path: &str) -> bool {
    path.trim_matches('/').is_empty()
}

pub fn list(path: &str) -> Result<Vec<Entry>> {
    if is_root(path) {
        return Ok(mounts().iter().map(|m| Entry::folder(&m.name)).collect());
    }
    let (mount, inner) = resolve(path)?;
    mount.volume.list(&inner)
}

pub fn is_dir(path: &str) -> bool {
    is_root(path) || resolve(path).and_then(|(mount, inner)| mount.volume.stat(&inner)).is_ok_and(|e| e.is_dir)
}

/// A file's contents (opened, if it's sealed: see `vault`).
pub fn read(path: &str) -> Result<Vec<u8>> {
    let (mount, inner) = resolve(path)?;
    vault::open(mount.volume.read(&inner)?)
}

/// The first `most` bytes of a file (all of it, if it's shorter). Only
/// those are read from the disk, unless the file is sealed (encrypted),
/// which can only be opened whole.
pub fn read_prefix(path: &str, most: usize) -> Result<Vec<u8>> {
    let (mount, inner) = resolve(path)?;
    let start = mount.volume.read_prefix(&inner, most.max(vault::OVERHEAD))?;
    if vault::is_sealed(&start) {
        let mut whole = vault::open(mount.volume.read(&inner)?)?;
        whole.truncate(most);
        return Ok(whole);
    }
    let mut start = start;
    start.truncate(most);
    Ok(start)
}

/// Writes a file: sealed, if it's on the data drive and encryption is on.
pub fn write(path: &str, contents: &[u8]) -> Result<()> {
    let (mount, inner) = resolve_for_change(path)?;
    if vault::applies(&mount.name, &inner) && vault::enabled() {
        let sealed = vault::seal(contents).ok_or("your files are encrypted, and locked: sign in first")?;
        let _one_at_a_time = vault::WRITES.lock();
        return mount.volume.write(&inner, &sealed);
    }
    mount.volume.write(&inner, contents)
}

/// Seals a file that's on the drive as it is, if it isn't sealed already:
/// for turning encryption on. Returns whether it sealed it.
pub fn seal_in_place(path: &str) -> Result<bool> {
    let (mount, inner) = resolve_for_change(path)?;
    let _one_at_a_time = vault::WRITES.lock();
    let raw = mount.volume.read(&inner)?;
    if vault::is_sealed(&raw) {
        return Ok(false);
    }
    let sealed = vault::seal(&raw).ok_or("your files are locked")?;
    mount.volume.write(&inner, &sealed)?;
    Ok(true)
}

/// The account file, the key to the files and the keychain
/// (`genesis/account.txt`, `vault.txt` and `keychain.txt` on a drive):
/// changed only by their own modules (with `write_guarded`), never by
/// programs, the shell or Files.
fn is_guarded(inner: &str) -> bool {
    let inner = inner.trim_matches('/');
    ["genesis/account.txt", "genesis/vault.txt", "genesis/keychain.txt"].iter().any(|g| inner.eq_ignore_ascii_case(g))
}

/// Writes the account file, the key file or the keychain; for their
/// modules only.
pub fn write_guarded(path: &str, contents: &[u8]) -> Result<()> {
    let (mount, inner) = resolve(path)?;
    if mount.read_only {
        return Err("that drive is read-only");
    }
    mount.volume.write(&inner, contents)
}

/// Whether `path` is in Genesis's own folder on a data drive (the account
/// and settings), which programs may not open, list or change: they ask
/// the kernel for what they need.
pub fn is_private(path: &str) -> bool {
    let Ok((mount, inner)) = resolve(path) else { return false };
    let inner = inner.trim_matches('/');
    !mount.read_only && (inner.eq_ignore_ascii_case("genesis") || inner.len() > 8 && inner[..8].eq_ignore_ascii_case("genesis/"))
}

pub fn make_dir(path: &str) -> Result<()> {
    let (mount, inner) = resolve_for_change(path)?;
    mount.volume.make_dir(&inner)
}

pub fn remove(path: &str) -> Result<()> {
    let (mount, inner) = resolve_for_change(path)?;
    mount.volume.remove(&inner)
}

/// Gives the file or folder at `path` a new name, in the same folder.
pub fn rename(path: &str, new_name: &str) -> Result<()> {
    let (mount, inner) = resolve_for_change(path)?;
    refuse_moving_account(&inner)?;
    mount.volume.rename(&inner, new_name)
}

/// Moves a file or folder to `to`, which mustn't exist yet. On one drive
/// only its entry moves; between drives, or into or out of the part of the
/// data drive that's encrypted, it's copied and then deleted.
pub fn move_to(from: &str, to: &str) -> Result<()> {
    let (from_mount, from_inner) = resolve_for_change(from)?;
    let (to_mount, to_inner) = resolve_for_change(to)?;
    refuse_moving_account(&from_inner)?;
    if !exists(from) {
        return Err("no such file or folder");
    }
    if exists(to) {
        return Err("something with that name is already there");
    }
    if is_dir(from) && to.len() > from.len() && to.as_bytes()[..from.len()].eq_ignore_ascii_case(from.as_bytes()) && to.as_bytes()[from.len()] == b'/' {
        return Err("a folder can't be moved into itself");
    }
    if from_mount.name == to_mount.name && vault::applies(&from_mount.name, &from_inner) == vault::applies(&to_mount.name, &to_inner) {
        return from_mount.volume.move_entry(&from_inner, &to_inner);
    }
    copy(from, to)?;
    remove_all(from)
}

/// The data drive's `genesis` folder holds the account and the key to your
/// files, which are found by where they are: renaming or moving it would
/// lose them.
fn refuse_moving_account(inner: &str) -> Result<()> {
    if inner.trim_matches('/').eq_ignore_ascii_case("genesis") {
        return Err("that folder holds your account and the key to your files, so it stays where it is");
    }
    Ok(())
}

/// How deep folders inside folders may go for deleting and copying
/// everything in them (a crafted disk's folder could contain itself).
const MAX_DEPTH: usize = 32;

/// A name from a folder listing, joined onto `folder`, refusing anything
/// that would lead out of it ("..", "a/b"): only a damaged or crafted
/// disk has such names.
fn child(folder: &str, name: &str) -> Result<String> {
    if name.is_empty() || name == "." || name == ".." || name.contains(['/', '\\']) {
        return Err("a folder on that drive is damaged (it has an impossible name in it)");
    }
    Ok(absolute(folder, name))
}

/// Deletes a file, or a folder and everything in it.
pub fn remove_all(path: &str) -> Result<()> {
    remove_all_within(path, 0)
}

fn remove_all_within(path: &str, depth: usize) -> Result<()> {
    if depth > MAX_DEPTH {
        return Err("those folders go too deep (or loop)");
    }
    if is_dir(path) {
        for entry in list(path)? {
            remove_all_within(&child(path, &entry.name)?, depth + 1)?;
        }
    }
    remove(path)
}

/// Copies a file, or a folder and everything in it, to `to` (which
/// mustn't exist yet, and mustn't be inside `from`).
pub fn copy(from: &str, to: &str) -> Result<()> {
    copy_within(from, to, 0)
}

fn copy_within(from: &str, to: &str, depth: usize) -> Result<()> {
    if depth > MAX_DEPTH {
        return Err("those folders go too deep (or loop)");
    }
    if !is_dir(from) {
        return write(to, &read(from)?);
    }
    if to.starts_with(from) && to[from.len()..].starts_with('/') {
        return Err("a folder can't be copied into itself");
    }
    make_dir(to)?;
    for entry in list(from)? {
        copy_within(&child(from, &entry.name)?, &child(to, &entry.name)?, depth + 1)?;
    }
    Ok(())
}

/// Whether things can be made, changed and deleted in the folder `path`.
pub fn writable(path: &str) -> bool {
    !is_root(path) && resolve(path).is_ok_and(|(mount, _)| !mount.read_only)
}

/// Whether there's a file or folder at `path`.
pub fn exists(path: &str) -> bool {
    is_root(path) || resolve(path).and_then(|(mount, inner)| mount.volume.stat(&inner)).is_ok()
}
