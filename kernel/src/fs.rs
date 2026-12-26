//! Mount points: every top-level folder ("/boot", "/data") is a filesystem
//! on some disk. Paths look like "/data/notes/todo.txt".

use alloc::collections::BTreeSet;
use alloc::format;
use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, Ordering::SeqCst};

use crate::fat::{self, Entry, Kind, Volume};
use crate::sync::{Mutex, RwLock};
use crate::{storage, vault};

pub mod cache;
pub mod watch;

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

static MOUNTS: RwLock<Vec<Arc<Mount>>> = RwLock::new(Vec::new());

/// Mounts every FAT volume on `disk`; returns where they went.
pub fn mount_disk(disk: &storage::Disk) -> Vec<String> {
    storage::volumes(disk).iter().filter_map(|volume| mount(volume).ok()).collect()
}

/// Takes away everything mounted from `disk` (it was unplugged).
pub fn unmount_disk(name: &str) {
    let mut gone = Vec::new();
    MOUNTS.write().retain(|m| {
        let stays = m.source != name && !m.source.strip_prefix(name).is_some_and(|rest| rest.starts_with('p'));
        if !stays {
            gone.push(m.source.clone());
        }
        stays
    });
    for source in gone {
        cache::forget_drive(&source);
        watch::drive_gone(&source);
    }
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
    let mut mounts = MOUNTS.write();
    if mounts.iter().any(|m| m.source == volume.name) {
        return Err("it's already mounted");
    }
    let is_boot = !mounts.iter().any(|m| m.name == "boot") && fat.stat("genesis/kernel.elf").is_ok();
    let is_data = fat.label.eq_ignore_ascii_case("GENESIS");
    if is_data {
        // (A program was saving a file when the power went, say.)
        match fat.finish_changes() {
            Ok(None) => {}
            Ok(Some(file)) => crate::console::ok(format_args!("A file being saved when Genesis stopped is saved now: {file}")),
            Err(problem) => crate::console::warn(format_args!("Couldn't go on saving a file on {}: {problem}", volume.name)),
        }
    }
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

/// Makes sure that all that was written to the drive `path` is on is stored
/// for good, not just in its cache. (Nothing, if it's not on one.)
pub fn flush(path: &str) -> Result<()> {
    resolve(path).map_or(Ok(()), |(mount, _)| mount.volume.flush())
}

pub fn mounts() -> Vec<Arc<Mount>> {
    MOUNTS.read().clone()
}

/// Turns `path` into an absolute path, relative to the folder `cwd`, and
/// works out any "." and "..".
pub fn absolute(cwd: &str, path: &str) -> String {
    // (Made in place, in one allocation: nearly every call that names a file
    // comes through here.)
    let mut tidy = String::with_capacity(cwd.len() + path.len() + 2);
    let add = |tidy: &mut String, part: &str| {
        tidy.push('/');
        tidy.push_str(part);
    };
    if !path.starts_with('/') {
        cwd.split('/').filter(|part| !part.is_empty()).for_each(|part| add(&mut tidy, part));
    }
    for part in path.split('/') {
        match part {
            "" | "." => {}
            ".." => tidy.truncate(tidy.rfind('/').unwrap_or(0)),
            _ => add(&mut tidy, part),
        }
    }
    if tidy.is_empty() {
        tidy.push('/');
    }
    tidy
}

/// The mount `path` is on, and the path inside it.
fn resolve(path: &str) -> Result<(Arc<Mount>, &str)> {
    let path = path.trim_start_matches('/');
    let (top, rest) = path.split_once('/').unwrap_or((path, ""));
    let mount = MOUNTS
        .read()
        .iter()
        .find(|m| m.name.eq_ignore_ascii_case(top))
        .cloned()
        .ok_or("no such file or folder")?;
    Ok((mount, rest))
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
    Ok((mount, String::from(inner)))
}

/// The size and free space of the drive `path` is on: bytes a block (a
/// cluster), blocks in all, and free ones; and whether it's read-only.
pub fn free_space(path: &str) -> Result<(u64, u64, u64, bool)> {
    let (mount, _) = resolve(path)?;
    let (block, total, free) = mount.volume.free_space()?;
    Ok((block, total, free, mount.read_only))
}

/// Whether `name` is a drive's, as the top folder of a path ("data").
pub fn is_drive(name: &str) -> bool {
    MOUNTS.read().iter().any(|m| m.name.eq_ignore_ascii_case(name))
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

/// A file or folder in a listing: its name, whether it's a folder, its
/// size, and when it was last changed (FAT's date and time).
#[derive(Clone)]
pub struct Listed {
    pub name: String,
    pub is_dir: bool,
    pub size: u64,
    pub modified: (u16, u16),
    /// Marked as a symbolic link may be (see `make_link`): `link_target`
    /// says whether it is one.
    pub marked: bool,
    /// What a marked file holds, if that was at hand.
    pub holds: Option<Vec<u8>>,
}

impl From<Entry> for Listed {
    fn from(entry: Entry) -> Listed {
        Listed { name: entry.name, is_dir: entry.is_dir, size: entry.size as u64, modified: entry.modified, marked: entry.system, holds: None }
    }
}

/// The file or folder at `path`.
pub fn stat(path: &str) -> Result<Listed> {
    if is_root(path) {
        return Ok(Listed { name: String::new(), is_dir: true, size: 0, modified: (0, 0), marked: false, holds: None });
    }
    let (mount, inner) = resolve(path)?;
    let (entry, raw) = mount.volume.open(&inner)?;
    let mut listed = Listed::from(entry);
    if let Some(raw) = raw {
        // (What a link holds is read as it was found, with nobody's leave
        // to ask, or not here: it may be replaced meanwhile.)
        let at_hand = listed.marked && raw.is_at_hand();
        // A sealed file's size is what it holds, opened.
        if (at_hand || vault::applies(&mount.name, &inner)) && let Ok(mut reader) = opened(raw) {
            listed.size = reader.size();
            listed.holds = at_hand.then(|| reader.read_start(u64::MAX).ok()).flatten();
        }
    }
    Ok(listed)
}

pub fn is_dir(path: &str) -> bool {
    is_root(path) || resolve(path).and_then(|(mount, inner)| mount.volume.stat(&inner)).is_ok_and(|e| e.is_dir)
}

// Files open for reading or writing, and changes under way, so a file
// isn't deleted, replaced or moved while something reads or writes it a
// piece at a time (its clusters could go to another file meanwhile).

/// What's being done to a file or folder.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Use {
    Reading,
    /// Reading it to copy it, as it is on the drive: what a program that
    /// has it open hasn't saved yet isn't in the copy.
    Copying,
    /// Writing it, or changing it (deleting, moving, replacing): one at a
    /// time, and nothing reads it meanwhile. For a folder, that's everything
    /// in it too.
    Changing,
    /// Open to change anywhere in (a `FileEditor`): as `Changing`, but what
    /// reads it already goes on reading it (see `Gate`), and it may be
    /// moved while open (see `move_open`), and goes with it.
    Editing,
    /// Mapped into programs' memory through the page cache (see
    /// fs/cache.rs): as `Reading`, but the cache reads it again itself when
    /// it gets new contents (its `Gate` only keeps it from being mapped just
    /// as that happens).
    Mapped,
    /// A folder a program has open: it keeps nothing from being done, and
    /// only says where the folder is, wherever it's moved.
    Folder,
}

impl Use {
    /// Whether nothing else may use it meanwhile.
    fn alone(self) -> bool {
        matches!(self, Use::Changing | Use::Editing)
    }

    /// Whether it may not be done while `other` is.
    fn clashes(self, other: Use) -> bool {
        match (self, other) {
            (Use::Folder, _) | (_, Use::Folder) => false,
            // (To be edited while it's read: one that asks to read it while
            // it's edited is given what the editor holds: see files.rs.)
            (Use::Editing, Use::Reading | Use::Copying | Use::Mapped) | (Use::Copying, Use::Editing) => false,
            _ => self.alone() || other.alone(),
        }
    }
}

/// What someone reading a file a piece at a time shares with whoever
/// changes it meanwhile: a file open to read may be opened to change, by
/// another program (or the same one), as on Linux.
pub struct Gate {
    /// Held while it reads from the drive, and while the file's new
    /// contents take the old ones' place there.
    busy: Mutex<()>,
    /// It has new contents on the drive: what was found of it isn't so.
    stale: AtomicBool,
    /// It's been opened to change: what it holds is the editor's to say.
    edited: AtomicBool,
}

impl Gate {
    /// Waits for it asleep: whoever has it may be copying a big file.
    fn pass(&self) -> crate::sync::MutexGuard<'_, ()> {
        loop {
            match self.busy.try_lock() {
                Some(held) => return held,
                None => crate::scheduler::sleep(1),
            }
        }
    }
}

struct InUse {
    id: u64,
    /// The volume and the path on it, in lowercase (FAT ignores case).
    key: String,
    how: Use,
    /// The path on the volume, as it is (it changes if the file's moved
    /// while open), and the folder the volume is at.
    inner: String,
    drive: String,
    /// What tells it from other files (see `number`), wherever it's moved.
    number: u64,
    gate: Arc<Gate>,
    /// Its new contents are taking the old ones' place on the drive: no one
    /// starts to copy it just now (see `while_nobody_reads`).
    saving: bool,
}

static IN_USE: Mutex<Vec<InUse>> = Mutex::new(Vec::new());
static NEXT_USE: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(1);

/// A file or folder in use, until dropped.
pub struct Claim {
    id: u64,
}

impl Drop for Claim {
    fn drop(&mut self) {
        let mut in_use = IN_USE.lock();
        let Some(at) = in_use.iter().position(|u| u.id == self.id) else { return };
        let key = in_use.remove(at).key;
        if in_use.iter().any(|u| u.key == key) {
            return;
        }
        drop(in_use);
        // The last use of a file deleted while open: it goes now.
        let going = {
            let mut going = GOING.lock();
            going.iter().position(|(k, _, _)| *k == key).map(|at| going.swap_remove(at))
        };
        if let Some((_, mount, inner)) = going
            && let Ok(_changing) = claim(&mount, &inner, Use::Changing)
        {
            let _ = remove_at(&mount, &inner);
            cache::forget(&mount, &inner);
        }
    }
}

/// Files deleted while open (see `move_aside`): each one's key, its drive,
/// and its path there.
static GOING: Mutex<Vec<(String, Arc<Mount>, String)>> = Mutex::new(Vec::new());

fn use_key(mount: &Mount, inner: &str) -> String {
    format!("{}/{}", mount.source, inner.trim_matches('/').to_ascii_lowercase())
}

/// Whether `key` is `use_key(mount, inner)`, without making that.
fn is_key(key: &str, mount: &Mount, inner: &str) -> bool {
    key.strip_prefix(mount.source.as_str())
        .and_then(|rest| rest.strip_prefix('/'))
        .is_some_and(|rest| rest.eq_ignore_ascii_case(inner.trim_matches('/')))
}

/// What's past `top` in `key`, if it's that or something in it (a folder):
/// nothing, or "/" and the way there.
fn past<'a>(key: &'a str, top: &str) -> Option<&'a str> {
    key.strip_prefix(top).filter(|rest| rest.is_empty() || rest.starts_with('/'))
}

/// Whether `a` is `b`, or one is in the other (a folder).
fn overlaps(a: &str, b: &str) -> bool {
    past(a, b).is_some() || past(b, a).is_some()
}

/// Why something can't be used: what else it's in use for.
const OPEN: &str = "that file is open in a program";
const CHANGING: &str = "that file is being written or changed";
const BOTH_CHANGING: &str = "that's being written or changed already";
/// (Not told to anyone: it's done in a moment. See `claim_to_copy` and
/// `claim_beside`.)
const SAVING: &str = "that file is being saved just now";

/// Marks the file or folder at `inner` on `mount` as in use `how`, if
/// nothing else in use clashes with that.
fn claim(mount: &Mount, inner: &str, how: Use) -> Result<Claim> {
    if is_companion(mount, inner) {
        return Err("that name isn't valid: it's where a file's attributes are kept");
    }
    let key = use_key(mount, inner);
    let mut in_use = IN_USE.lock();
    if let Some(other) = in_use.iter().find(|u| overlaps(&u.key, &key) && how.clashes(u.how)) {
        return Err(match (other.how.alone(), how.alone()) {
            (false, _) => OPEN,
            (true, false) => CHANGING,
            (true, true) => BOTH_CHANGING,
        });
    }
    if how == Use::Copying && in_use.iter().any(|u| u.saving && u.key == key) {
        return Err(SAVING);
    }
    if how == Use::Editing {
        in_use.iter().filter(|u| u.key == key).for_each(|u| u.gate.edited.store(true, SeqCst));
    }
    let id = NEXT_USE.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
    let gate = Arc::new(Gate { busy: Mutex::new(()), stale: AtomicBool::new(false), edited: AtomicBool::new(false) });
    let number = number_in(&in_use, mount, inner);
    in_use.push(InUse { id, key, how, inner: String::from(inner), drive: mount.name.clone(), number, gate, saving: false });
    Ok(Claim { id })
}

/// What `f` says of the use with the number `id`, if it's still going on.
fn of_use<T>(id: u64, f: impl FnOnce(&InUse) -> T) -> Option<T> {
    IN_USE.lock().iter().find(|u| u.id == id).map(f)
}

/// Where the file (or folder) claimed with the number `id` is now.
pub fn claimed_path(id: u64) -> Option<String> {
    of_use(id, |u| match u.inner.trim_matches('/') {
        // (A drive's top folder.)
        "" => format!("/{}", u.drive),
        inner => format!("/{}/{inner}", u.drive),
    })
}

/// Its number (see `number`): the same for everyone who has it open, and
/// wherever it's moved.
pub fn claimed_number(id: u64) -> Option<u64> {
    of_use(id, |u| u.number)
}

/// Whether the file claimed with the number `id` has been deleted, and no
/// one else has it open: what's in it doesn't matter any more.
pub fn claimed_goes(id: u64) -> bool {
    let in_use = IN_USE.lock();
    let Some(key) = in_use.iter().find(|u| u.id == id).map(|u| &u.key) else { return false };
    in_use.iter().filter(|u| u.key == *key).count() == 1 && GOING.lock().iter().any(|(going, _, _)| going == key)
}

/// Marks the file `claim` is of (wherever it is now) as in use `how` too,
/// if nothing else in use clashes with that.
fn claim_beside(claim: &Claim, how: Use) -> Result<Claim> {
    let mut in_use = IN_USE.lock();
    let user = in_use.iter().find(|u| u.id == claim.id).ok_or("that file isn't open")?;
    let (key, inner, drive, number) = (user.key.clone(), user.inner.clone(), user.drive.clone(), user.number);
    if let Some(other) = in_use.iter().find(|u| u.id != claim.id && overlaps(&u.key, &key) && how.clashes(u.how)) {
        return Err(if other.how.alone() { CHANGING } else { OPEN });
    }
    // (Being saved just now: that didn't wait for this one, which could be
    // given what the file no longer has. Read without the cache, then.)
    if in_use.iter().any(|u| u.saving && u.key == key) {
        return Err(SAVING);
    }
    let id = NEXT_USE.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
    let gate = Arc::new(Gate { busy: Mutex::new(()), stale: AtomicBool::new(false), edited: AtomicBool::new(false) });
    in_use.push(InUse { id, key, how, inner, drive, number, gate, saving: false });
    Ok(Claim { id })
}

impl Claim {
    /// Its number (see `claimed_path`).
    pub fn id(&self) -> u64 {
        self.id
    }

    /// The path of what it's of now, on its volume (it may have been moved
    /// since).
    fn inner(&self) -> Option<String> {
        of_use(self.id, |u| u.inner.clone())
    }

    fn gate(&self) -> Option<Arc<Gate>> {
        of_use(self.id, |u| u.gate.clone())
    }
}

/// Who has the file at `path` open to write, or is changing it (the
/// number of its claim), if anyone does.
pub fn writer_of(path: &str) -> Option<u64> {
    let (mount, inner) = resolve(path).ok()?;
    let key = use_key(&mount, &inner);
    IN_USE.lock().iter().find(|u| u.key == key && u.how.alone()).map(|u| u.id)
}

/// Everyone who has the file at `path`, or one in the folder there, open to
/// write, or is changing it (the numbers of their claims).
pub fn writers_in(path: &str) -> Vec<u64> {
    let Ok((mount, inner)) = resolve(path) else { return Vec::new() };
    let key = use_key(&mount, &inner);
    IN_USE.lock().iter().filter(|u| u.how.alone() && past(&u.key, &key).is_some()).map(|u| u.id).collect()
}

/// Follows the folder at `path`, which a program opens, wherever it's moved
/// (nothing, for one that isn't on a drive).
pub fn follow_folder(path: &str) -> Option<Claim> {
    let (mount, inner) = resolve(path).ok()?;
    claim(&mount, &inner, Use::Folder).ok()
}

/// The folder at `inner` on `mount` has been deleted: what's made there
/// next isn't what programs that have it (or one that was in it) open have.
fn folders_gone(mount: &Mount, inner: &str) {
    let gone = use_key(mount, inner);
    for user in IN_USE.lock().iter_mut().filter(|u| u.how == Use::Folder && past(&u.key, &gone).is_some()) {
        // (No path's key.)
        user.key = format!("\0{}", user.id);
    }
}

/// The same for the file claimed with the number `id`, by whoever else has
/// it open: asked so, it's that file, wherever it's been moved.
pub fn writer_beside(id: u64) -> Option<u64> {
    let in_use = IN_USE.lock();
    let key = &in_use.iter().find(|u| u.id == id)?.key;
    in_use.iter().find(|u| u.key == *key && u.how.alone()).map(|u| u.id)
}

/// The number that tells the file or folder at `path` from every other
/// (Linux's `st_ino`). FAT keeps none, so it's made from the path; but one
/// that's open keeps its number where it's moved, and another at its old
/// path meanwhile gets another (a program that follows a log, or Wine's
/// server, knows files by it).
pub fn number(path: &str) -> u64 {
    match resolve(path) {
        Ok((mount, inner)) => number_in(&IN_USE.lock(), &mount, &inner),
        Err(_) => path_number(&[path]),
    }
}

fn number_in(in_use: &[InUse], mount: &Mount, inner: &str) -> u64 {
    // (Asked for every name in a folder a program lists, with everyone who
    // opens a file waiting: nothing is allocated.)
    if let Some(user) = in_use.iter().find(|u| is_key(&u.key, mount, inner)) {
        return user.number;
    }
    let mut number = path_number(&["/", &mount.name, "/", inner.trim_matches('/')]);
    while in_use.iter().any(|u| u.number == number) {
        number = number.wrapping_add(0x9E37_79B9_7F4A_7C15).max(2);
    }
    number
}

/// A number made of a path, given in parts.
fn path_number(path: &[&str]) -> u64 {
    path.iter().flat_map(|part| part.bytes()).fold(0xcbf2_9ce4_8422_2325u64, |hash, b| (hash ^ b.to_ascii_lowercase() as u64).wrapping_mul(0x100_0000_01b3)).max(2)
}

/// Does `change`, which gives the file at `inner` on `mount` new contents
/// on the drive, while nobody reads the old ones (if they're being copied,
/// once that's done); who reads it finds the new ones next. The caller has
/// claimed it to edit, so no one else starts to read it meanwhile, but to
/// copy it (see `open_to_copy`).
fn while_nobody_reads<T>(mount: &Mount, inner: &str, change: impl FnOnce() -> T) -> T {
    let key = use_key(mount, inner);
    let gates: Vec<Arc<Gate>> = {
        let mut in_use = IN_USE.lock();
        in_use.iter_mut().filter(|u| u.key == key).for_each(|u| u.saving = true);
        in_use.iter().filter(|u| u.key == key && !u.how.alone()).map(|u| u.gate.clone()).collect()
    };
    let busy: Vec<_> = gates.iter().map(|gate| gate.pass()).collect();
    // (What the page cache has of it is read again then too.)
    let done = cache::while_changing(mount, inner, change);
    gates.iter().for_each(|gate| gate.stale.store(true, SeqCst));
    drop(busy);
    IN_USE.lock().iter_mut().filter(|u| u.key == key).for_each(|u| u.saving = false);
    done
}

/// The most a file read whole (`read`) may hold.
const MAX_WHOLE: u64 = 128 << 20;
/// How much a copy moves at a time.
const COPY_PIECE: usize = 1 << 20;

/// A file being read a piece at a time: opened as it's read, if it's
/// sealed (see `vault`).
pub struct FileReader {
    kind: ReadKind,
    size: u64,
    /// Opened by path (`open_read`): its claim, its drive, and what it
    /// shares with whoever changes it meanwhile.
    open: Option<(Claim, Arc<Mount>, Arc<Gate>)>,
}

enum ReadKind {
    Plain(fat::Reader),
    /// Sealed whole: opened whole, when the file is opened.
    Whole(Vec<u8>),
    Pieces { raw: fat::Reader, pieces: vault::Pieces, cached: Option<(u64, Vec<u8>)> },
}

/// Opens the file at `path` to read a piece at a time.
pub fn open_read(path: &str) -> Result<FileReader> {
    let (mount, inner) = resolve(path)?;
    loop {
        if let Some(reader) = open_claimed(claim(&mount, &inner, Use::Reading)?, &mount, &inner)? {
            return Ok(reader);
        }
    }
}

/// Opens the file at `inner` on `mount` to copy it as it is on the drive,
/// whether or not someone has it open to change.
fn open_to_copy(mount: &Arc<Mount>, inner: &str) -> Result<FileReader> {
    loop {
        if let Some(reader) = open_claimed(claim_to_copy(mount, inner)?, mount, inner)? {
            return Ok(reader);
        }
    }
}

/// Claims the file (or folder) at `inner` on `mount` to copy it, once
/// whoever is just saving it has.
fn claim_to_copy(mount: &Mount, inner: &str) -> Result<Claim> {
    loop {
        match claim(mount, inner, Use::Copying) {
            Err(SAVING) => crate::scheduler::sleep(1),
            claimed => return claimed,
        }
    }
}

/// The reader for the file at `inner` on `mount`, claimed with `claim`.
/// None if it's been moved, or replaced, since: what's found there isn't
/// what's claimed.
fn open_claimed(claim: Claim, mount: &Arc<Mount>, inner: &str) -> Result<Option<FileReader>> {
    let gate = claim.gate().ok_or("that file isn't open")?;
    let reader = {
        // (Its contents aren't replaced while they're looked for.)
        let _busy = gate.pass();
        reader_on(mount, inner)
    };
    if claim.inner().is_none_or(|now| now != inner) {
        return Ok(None);
    }
    let mut reader = reader?;
    reader.open = Some((claim, mount.clone(), gate));
    Ok(Some(reader))
}

fn reader_on(mount: &Mount, inner: &str) -> Result<FileReader> {
    opened(mount.volume.reader(inner)?)
}

/// The file `raw` reads, as what it holds: opened, if it's sealed.
fn opened(mut raw: fat::Reader) -> Result<FileReader> {
    let mut start = [0u8; vault::HEADER];
    let got = raw.read_at(0, &mut start)?;
    let (kind, size) = match vault::format(&start[..got], raw.size()) {
        vault::Format::Plain => {
            let size = raw.size();
            (ReadKind::Plain(raw), size)
        }
        vault::Format::Whole => {
            if raw.size() > MAX_WHOLE {
                return Err("that file is too big to open (at most 128 MiB)");
            }
            // (Asked for so it can be refused, rather than run the kernel
            // out of memory.)
            let mut sealed = Vec::new();
            sealed.try_reserve_exact(raw.size() as usize).map_err(|_| "there isn't enough memory to open that file")?;
            sealed.resize(raw.size() as usize, 0);
            raw.read_at(0, &mut sealed)?;
            let opened = vault::open_whole(&sealed)?;
            let size = opened.len() as u64;
            (ReadKind::Whole(opened), size)
        }
        vault::Format::Pieces => {
            let pieces = vault::Pieces::new(&start, raw.size())?;
            let size = pieces.size();
            (ReadKind::Pieces { raw, pieces, cached: None }, size)
        }
    };
    Ok(FileReader { kind, size, open: None })
}

impl FileReader {
    /// The file's size (opened, if it's sealed).
    pub fn size(&self) -> u64 {
        self.size
    }

    /// The number of its claim (see `claimed_number`).
    pub fn claim(&self) -> Option<u64> {
        self.open.as_ref().map(|(claim, _, _)| claim.id)
    }

    /// Whether it's read a piece at a time (not opened whole, as a file
    /// sealed before part 69 is), so the page cache may keep its pages.
    fn cacheable(&self) -> bool {
        matches!(self.kind, ReadKind::Plain(_) | ReadKind::Pieces { .. })
    }

    /// Whether it's been opened to change since it was opened (or since
    /// this was last asked), so that another holds what's in it.
    pub fn superseded(&self) -> bool {
        self.open.as_ref().is_some_and(|(_, _, gate)| gate.edited.load(SeqCst) && gate.edited.swap(false, SeqCst))
    }

    /// Makes `superseded` say so again.
    pub fn supersede(&self) {
        if let Some((_, _, gate)) = &self.open {
            gate.edited.store(true, SeqCst);
        }
    }

    /// Finds the file again, if it has new contents on the drive.
    pub fn refresh(&mut self) -> Result<()> {
        let Some((_, _, gate)) = &self.open else { return Ok(()) };
        if !gate.stale.load(SeqCst) {
            return Ok(());
        }
        let gate = gate.clone();
        let _busy = gate.pass();
        self.find_again()
    }

    /// The same, for whoever holds the gate.
    fn find_again(&mut self) -> Result<()> {
        let Some((claim, mount, gate)) = &self.open else { return Ok(()) };
        if !gate.stale.swap(false, SeqCst) {
            return Ok(());
        }
        // (Moved between asking where it is and looking there, where another
        // may be by now: again.)
        let mut inner = claim.inner().ok_or("that file isn't open")?;
        let found = loop {
            let found = reader_on(mount, &inner);
            match claim.inner() {
                Some(now) if now != inner => inner = now,
                _ => break found,
            }
        };
        match found {
            Ok(found) => (self.kind, self.size) = (found.kind, found.size),
            Err(problem) => {
                gate.stale.store(true, SeqCst);
                return Err(problem);
            }
        }
        Ok(())
    }

    /// Reads from `offset` into `buffer`; returns how many bytes it read,
    /// which is 0 at the end of the file.
    pub fn read_at(&mut self, offset: u64, buffer: &mut [u8]) -> Result<usize> {
        let count = self.held(|reader| reader.read_now(offset, buffer))?;
        if count > 0 {
            watch::done(self.claim(), watch::READ);
        }
        Ok(count)
    }

    /// Does `f`, which reads it, with the contents it has on the drive now:
    /// they stay there meanwhile (whoever saves it waits), so what's read
    /// is all of one version of it, and its clusters don't become another
    /// file's.
    fn held<T>(&mut self, f: impl FnOnce(&mut FileReader) -> Result<T>) -> Result<T> {
        let Some(gate) = self.open.as_ref().map(|(_, _, gate)| gate.clone()) else { return f(self) };
        let _busy = gate.pass();
        self.find_again()?;
        f(self)
    }

    /// `read_at`, for whoever has it `held`.
    fn read_now(&mut self, offset: u64, buffer: &mut [u8]) -> Result<usize> {
        match &mut self.kind {
            ReadKind::Plain(raw) => raw.read_at(offset, buffer),
            ReadKind::Whole(data) => {
                let available = data.get(offset.min(data.len() as u64) as usize..).unwrap_or(&[]);
                let count = available.len().min(buffer.len());
                buffer[..count].copy_from_slice(&available[..count]);
                Ok(count)
            }
            ReadKind::Pieces { raw, pieces, cached } => {
                let len = (buffer.len() as u64).min(self.size.saturating_sub(offset)) as usize;
                let mut done = 0;
                while done < len {
                    let at = offset + done as u64;
                    let index = at / vault::PIECE as u64;
                    if cached.as_ref().is_none_or(|(i, _)| *i != index) {
                        let (start, stored) = pieces.place(index);
                        let mut sealed = vec![0; stored];
                        if raw.read_at(start, &mut sealed)? != stored {
                            return Err("that file is damaged, or was changed outside Genesis");
                        }
                        *cached = Some((index, pieces.open(index, &sealed)?));
                    }
                    let piece = &cached.as_ref().unwrap().1;
                    let within = (at % vault::PIECE as u64) as usize;
                    let count = (piece.len() - within).min(len - done);
                    buffer[done..done + count].copy_from_slice(&piece[within..within + count]);
                    done += count;
                }
                Ok(len)
            }
        }
    }

    /// The first `most` bytes (all of them, if the file is shorter).
    fn read_start(&mut self, most: u64) -> Result<Vec<u8>> {
        self.held(|reader| reader.read_start_now(most))
    }

    fn read_start_now(&mut self, most: u64) -> Result<Vec<u8>> {
        let wanted = self.size.min(most);
        if wanted > MAX_WHOLE {
            return Err("that file is too big to open whole (at most 128 MiB)");
        }
        let mut data = Vec::new();
        data.try_reserve_exact(wanted as usize).map_err(|_| "there isn't enough memory to open that file")?;
        data.resize(wanted as usize, 0);
        let mut done = 0;
        while done < data.len() {
            match self.read_now(done as u64, &mut data[done..])? {
                0 => return Err("the filesystem is damaged (a file is shorter than it says)"),
                count => done += count,
            }
        }
        Ok(data)
    }
}

/// A file being written a piece at a time (sealed as it goes, if it's on
/// the data drive and encryption is on). It's the file's new contents once
/// `finish`ed; until then the file is as it was.
pub struct FileWriter {
    /// What's written that isn't the file's yet. None: it all is
    /// (`settle`), and more goes on its end.
    part: Option<Part>,
    size: u64,
    /// Opened by path (`open_write`): its claim, and its drive.
    open: Option<(Claim, Arc<Mount>)>,
}

/// A file's new contents, being written.
struct Part {
    raw: fat::Writer,
    sealer: Option<vault::Sealer>,
}

/// How a file's opened to write to it, for whom it matters whether it's
/// there already.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Start {
    /// It's there: as it is (written a piece at a time: on its end).
    AsItIs,
    /// It's there, and what's in it goes.
    Emptied,
    /// It isn't there: it's made. (`THERE`, if it is.)
    New,
}

impl Start {
    fn check(self, mount: &Mount, inner: &str) -> Result<()> {
        match (self, mount.volume.stat(inner)) {
            (_, Ok(entry)) if entry.is_dir => Err("there's a folder with that name"),
            (Start::New, Ok(_)) => Err(THERE),
            (Start::New, Err(_)) => Ok(()),
            (_, found) => found.map(|_| ()),
        }
    }
}

/// Opens the file at `path` to write a piece at a time, creating it if
/// it's not there: to replace what's in it, or (`append`) to add to its end.
pub fn open_write(path: &str, append: bool) -> Result<FileWriter> {
    let (mount, inner) = resolve_for_change(path)?;
    let claim = claim(&mount, &inner, Use::Changing)?;
    let mut writer = writer_on(&mount, &inner, append)?;
    writer.open = Some((claim, mount));
    Ok(writer)
}

/// Opens the file at `path` to write a piece at a time, as `start` says.
pub fn open_stream(path: &str, start: Start) -> Result<FileWriter> {
    let (mount, inner) = resolve_for_change(path)?;
    // (Also before it's claimed, which one that's there may refuse.)
    start.check(&mount, &inner)?;
    let claim = claim(&mount, &inner, Use::Changing)?;
    start.check(&mount, &inner)?;
    let mut writer = writer_on(&mount, &inner, start == Start::AsItIs)?;
    writer.open = Some((claim, mount));
    Ok(writer)
}

fn writer_on(mount: &Mount, inner: &str, append: bool) -> Result<FileWriter> {
    match mount.volume.stat(inner) {
        Ok(entry) if entry.is_dir => return Err("there's a folder with that name"),
        Ok(_) => {}
        Err(_) => {
            mount.volume.create(inner)?;
            watch::done_on(mount, inner, watch::MADE);
        }
    }
    let seal = vault::applies(&mount.name, inner) && vault::enabled();
    let fresh = |mount: &Mount| -> Result<FileWriter> {
        let mut raw = mount.volume.writer(inner, 0)?;
        let sealer = match seal {
            true => {
                let (sealer, header) = vault::Sealer::new().ok_or("your files are encrypted, and locked: sign in first")?;
                raw.write(&header)?;
                Some(sealer)
            }
            false => None,
        };
        Ok(FileWriter { part: Some(Part { raw, sealer }), size: 0, open: None })
    };
    if !append {
        return fresh(mount);
    }
    let mut old = reader_on(mount, inner)?;
    match (&mut old.kind, seal) {
        // On its end, as it is.
        (ReadKind::Plain(_), false) => {
            let size = old.size;
            Ok(FileWriter { part: Some(Part { raw: mount.volume.writer(inner, size)?, sealer: None }), size, open: None })
        }
        // Sealed (its last piece can't be sealed again with more in it
        // under the same nonce: the old one stays in the freed clusters),
        // or kept another way than it's to be written: written again
        // whole, a piece at a time.
        _ => {
            let mut writer = fresh(mount)?;
            let mut piece = vec![0; COPY_PIECE];
            let mut at = 0;
            loop {
                let count = old.read_at(at, &mut piece)?;
                if count == 0 {
                    break;
                }
                writer.write(&piece[..count])?;
                at += count as u64;
            }
            Ok(writer)
        }
    }
}

impl FileWriter {
    /// The file's size so far (as written, not as stored).
    pub fn size(&self) -> u64 {
        self.size
    }

    /// The number of its claim (see `writer_of`).
    pub fn claim(&self) -> Option<u64> {
        self.open.as_ref().map(|(claim, _)| claim.id)
    }

    /// The file may have been moved while it's being written: it's finished
    /// where it is now.
    pub fn moved(&mut self) {
        if let Some(part) = &mut self.part
            && let Some(inner) = self.open.as_ref().and_then(|(claim, _)| claim.inner())
        {
            part.raw.moved(&inner);
        }
    }

    /// Makes what's written the file's contents, and opens it to change
    /// anywhere in, without letting go of it in between. If it can't, the
    /// writer is given back to go on writing (one too big to be opened
    /// whole, say), unless what's written couldn't be saved: that's lost,
    /// and whoever writes it is to be told.
    pub fn into_editor(self) -> core::result::Result<FileEditor, (Option<FileWriter>, &'static str)> {
        if self.size > MAX_WHOLE {
            return Err((Some(self), "that file is being written, and too big to open whole meanwhile (at most 128 MiB)"));
        }
        let size = self.size;
        let (claim, mount) = self.end_part()?;
        let data = claim.inner().ok_or("that file isn't open").and_then(|inner| reader_on(&mount, &inner)?.read_start(u64::MAX));
        match data {
            Ok(data) => {
                if let Some(user) = IN_USE.lock().iter_mut().find(|u| u.id == claim.id) {
                    user.how = Use::Editing;
                }
                Ok(FileEditor { mount, changes: Changes::none(data.len() as u64), data, claim })
            }
            Err(problem) => Err((Some(FileWriter { part: None, size, open: Some((claim, mount)) }), problem)),
        }
    }

    /// Makes what's written so far the file's contents on the drive, for
    /// good. What's written after goes on its end: the file's opened again
    /// for that only once there's more (a sealed one is sealed again whole
    /// then, for nothing if there's no more). (If it can't: as
    /// `into_editor`.) Says whether there was anything to save.
    pub fn settle(self) -> core::result::Result<(FileWriter, bool), (Option<FileWriter>, &'static str)> {
        let (size, unsaved) = (self.size, self.part.is_some());
        let (claim, mount) = self.end_part()?;
        Ok((FileWriter { part: None, size, open: Some((claim, mount)) }, unsaved))
    }

    /// Writes the rest and makes it the file's contents, keeping its claim.
    fn end_part(mut self) -> core::result::Result<(Claim, Arc<Mount>), (Option<FileWriter>, &'static str)> {
        let Some((claim, mount)) = self.open.take() else {
            return Err((Some(self), "a file being written can only be added to"));
        };
        self.finish_as(&claim, &mount).map_err(|problem| (None, problem))?;
        Ok((claim, mount))
    }

    pub fn write(&mut self, data: &[u8]) -> Result<()> {
        if data.is_empty() {
            return Ok(());
        }
        let part = match &mut self.part {
            Some(part) => part,
            // On the end of what's been settled.
            None => {
                let (claim, mount) = self.open.as_ref().ok_or("that file isn't open")?;
                let inner = claim.inner().ok_or("that file isn't open")?;
                self.part.insert(writer_on(mount, &inner, true)?.part.ok_or("that file isn't open")?)
            }
        };
        match &mut part.sealer {
            Some(sealer) => {
                let mut sealed = Vec::new();
                sealer.push(data, &mut sealed)?;
                part.raw.write(&sealed)?;
            }
            None => part.raw.write(data)?,
        }
        self.size += data.len() as u64;
        watch::done(self.claim(), watch::CHANGED);
        Ok(())
    }

    /// Writes the rest and makes it the file's contents. (Opened by path,
    /// what the page cache has of it is read again then; else whoever made
    /// it does that: `FileEditor::put`, `copy_within`, `seal_in_place`.)
    pub fn finish(mut self) -> Result<()> {
        match self.open.take() {
            Some((claim, mount)) => self.finish_as(&claim, &mount),
            None => self.seal_rest()?.map_or(Ok(()), fat::Writer::finish),
        }
    }

    /// `finish`, for the file claimed with `claim` on `mount`.
    fn finish_as(self, claim: &Claim, mount: &Mount) -> Result<()> {
        let Some(raw) = self.seal_rest()? else { return Ok(()) };
        let inner = claim.inner().ok_or("that file isn't open")?;
        while_nobody_reads(mount, &inner, || raw.finish())
    }

    /// Writes what's left to seal: what's left to do is to finish that (if
    /// there's anything).
    fn seal_rest(self) -> Result<Option<fat::Writer>> {
        let Some(Part { mut raw, sealer }) = self.part else { return Ok(None) };
        if let Some(sealer) = sealer {
            let mut sealed = Vec::new();
            sealer.finish(&mut sealed)?;
            raw.write(&sealed)?;
        }
        Ok(Some(raw))
    }
}

/// A file opened to read and change anywhere in (Linux's O_RDWR, and
/// O_WRONLY without O_TRUNC): read whole when it's opened (so at most 128
/// MiB), changed in memory, and written back when it's closed, or its
/// program asks for that (`save`), if it was changed: sealed, if it's on
/// the data drive and encryption is on. Until then the file on the drive is
/// as it was, and if the power goes meanwhile, it's as it was or as it's to
/// be, not some of both. It's written whole into other clusters, or, if
/// it's big and little of it changed, that's changed where it is (see
/// fat/change.rs): databases have it saved many times a second. (Sealed,
/// it's always sealed again whole, under a new prefix: a piece changed where
/// it is would use its nonce twice.)
pub struct FileEditor {
    mount: Arc<Mount>,
    data: Vec<u8>,
    changes: Changes,
    claim: Claim,
}

/// What of a file has changed since it was last on the drive.
struct Changes {
    /// How long the file is there.
    size: u64,
    /// The pieces changed (of `fat::PIECE` bytes; `size` says what's been
    /// added). None: too much, or it's shorter now.
    pieces: Option<BTreeSet<u32>>,
    any: bool,
}

/// Files from this size on have pieces of them changed where they are.
const CHANGED_IN_PLACE: u64 = 256 * 1024;

impl Changes {
    /// Of a file `size` long that's as it is on the drive.
    fn none(size: u64) -> Changes {
        Changes { size, pieces: Some(BTreeSet::new()), any: false }
    }

    /// All of it.
    fn all() -> Changes {
        Changes { size: 0, pieces: None, any: true }
    }

    /// What's between `from` and `to` changed.
    fn add(&mut self, from: u64, to: u64) {
        if from >= to {
            return;
        }
        self.any = true;
        if let Some(pieces) = &mut self.pieces {
            if self.size < CHANGED_IN_PLACE || to.saturating_sub(from) > (fat::MOST_PIECES * fat::PIECE) as u64 {
                self.pieces = None;
                return;
            }
            pieces.extend((from / fat::PIECE as u64) as u32..to.div_ceil(fat::PIECE as u64) as u32);
            if pieces.len() > fat::MOST_PIECES {
                self.pieces = None;
            }
        }
    }

    /// The pieces to change where they are in a file `size` long now, if
    /// that's less to write than the whole file (they're written twice).
    fn few(&self, size: u64) -> Option<Vec<u32>> {
        let pieces = self.pieces.as_ref()?;
        let few = pieces.len() as u64 * fat::PIECE as u64 <= size / 4;
        (few && self.size >= CHANGED_IN_PLACE && size >= self.size).then(|| pieces.iter().copied().collect())
    }
}

/// Opens the file at `path` to change, as `start` says: when it's emptied,
/// it isn't read. (`open_stream` does that and `New` too, unless it's open
/// to read, or it or its folder is being copied.)
pub fn open_edit(path: &str, start: Start) -> Result<FileEditor> {
    let (mount, inner) = resolve_for_change(path)?;
    start.check(&mount, &inner)?;
    let claim = claim(&mount, &inner, Use::Editing)?;
    start.check(&mount, &inner)?;
    let data = match start {
        Start::AsItIs => reader_on(&mount, &inner)?.read_start(u64::MAX)?,
        Start::Emptied => Vec::new(),
        Start::New => {
            mount.volume.create(&inner)?;
            watch::done_on(&mount, &inner, watch::MADE);
            Vec::new()
        }
    };
    let changes = if start == Start::Emptied { Changes::all() } else { Changes::none(data.len() as u64) };
    Ok(FileEditor { mount, data, changes, claim })
}

impl FileEditor {
    /// The number of its claim (see `writer_of`).
    pub fn claim(&self) -> u64 {
        self.claim.id
    }

    pub fn size(&self) -> u64 {
        self.data.len() as u64
    }

    /// All it holds.
    pub fn contents(&self) -> &[u8] {
        &self.data
    }

    /// Reads from `offset` into `buffer`: how much (0 at the end).
    pub fn read_at(&self, offset: u64, buffer: &mut [u8]) -> usize {
        let start = offset.min(self.data.len() as u64) as usize;
        let count = (self.data.len() - start).min(buffer.len());
        buffer[..count].copy_from_slice(&self.data[start..start + count]);
        count
    }

    /// Writes `data` at `offset` (past the end: zeros between).
    pub fn write_at(&mut self, offset: u64, data: &[u8]) -> Result<usize> {
        let end = offset.checked_add(data.len() as u64).ok_or("that file is too big to open whole (at most 128 MiB)")?;
        if end > self.size() {
            self.set_size(end)?;
        }
        self.data[offset as usize..end as usize].copy_from_slice(data);
        self.changes.add(offset, end);
        Ok(data.len())
    }

    /// Makes it `size` long: cut, or zeros added.
    pub fn set_size(&mut self, size: u64) -> Result<()> {
        if size > MAX_WHOLE {
            return Err("that file is too big to open whole (at most 128 MiB)");
        }
        let size = size as usize;
        self.data.try_reserve(size.saturating_sub(self.data.len())).map_err(|_| "there isn't enough memory to open that file")?;
        let (old, new) = (self.data.len() as u64, size as u64);
        self.data.resize(size, 0);
        match new < old {
            true => self.changes = Changes::all(),
            false => self.changes.add(old, new),
        }
        Ok(())
    }

    /// Lets go of what it holds: from now on its memory does (it's mapped
    /// shared: see `files::Edited`), and it's saved from there.
    pub fn handed_over(&mut self) {
        self.data = Vec::new();
        self.changes = Changes::none(0);
    }

    /// Writes it back to the drive, if it was changed: where it is now. Says
    /// whether it did.
    pub fn save(&mut self) -> Result<bool> {
        if !self.changes.any {
            return Ok(false);
        }
        let size = self.size();
        let changed = self.changes.few(size).is_some_and(|pieces| self.change(self.changes.size, size, &pieces, |at, buffer| self.read_at(at, buffer)).is_ok());
        if !changed {
            self.put(|writer| self.data.chunks(COPY_PIECE).try_for_each(|piece| writer.write(piece)))?;
        }
        self.changes = Changes::none(size);
        Ok(true)
    }

    /// Writes what `read` gives to the drive as its contents (from an
    /// offset into a buffer: how much there was, 0 at the end; `size` in
    /// all), if that's not what's there already. Says whether it did.
    pub fn save_from(&mut self, size: u64, read: impl Fn(u64, &mut [u8]) -> usize) -> Result<bool> {
        let changes = self.compare(&read).unwrap_or(Changes::all());
        if !changes.any {
            return Ok(false);
        }
        if changes.few(size).is_some_and(|pieces| self.change(changes.size, size, &pieces, &read).is_ok()) {
            return Ok(true);
        }
        self.put(|writer| {
            let mut piece = vec![0; COPY_PIECE];
            loop {
                match read(writer.size(), &mut piece) {
                    0 => return Ok(()),
                    count => writer.write(&piece[..count])?,
                }
            }
        })?;
        Ok(true)
    }

    /// Where what `read` gives isn't what the file holds on the drive.
    fn compare(&self, read: impl Fn(u64, &mut [u8]) -> usize) -> Result<Changes> {
        let inner = self.claim.inner().ok_or("that file isn't open")?;
        let mut old = reader_on(&self.mount, &inner)?;
        let mut changes = Changes::none(old.size);
        let (mut there, mut here) = (vec![0; COPY_PIECE], vec![0; COPY_PIECE]);
        let mut at = 0;
        loop {
            let (was, is) = (old.read_at(at, &mut there)?, read(at, &mut here));
            if is < was || changes.pieces.is_none() {
                return Ok(Changes::all());
            }
            for (i, (was, is)) in there[..was].chunks(fat::PIECE).zip(here[..was].chunks(fat::PIECE)).enumerate() {
                if was != is {
                    let start = at + (i * fat::PIECE) as u64;
                    changes.add(start, start + is.len() as u64);
                }
            }
            if is > was {
                changes.add(at + was as u64, at + is as u64);
            }
            if is < COPY_PIECE {
                return Ok(changes);
            }
            at += is as u64;
        }
    }

    /// Changes `pieces` of the file where they are on the drive, and adds
    /// what it's grown by from `old` to `size`, to what `read` gives. Not if
    /// it's sealed there, or is to be.
    fn change(&self, old: u64, size: u64, pieces: &[u32], read: impl Fn(u64, &mut [u8]) -> usize) -> Result<()> {
        let inner = self.claim.inner().ok_or("that file isn't open")?;
        let there = reader_on(&self.mount, &inner)?;
        if !matches!(there.kind, ReadKind::Plain(_)) || vault::applies(&self.mount.name, &inner) && vault::enabled() {
            return Err("that file is sealed");
        }
        while_nobody_reads(&self.mount, &inner, || {
            self.mount.volume.change(&inner, (old, size), pieces, |at, buffer| {
                let count = read(at, buffer);
                // (Cut shorter just now, by who has it mapped.)
                buffer[count..].fill(0);
            })
        })
    }

    /// Makes what `fill` writes its contents on the drive, where it is now
    /// (moved aside, if it was replaced or deleted while open).
    fn put(&self, fill: impl FnOnce(&mut FileWriter) -> Result<()>) -> Result<()> {
        let inner = self.claim.inner().ok_or("that file isn't open")?;
        let mut writer = writer_on(&self.mount, &inner, false)?;
        fill(&mut writer)?;
        while_nobody_reads(&self.mount, &inner, || writer.finish())?;
        self.mount.volume.written_whole(&inner);
        Ok(())
    }
}

/// Whether `problem` says that a file is in use, just now or for as long as
/// a program has it open.
pub fn says_in_use(problem: &str) -> bool {
    [OPEN, CHANGING, BOTH_CHANGING].contains(&problem)
}

/// How long to wait for whoever is just making, saving, moving or deleting
/// a file, which takes a moment, or closing it.
const PATIENCE: u64 = 5000;

/// Does `f`, which uses the files at `paths`: again, while it can't because
/// someone is changing one of them.
pub fn patiently<T>(paths: &[&str], f: impl Fn() -> Result<T>) -> Result<T> {
    let until = crate::interrupts::ticks() + PATIENCE * crate::interrupts::TIMER_HZ / 1000;
    let mut free = 0;
    loop {
        let problem = match f() {
            Err(problem) if says_in_use(problem) => problem,
            done => return done,
        };
        // (No one is: they've finished since. Or it's something else that's
        // in the way, a file open in a folder say, and stays there.)
        free = if paths.iter().any(|path| !writers_in(path).is_empty()) { 0 } else { free + 1 };
        if free > 5 || crate::interrupts::ticks() >= until || crate::scheduler::should_stop() {
            return Err(problem);
        }
        crate::scheduler::sleep(1);
    }
}

/// For moving or deleting the file (or folder) at `inner` on `mount`: a
/// claim on it, or None if programs have it (or something in it) open and
/// it can go on being theirs meanwhile. Those who write to it must be
/// `held` off by the caller (the numbers of their claims): else it's in
/// use.
fn claim_or_shared(mount: &Mount, inner: &str, held: &[u64]) -> Result<Option<Claim>> {
    let problem = match claim(mount, inner, Use::Changing) {
        Ok(claim) => return Ok(Some(claim)),
        Err(problem) => problem,
    };
    match may_move(&IN_USE.lock(), mount, inner, held) {
        true => Ok(None),
        false => Err(problem),
    }
}

/// Whether what's at `inner` on `mount` may be moved or deleted though it's
/// in use: not while someone who isn't `held` off writes to it, or (a
/// folder) to something in it; nor a folder that's being copied, or that
/// something in it is, which is gone through by the names in it; nor in a
/// folder that's being changed or copied. Asked again with `IN_USE` held
/// for the move itself: someone may have opened it to write since.
fn may_move(in_use: &[InUse], mount: &Mount, inner: &str, held: &[u64]) -> bool {
    let key = use_key(mount, inner);
    let folder = mount.volume.stat(inner).is_ok_and(|entry| entry.is_dir);
    !in_use.iter().filter(|u| u.how != Use::Folder).any(|u| match past(&u.key, &key) {
        Some(_) => u.how.alone() && !held.contains(&u.id) || folder && u.how == Use::Copying,
        None => overlaps(&u.key, &key),
    })
}

/// Whoever uses what has the key `from`, or (a folder) something in it,
/// uses it at `inner` on `mount` from now on: it's been moved there. (Each
/// keeps its number.) Called with `IN_USE` held since before the move, so
/// no one finds anything at one place that's at the other.
fn follow(in_use: &mut [InUse], from: &str, mount: &Arc<Mount>, inner: &str) {
    let to = use_key(mount, inner);
    cache::follow(from, &to);
    watch::follow(from, &to);
    // (A key is its path in small letters, as long as that: what's past the
    // folder in one is in the other.)
    let moved = |key: &mut String, at: &mut String| {
        let Some(rest) = past(key, from).map(str::len) else { return };
        *at = match rest {
            0 => String::from(inner),
            _ => {
                let old = at.trim_matches('/');
                format!("{}{}", inner.trim_matches('/'), &old[old.len() - rest..])
            }
        };
        *key = format!("{to}{}", &key[key.len() - rest..]);
    };
    for user in in_use.iter_mut() {
        moved(&mut user.key, &mut user.inner);
    }
    // (If it was to be deleted once they're done, it still is.)
    for (key, _, at) in GOING.lock().iter_mut() {
        moved(key, at);
    }
}

/// The start of the name of a file moved `aside`: a number follows.
const HIDDEN: &str = ".genesis-replaced-";

/// Where the file at `inner` on `mount` goes when it's deleted or replaced
/// while programs have it open, for them to go on using it (as Linux's do a
/// file without a name): a hidden name of its own, at the top of its drive
/// (so its folder can be deleted), or, if files are encrypted differently
/// there, in its folder.
fn aside(mount: &Mount, inner: &str) -> String {
    let folder = match inner.trim_matches('/').rsplit_once('/') {
        Some((folder, _)) if vault::applies(&mount.name, inner) != vault::applies(&mount.name, "x") => folder,
        _ => "",
    };
    loop {
        let id = NEXT_USE.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
        let path = format!("{folder}/{HIDDEN}{id}");
        let path = path.trim_start_matches('/');
        // (One could be left from before the power went.)
        if mount.volume.stat(path).is_err() {
            return String::from(path);
        }
    }
}

/// Deletes the file at `path`, as Linux does, even if programs have it
/// open: then it's moved aside for them (see `aside`), and deleted when the
/// last closes it. `held`: see `claim_or_shared`.
pub fn move_aside(path: &str, held: Option<u64>) -> Result<()> {
    let (mount, inner) = resolve_for_change(path)?;
    if mount.volume.stat(&inner)?.is_dir {
        return Err("that's a folder");
    }
    let key = use_key(&mount, &inner);
    loop {
        if let Some(_claim) = claim_or_shared(&mount, &inner, held.as_slice())? {
            let removed = remove_at(&mount, &inner);
            cache::forget(&mount, &inner);
            return removed;
        }
        let _still = COMPANIONS.lock();
        // (No one opens or closes it meanwhile.)
        let mut in_use = IN_USE.lock();
        if !in_use.iter().any(|u| u.key == key) {
            continue;
        }
        if !may_move(&in_use, &mount, &inner, held.as_slice()) {
            return Err(BOTH_CHANGING);
        }
        let aside = aside(&mount, &inner);
        mount.volume.move_entry(&inner, &aside)?;
        watch::unlinked(&mount, &inner, false);
        follow(&mut in_use, &key, &mount, &aside);
        leave_aside(&mount, aside);
        return Ok(());
    }
}

/// The file at `inner` on `mount`, moved aside, goes when the last closes
/// it. (Called with `IN_USE` held, so none has yet.)
fn leave_aside(mount: &Arc<Mount>, inner: String) {
    let key = use_key(mount, &inner);
    let mut going = GOING.lock();
    going.retain(|(k, _, _)| *k != key);
    going.push((key, mount.clone(), inner));
}

/// Something has the name a file was to have.
pub const THERE: &str = "something with that name is already there";
/// (Linux programs copy it then, as they do between drives on Linux.)
const ELSEWHERE: &str = "that's on another drive, or kept another way there, so it would have to be copied";

/// Moves `from` to `to`, where there's nothing yet, as Linux's `rename`
/// does, even if programs have it open, or (a folder) what's in it: they go
/// on using it where it is then. (Not to another drive, or into or out of
/// the part that's encrypted.) `held`: see `claim_or_shared`.
pub fn move_open(from: &str, to: &str, held: &[u64]) -> Result<()> {
    let ((from_mount, from_inner), (to_mount, to_inner)) = resolve_move(from, to)?;
    let (from_key, to_key) = (use_key(&from_mount, &from_inner), use_key(&to_mount, &to_inner));
    if from_key != to_key && past(&to_key, &from_key).is_some() {
        return Err("a folder can't be moved into itself");
    }
    let ours = claim_or_shared(&from_mount, &from_inner, held)?;
    // (Its own name in other letters, large or small, isn't in the way.)
    let _there = if from_key == to_key {
        None
    } else {
        let there = claim(&to_mount, &to_inner, Use::Changing)?;
        if exists(to) {
            return Err(THERE);
        }
        Some(there)
    };
    let _still = COMPANIONS.lock();
    let mut in_use = IN_USE.lock();
    if ours.is_none() && !may_move(&in_use, &from_mount, &from_inner, held) {
        return Err(BOTH_CHANGING);
    }
    from_mount.volume.move_entry(&from_inner, &to_inner)?;
    follow(&mut in_use, &from_key, &to_mount, &to_inner);
    watch::moved((&from_mount, &from_inner), (&to_mount, &to_inner), None);
    Ok(())
}

/// Moves the file at `from` to `to` in place of the file there, as Linux's
/// `rename` does, even if programs have either open: they go on using the
/// one they opened (what was at `to` is moved aside for them: see
/// `move_aside`). If it fails, both are as they were (see
/// `fat::Volume::replace`). `held`: whose writing to each is held off (see
/// `claim_or_shared`).
pub fn replace(from: &str, to: &str, held: [Option<u64>; 2]) -> Result<()> {
    let ((from_mount, from_inner), (to_mount, to_inner)) = resolve_move(from, to)?;
    let ours = claim_or_shared(&from_mount, &from_inner, held[0].as_slice())?;
    let theirs = claim_or_shared(&to_mount, &to_inner, held[1].as_slice())?;
    if from_mount.volume.stat(&from_inner)?.is_dir || to_mount.volume.stat(&to_inner)?.is_dir {
        return Err("that's a folder");
    }
    let (from_key, to_key) = (use_key(&from_mount, &from_inner), use_key(&to_mount, &to_inner));
    let _still = COMPANIONS.lock();
    let mut in_use = IN_USE.lock();
    if ours.is_none() && !may_move(&in_use, &from_mount, &from_inner, held[0].as_slice()) || theirs.is_none() && !may_move(&in_use, &to_mount, &to_inner, held[1].as_slice()) {
        return Err(BOTH_CHANGING);
    }
    // (Closed since, or not: then it's to be kept for them.)
    let aside = (theirs.is_none() && in_use.iter().any(|u| u.key == to_key)).then(|| aside(&to_mount, &to_inner));
    from_mount.volume.replace(&from_inner, &to_inner, aside.as_deref())?;
    let kept = aside.is_some();
    let replaced = match aside {
        Some(aside) => {
            let key = use_key(&to_mount, &aside);
            follow(&mut in_use, &to_key, &to_mount, &aside);
            leave_aside(&to_mount, aside);
            key
        }
        None => {
            let key = watch::nameless();
            watch::follow(&to_key, &key);
            key
        }
    };
    follow(&mut in_use, &from_key, &to_mount, &to_inner);
    watch::moved((&from_mount, &from_inner), (&to_mount, &to_inner), Some(&replaced));
    if !kept {
        watch::gone(&replaced);
    }
    Ok(())
}

/// Where a move goes from and to, if it may.
fn resolve_move(from: &str, to: &str) -> Result<((Arc<Mount>, String), (Arc<Mount>, String))> {
    // (Between drives that comes first, as on Linux, even if one is
    // read-only: a program that hears it copies the file instead.)
    if resolve(from)?.0.name != resolve(to)?.0.name {
        return Err(ELSEWHERE);
    }
    let (from, to) = (resolve_for_change(from)?, resolve_for_change(to)?);
    refuse_moving_account(&from.1)?;
    if !kept_alike((&from.0, &from.1), (&to.0, &to.1)) {
        return Err(ELSEWHERE);
    }
    Ok((from, to))
}

/// Whether files at these two places are kept on one drive in one way
/// (sealed, or not): only then does moving one leave its contents where
/// they are.
fn kept_alike((a, a_inner): (&Mount, &str), (b, b_inner): (&Mount, &str)) -> bool {
    a.name == b.name && vault::applies(&a.name, a_inner) == vault::applies(&b.name, b_inner)
}

/// A file's contents (opened, if it's sealed: see `vault`).
pub fn read(path: &str) -> Result<Vec<u8>> {
    open_read(path)?.read_start(u64::MAX)
}

/// The first `most` bytes of a file (all of it, if it's shorter): only
/// those are read from the disk (if it's sealed whole, all of it).
pub fn read_prefix(path: &str, most: usize) -> Result<Vec<u8>> {
    open_read(path)?.read_start(most as u64)
}

/// Writes a file: sealed, if it's on the data drive and encryption is on.
pub fn write(path: &str, contents: &[u8]) -> Result<()> {
    let (mount, inner) = resolve_for_change(path)?;
    let _changing = claim(&mount, &inner, Use::Changing)?;
    let made = mount.volume.stat(&inner).is_err();
    write_on(&mount, &inner, contents)?;
    watch::written(&mount, &inner, made);
    Ok(())
}

fn write_on(mount: &Mount, inner: &str, contents: &[u8]) -> Result<()> {
    if vault::applies(&mount.name, inner) && vault::enabled() {
        let sealed = vault::seal(contents).ok_or("your files are encrypted, and locked: sign in first")?;
        return cache::while_changing(mount, inner, || mount.volume.write(inner, &sealed));
    }
    cache::while_changing(mount, inner, || mount.volume.write(inner, contents))
}

/// Seals a file that's on the drive as it is, if it isn't sealed already:
/// for turning encryption on. Returns whether it sealed it. It's read and
/// sealed a piece at a time, so a file of any size can be.
pub fn seal_in_place(path: &str) -> Result<bool> {
    let (mount, inner) = resolve_for_change(path)?;
    let _changing = claim(&mount, &inner, Use::Changing)?;
    let mut old = reader_on(&mount, &inner)?;
    if !matches!(old.kind, ReadKind::Plain(_)) {
        return Ok(false);
    }
    let mut writer = writer_on(&mount, &inner, false)?;
    if writer.part.as_ref().is_none_or(|part| part.sealer.is_none()) {
        return Ok(false);
    }
    copy_into(&mut old, &mut writer)?;
    cache::while_changing(&mount, &inner, || writer.finish())?;
    Ok(true)
}

/// Everything `reader` reads, written to `writer`, a piece at a time: all
/// of one version of it, if it's being changed meanwhile.
fn copy_into(reader: &mut FileReader, writer: &mut FileWriter) -> Result<()> {
    reader.held(|reader| {
        let mut piece = vec![0; COPY_PIECE];
        let mut at = 0;
        loop {
            let count = reader.read_now(at, &mut piece)?;
            if count == 0 {
                return Ok(());
            }
            writer.write(&piece[..count])?;
            at += count as u64;
        }
    })
}

/// The account file, the key to the files and the keychain
/// (`genesis/account.txt`, `vault.txt` and `keychain.txt` on a drive):
/// changed only by their own modules (with `write_guarded`), never by
/// programs, the shell or Files.
fn is_guarded(inner: &str) -> bool {
    let inner = inner.trim_matches('/');
    // (What's in the notes of changes is written into files when the drive's
    // next mounted, any files: see fat/change.rs.)
    ["genesis/account.txt", "genesis/vault.txt", "genesis/keychain.txt", fat::NOTES].iter().any(|g| inner.eq_ignore_ascii_case(g))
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
    // (By bytes: a name's 8th may be in the middle of a character.)
    !mount.read_only && (inner.eq_ignore_ascii_case("genesis") || inner.len() > 8 && inner.as_bytes()[..8].eq_ignore_ascii_case(b"genesis/"))
}

/// The same, of `name` in the folder `folder`, which isn't private itself.
pub fn is_private_in(folder: &str, name: &str) -> bool {
    name.eq_ignore_ascii_case("genesis") && is_private(&absolute(folder, name))
}

/// What a symbolic link's file starts with. FAT has no links, so one is
/// kept as a small file marked with FAT's "system" attribute, holding this
/// and then where it points, as Cygwin keeps them. Linux programs make and
/// follow them (see linux/paths.rs); to the rest of Genesis they're files.
const LINK_START: &[u8] = b"!<symlink>";
/// The longest place a link may point to (Linux's PATH_MAX).
const MAX_LINK: usize = 4096;

/// Makes a symbolic link at `path` to `target`.
pub fn make_link(path: &str, target: &str) -> Result<()> {
    if target.is_empty() || target.len() >= MAX_LINK || target.contains('\0') {
        return Err("that isn't a valid place for a link to point");
    }
    if exists(path) {
        return Err(THERE);
    }
    let mut contents = Vec::from(LINK_START);
    contents.extend_from_slice(target.as_bytes());
    contents.push(0);
    write_marked(path, &contents)
}

/// Writes a file and marks it (a link, a socket): no one opens it before
/// it's marked, as a file that isn't one.
fn write_marked(path: &str, contents: &[u8]) -> Result<()> {
    let (mount, inner) = resolve_for_change(path)?;
    let _changing = claim(&mount, &inner, Use::Changing)?;
    write_on(&mount, &inner, contents)?;
    if let Err(problem) = mount.volume.mark_system(&inner) {
        let _ = remove_at(&mount, &inner);
        return Err(problem);
    }
    watch::done_on(&mount, &inner, watch::MADE);
    Ok(())
}

/// The start of the marked file at `path`, which `entry` is: read, if it
/// wasn't at hand, once whoever is just replacing it has.
fn held(path: &str, entry: &Listed, most: usize) -> Option<Vec<u8>> {
    match &entry.holds {
        Some(holds) => Some(holds.clone()),
        None => patiently(&[path], || read_prefix(path, most)).ok(),
    }
}

/// What a socket's file starts with: a Linux program names a socket by a
/// file (`bind`), and others connect to it by that name. Marked as a link
/// is, it holds this and the socket's number, by which it's found.
const SOCKET_START: &[u8] = b"!<socket>";

/// Makes the file for socket `id` at `path`.
pub fn make_socket(path: &str, id: u64) -> Result<()> {
    if exists(path) {
        return Err(THERE);
    }
    let mut contents = Vec::from(SOCKET_START);
    contents.extend_from_slice(&id.to_le_bytes());
    write_marked(path, &contents)
}

/// The number of the socket whose file is at `path`, if it's one (`entry`
/// is what `stat` says of it).
pub fn socket_id(path: &str, entry: &Listed) -> Option<u64> {
    if !entry.marked || entry.size != (SOCKET_START.len() + 8) as u64 {
        return None;
    }
    let contents = held(path, entry, SOCKET_START.len() + 8)?;
    Some(u64::from_le_bytes(contents.strip_prefix(SOCKET_START)?.try_into().ok()?))
}

/// Where the symbolic link at `path` points, if it's one (`entry` is what
/// `stat` says of it).
pub fn link_target(path: &str, entry: &Listed) -> Option<String> {
    may_be_link(entry).then(|| held(path, entry, LINK_START.len() + MAX_LINK)).flatten().and_then(|contents| target_in(&contents))
}

fn may_be_link(entry: &Listed) -> bool {
    entry.marked && entry.size <= (LINK_START.len() + MAX_LINK) as u64
}

/// Where a link whose file holds `contents` points.
fn target_in(contents: &[u8]) -> Option<String> {
    let target = contents.strip_prefix(LINK_START)?.split(|&b| b == 0).next()?;
    core::str::from_utf8(target).ok().filter(|t| !t.is_empty()).map(String::from)
}

/// Whether the file claimed with the number `id` is a symbolic link's: a
/// link took a file's place just as that was opened.
pub fn claimed_link(id: u64) -> bool {
    let Some(path) = claimed_path(id) else { return false };
    if !stat(&path).is_ok_and(|entry| may_be_link(&entry)) {
        return false;
    }
    // (Who asks has it open, so its contents stay where they are.)
    let contents = resolve(&path).and_then(|(mount, inner)| reader_on(&mount, &inner)?.read_start((LINK_START.len() + MAX_LINK) as u64));
    contents.is_ok_and(|contents| target_in(&contents).is_some())
}

/// Held while what's kept with a file is read or changed (see `Kept`), and
/// while a file or folder is moved or deleted, which takes that along. Taken
/// before `IN_USE`, and never held as a `Claim` is dropped.
static COMPANIONS: Mutex<()> = Mutex::new(());

/// The most that's kept with one file.
const MAX_KEPT: u64 = 1 << 20;

/// What's kept with a file or folder that FAT can't keep with it, in its
/// companion, a hidden file beside it (see `fat::companion`), which goes
/// where it goes. Nothing's moved or deleted while someone has this.
pub struct Kept {
    mount: Arc<Mount>,
    /// The companion's path on the drive.
    inner: String,
    _still: crate::sync::MutexGuard<'static, ()>,
}

/// What's kept with the file or folder that's where `place` says, asked
/// once nothing is being moved. None if nothing can be: it's a drive's top
/// folder, or its name is too long for a companion's to be one.
pub fn kept_with(place: impl FnOnce() -> Option<String>) -> Result<Option<Kept>> {
    let still = COMPANIONS.lock();
    let path = place().ok_or("no such file or folder")?;
    if is_root(&path) {
        return Ok(None);
    }
    let (mount, inner) = resolve(&path)?;
    mount.volume.stat(&inner)?;
    let inner = inner.trim_matches('/');
    let (folder, name) = inner.rsplit_once('/').unwrap_or(("", inner));
    if name.is_empty() || fat::companion_of(name).is_some() {
        return Ok(None);
    }
    let Some(its_name) = fat::companion(name) else { return Ok(None) };
    let inner = if folder.is_empty() { its_name } else { format!("{folder}/{its_name}") };
    Ok(Some(Kept { mount, inner, _still: still }))
}

impl Kept {
    /// All of it, if there's anything.
    pub fn read(&self) -> Result<Option<Vec<u8>>> {
        match self.mount.volume.stat(&self.inner) {
            Ok(entry) if !entry.is_dir => reader_on(&self.mount, &self.inner)?.read_start(MAX_KEPT).map(Some),
            _ => Ok(None),
        }
    }

    /// Keeps `contents` in its place: sealed, if the file is.
    pub fn write(&self, contents: &[u8]) -> Result<()> {
        self.may_change()?;
        write_on(&self.mount, &self.inner, contents)
    }

    /// Keeps nothing with it any more.
    pub fn remove(&self) -> Result<()> {
        self.may_change()?;
        self.mount.volume.remove(&self.inner)
    }

    fn may_change(&self) -> Result<()> {
        resolve_for_change(&format!("/{}/{}", self.mount.name, self.inner)).map(|_| ())
    }
}

/// Whether `inner` on `mount` is the companion of a file that's there: it's
/// the file's, and no one opens, moves or deletes it by its own name.
fn is_companion(mount: &Mount, inner: &str) -> bool {
    let inner = inner.trim_matches('/');
    let (folder, name) = inner.rsplit_once('/').unwrap_or(("", inner));
    fat::companion_of(name).is_some_and(|owner| mount.volume.stat(&format!("{folder}/{owner}")).is_ok())
}

/// Keeps with the file (or folder) at `to` what's kept with the one at
/// `from`, which it's a copy of.
fn copy_kept(from: &str, to: &str) -> Result<()> {
    let kept = kept_with(|| Some(String::from(from)))?.map(|kept| kept.read()).transpose()?.flatten();
    if let Some(contents) = kept
        && let Some(copy) = kept_with(|| Some(String::from(to)))?
    {
        copy.write(&contents)?;
    }
    Ok(())
}

/// Seals what's kept with the file or folder at `path`, if it isn't sealed
/// already: for turning encryption on (see `seal_in_place`).
pub fn seal_kept(path: &str) -> Result<()> {
    let Some(kept) = kept_with(|| Some(String::from(path)))? else { return Ok(()) };
    if kept.mount.volume.stat(&kept.inner).is_err() || !matches!(reader_on(&kept.mount, &kept.inner)?.kind, ReadKind::Plain(_)) {
        return Ok(());
    }
    match kept.read()? {
        Some(contents) => kept.write(&contents),
        None => Ok(()),
    }
}

/// Deletes the file, or empty folder, at `inner` on `mount`, which the
/// caller has claimed, and what's kept with it.
fn remove_at(mount: &Mount, inner: &str) -> Result<()> {
    let _still = COMPANIONS.lock();
    let folder = mount.volume.stat(inner).is_ok_and(|entry| entry.is_dir);
    mount.volume.remove(inner)?;
    watch::unlinked(mount, inner, folder);
    watch::gone(&use_key(mount, inner));
    Ok(())
}

pub fn make_dir(path: &str) -> Result<()> {
    let (mount, inner) = resolve_for_change(path)?;
    make_dir_on(&mount, &inner)
}

fn make_dir_on(mount: &Mount, inner: &str) -> Result<()> {
    mount.volume.make_dir(inner)?;
    watch::done_on(mount, inner, watch::MADE | watch::FOLDER);
    Ok(())
}

pub fn remove(path: &str) -> Result<()> {
    let (mount, inner) = resolve_for_change(path)?;
    let _changing = claim(&mount, &inner, Use::Changing)?;
    let removed = remove_at(&mount, &inner);
    cache::forget(&mount, &inner);
    if removed.is_ok() {
        folders_gone(&mount, &inner);
    }
    removed
}

/// Gives the file or folder at `path` a new name, in the same folder.
pub fn rename(path: &str, new_name: &str) -> Result<()> {
    let (mount, inner) = resolve_for_change(path)?;
    refuse_moving_account(&inner)?;
    let (folder, _) = inner.trim_matches('/').rsplit_once('/').unwrap_or(("", ""));
    let new_inner = if folder.is_empty() { String::from(new_name) } else { format!("{folder}/{new_name}") };
    let (key, new_key) = (use_key(&mount, &inner), use_key(&mount, &new_inner));
    let _changing = claim(&mount, &inner, Use::Changing)?;
    // (No one makes a file by that name meanwhile.)
    let _there = (key != new_key).then(|| claim(&mount, &new_inner, Use::Changing)).transpose()?;
    let _still = COMPANIONS.lock();
    let mut in_use = IN_USE.lock();
    mount.volume.rename(&inner, new_name)?;
    // (Nothing in it is open, but folders may be.)
    follow(&mut in_use, &key, &mount, &new_inner);
    watch::moved((&mount, &inner), (&mount, &new_inner), None);
    Ok(())
}

/// Moves a file or folder to `to`, which mustn't exist yet. On one drive
/// only its entry moves; between drives, or into or out of the part of the
/// data drive that's encrypted, it's copied and then deleted.
pub fn move_to(from: &str, to: &str) -> Result<()> {
    let (from_mount, from_inner) = resolve_for_change(from)?;
    let (to_mount, to_inner) = resolve_for_change(to)?;
    refuse_moving_account(&from_inner)?;
    let _changing = (claim(&from_mount, &from_inner, Use::Changing)?, claim(&to_mount, &to_inner, Use::Changing)?);
    if !exists(from) {
        return Err("no such file or folder");
    }
    if exists(to) {
        return Err(THERE);
    }
    if is_dir(from) && to.len() > from.len() && to.as_bytes()[..from.len()].eq_ignore_ascii_case(from.as_bytes()) && to.as_bytes()[from.len()] == b'/' {
        return Err("a folder can't be moved into itself");
    }
    if kept_alike((&from_mount, &from_inner), (&to_mount, &to_inner)) {
        let _still = COMPANIONS.lock();
        let mut in_use = IN_USE.lock();
        from_mount.volume.move_entry(&from_inner, &to_inner)?;
        // (Nothing in it is open, but folders may be.)
        follow(&mut in_use, &use_key(&from_mount, &from_inner), &to_mount, &to_inner);
        watch::moved((&from_mount, &from_inner), (&to_mount, &to_inner), None);
        return Ok(());
    }
    let moved = copy_within(from, to, 0, true).and_then(|()| remove_all_within(from, 0));
    // (Nothing cached is either path's after: see cache.rs.)
    cache::forget(&from_mount, &from_inner);
    cache::forget(&to_mount, &to_inner);
    if moved.is_ok() {
        folders_gone(&from_mount, &from_inner);
    }
    moved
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
    let (mount, inner) = resolve_for_change(path)?;
    let _changing = claim(&mount, &inner, Use::Changing)?;
    let removed = remove_all_within(path, 0);
    cache::forget(&mount, &inner);
    if removed.is_ok() {
        folders_gone(&mount, &inner);
    }
    removed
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
    let (mount, inner) = resolve_for_change(path)?;
    remove_at(&mount, &inner)
}

/// Copies a file, or a folder and everything in it, to `to` (which
/// mustn't exist yet, and mustn't be inside `from`).
pub fn copy(from: &str, to: &str) -> Result<()> {
    let (from_mount, from_inner) = resolve(from)?;
    let (to_mount, to_inner) = resolve_for_change(to)?;
    let _claims = (claim_to_copy(&from_mount, &from_inner)?, claim(&to_mount, &to_inner, Use::Changing)?);
    copy_within(from, to, 0, false)
}

/// Copies what's at `from`, which no one else can use meanwhile if it's
/// `ours`; else programs may open what's in it and save it.
fn copy_within(from: &str, to: &str, depth: usize, ours: bool) -> Result<()> {
    if depth > MAX_DEPTH {
        return Err("those folders go too deep (or loop)");
    }
    if !is_dir(from) {
        // A piece at a time, so a file of any size can be copied.
        let (from_mount, from_inner) = resolve(from)?;
        let (to_mount, to_inner) = resolve_for_change(to)?;
        let mut reader = if ours { reader_on(&from_mount, &from_inner)? } else { open_to_copy(&from_mount, &from_inner)? };
        let existed = to_mount.volume.stat(&to_inner).is_ok();
        let mut writer = writer_on(&to_mount, &to_inner, false)?;
        let copied = copy_into(&mut reader, &mut writer).and_then(|()| writer.finish());
        // (A copy that didn't finish, the disk full say, leaves nothing.)
        if copied.is_err() && !existed {
            let _ = remove_at(&to_mount, &to_inner);
        }
        cache::forget(&to_mount, &to_inner);
        copied?;
        watch::written(&to_mount, &to_inner, false);
        return copy_kept(from, to);
    }
    if to.starts_with(from) && to[from.len()..].starts_with('/') {
        return Err("a folder can't be copied into itself");
    }
    let (to_mount, to_inner) = resolve_for_change(to)?;
    make_dir_on(&to_mount, &to_inner)?;
    for entry in list(from)? {
        copy_within(&child(from, &entry.name)?, &child(to, &entry.name)?, depth + 1, ours)?;
    }
    copy_kept(from, to)
}

/// Whether things can be made, changed and deleted in the folder `path`.
pub fn writable(path: &str) -> bool {
    !is_root(path) && resolve(path).is_ok_and(|(mount, _)| !mount.read_only)
}

/// Whether there's a file or folder at `path`.
pub fn exists(path: &str) -> bool {
    is_root(path) || resolve(path).and_then(|(mount, inner)| mount.volume.stat(&inner)).is_ok()
}
