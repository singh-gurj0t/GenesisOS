//! Mount points: every top-level folder ("/boot", "/data") is a filesystem
//! on some disk. Paths look like "/data/notes/todo.txt".

use alloc::format;
use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec;
use alloc::vec::Vec;

use spin::Mutex;

use crate::fat::{self, Entry, Kind, Volume};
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

/// The size and free space of the drive `path` is on: bytes a block (a
/// cluster), blocks in all, and free ones; and whether it's read-only.
pub fn free_space(path: &str) -> Result<(u64, u64, u64, bool)> {
    let (mount, _) = resolve(path)?;
    let (block, total, free) = mount.volume.free_space()?;
    Ok((block, total, free, mount.read_only))
}

/// Whether `name` is a drive's, as the top folder of a path ("data").
pub fn is_drive(name: &str) -> bool {
    MOUNTS.lock().iter().any(|m| m.name.eq_ignore_ascii_case(name))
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
}

impl From<&Entry> for Listed {
    fn from(entry: &Entry) -> Listed {
        Listed { name: entry.name.clone(), is_dir: entry.is_dir, size: entry.size as u64, modified: entry.modified, marked: entry.system }
    }
}

/// The file or folder at `path`.
pub fn stat(path: &str) -> Result<Listed> {
    if is_root(path) {
        return Ok(Listed { name: String::new(), is_dir: true, size: 0, modified: (0, 0), marked: false });
    }
    let (mount, inner) = resolve(path)?;
    let entry = mount.volume.stat(&inner)?;
    let mut listed = Listed::from(&entry);
    // A sealed file's size is what it holds, opened.
    if !listed.is_dir && vault::applies(&mount.name, &inner) && let Ok(reader) = reader_on(&mount, &inner) {
        listed.size = reader.size();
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
    /// Writing it, or changing it (deleting, moving, replacing): one at a
    /// time, and nothing reads it meanwhile. For a folder, that's everything
    /// in it too.
    Changing,
    /// Open to change anywhere in (a `FileEditor`): as `Changing`, but it
    /// may be moved aside while open (see `replace`), and goes with it.
    Editing,
}

impl Use {
    /// Whether nothing else may use it meanwhile.
    fn alone(self) -> bool {
        self != Use::Reading
    }
}

struct InUse {
    id: u64,
    /// The volume and the path on it, in lowercase (FAT ignores case).
    key: String,
    how: Use,
    /// The path on the volume, as it is (it changes if the file's moved
    /// aside while open).
    inner: String,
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
            let _ = mount.volume.remove(&inner);
        }
    }
}

/// Files deleted while open (see `remove_when_closed`): each one's key, its
/// drive, and its path there.
static GOING: Mutex<Vec<(String, Arc<Mount>, String)>> = Mutex::new(Vec::new());

/// Deletes the file at `path`, as Linux does: now, if nothing has it open;
/// else once the last program that has it open closes it (its name stays
/// till then).
pub fn remove_when_closed(path: &str) -> Result<()> {
    let (mount, inner) = resolve_for_change(path)?;
    if mount.volume.stat(&inner)?.is_dir {
        return Err("that's a folder");
    }
    let key = use_key(&mount, &inner);
    {
        let in_use = IN_USE.lock();
        if in_use.iter().any(|u| u.key == key) {
            let mut going = GOING.lock();
            if !going.iter().any(|(k, _, _)| *k == key) {
                going.push((key, mount.clone(), inner));
            }
            return Ok(());
        }
    }
    remove(path)
}

fn use_key(mount: &Mount, inner: &str) -> String {
    format!("{}/{}", mount.source, inner.trim_matches('/').to_ascii_lowercase())
}

/// Whether `a` is `b`, or one is in the other (a folder).
fn overlaps(a: &str, b: &str) -> bool {
    let within = |inner: &str, outer: &str| inner.len() > outer.len() && inner.starts_with(outer) && inner.as_bytes()[outer.len()] == b'/';
    a == b || within(a, b) || within(b, a)
}

/// Marks the file or folder at `inner` on `mount` as in use `how`, if
/// nothing else in use clashes with that.
fn claim(mount: &Mount, inner: &str, how: Use) -> Result<Claim> {
    let key = use_key(mount, inner);
    let mut in_use = IN_USE.lock();
    if let Some(other) = in_use.iter().find(|u| overlaps(&u.key, &key) && (how.alone() || u.how.alone())) {
        return Err(match (other.how.alone(), how.alone()) {
            (false, _) => "that file is open in a program",
            (true, false) => "that file is being written or changed",
            (true, true) => "that's being written or changed already",
        });
    }
    let id = NEXT_USE.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
    in_use.push(InUse { id, key, how, inner: String::from(inner) });
    Ok(Claim { id })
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
    _claim: Option<Claim>,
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
    let claim = claim(&mount, &inner, Use::Reading)?;
    let mut reader = reader_on(&mount, &inner)?;
    reader._claim = Some(claim);
    Ok(reader)
}

fn reader_on(mount: &Mount, inner: &str) -> Result<FileReader> {
    let mut raw = mount.volume.reader(inner)?;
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
    Ok(FileReader { kind, size, _claim: None })
}

impl FileReader {
    /// The file's size (opened, if it's sealed).
    pub fn size(&self) -> u64 {
        self.size
    }

    /// Reads from `offset` into `buffer`; returns how many bytes it read,
    /// which is 0 at the end of the file.
    pub fn read_at(&mut self, offset: u64, buffer: &mut [u8]) -> Result<usize> {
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
        let wanted = self.size.min(most);
        if wanted > MAX_WHOLE {
            return Err("that file is too big to open whole (at most 128 MiB)");
        }
        let mut data = Vec::new();
        data.try_reserve_exact(wanted as usize).map_err(|_| "there isn't enough memory to open that file")?;
        data.resize(wanted as usize, 0);
        let mut done = 0;
        while done < data.len() {
            match self.read_at(done as u64, &mut data[done..])? {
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
    raw: fat::Writer,
    sealer: Option<vault::Sealer>,
    size: u64,
    _claim: Option<Claim>,
    /// Where it is (opened to write a piece at a time: `open_write`).
    path: String,
}

/// Opens the file at `path` to write a piece at a time, creating it if
/// it's not there: to replace what's in it, or (`append`) to add to its end.
pub fn open_write(path: &str, append: bool) -> Result<FileWriter> {
    let (mount, inner) = resolve_for_change(path)?;
    let claim = claim(&mount, &inner, Use::Changing)?;
    let mut writer = writer_on(&mount, &inner, append)?;
    writer._claim = Some(claim);
    writer.path = String::from(path);
    Ok(writer)
}

fn writer_on(mount: &Mount, inner: &str, append: bool) -> Result<FileWriter> {
    match mount.volume.stat(inner) {
        Ok(entry) if entry.is_dir => return Err("there's a folder with that name"),
        Ok(_) => {}
        Err(_) => mount.volume.write(inner, &[])?,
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
        Ok(FileWriter { raw, sealer, size: 0, _claim: None, path: String::new() })
    };
    if !append {
        return fresh(mount);
    }
    let mut old = reader_on(mount, inner)?;
    match (&mut old.kind, seal) {
        // On its end, as it is.
        (ReadKind::Plain(_), false) => {
            let size = old.size;
            Ok(FileWriter { raw: mount.volume.writer(inner, size)?, sealer: None, size, _claim: None, path: String::new() })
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

    /// Where the file is (if it was opened with `open_write`).
    pub fn path(&self) -> &str {
        &self.path
    }

    pub fn write(&mut self, data: &[u8]) -> Result<()> {
        match &mut self.sealer {
            Some(sealer) => {
                let mut sealed = Vec::new();
                sealer.push(data, &mut sealed)?;
                self.raw.write(&sealed)?;
            }
            None => self.raw.write(data)?,
        }
        self.size += data.len() as u64;
        Ok(())
    }

    /// Writes the rest and makes it the file's contents.
    pub fn finish(mut self) -> Result<()> {
        if let Some(sealer) = self.sealer.take() {
            let mut sealed = Vec::new();
            sealer.finish(&mut sealed)?;
            self.raw.write(&sealed)?;
        }
        self.raw.finish()
    }
}

/// A file opened to read and change anywhere in (Linux's O_RDWR, and
/// O_WRONLY without O_TRUNC): read whole when it's opened (so at most 128
/// MiB), changed in memory, and written back whole when it's closed
/// (`save`), if it was changed: sealed, if it's on the data drive and
/// encryption is on. Until then the file on the drive is as it was.
pub struct FileEditor {
    mount: Arc<Mount>,
    data: Vec<u8>,
    changed: bool,
    claim: Claim,
}

/// Opens the file at `path` to change, creating it (empty) if it's not
/// there.
pub fn open_edit(path: &str) -> Result<FileEditor> {
    let (mount, inner) = resolve_for_change(path)?;
    let claim = claim(&mount, &inner, Use::Editing)?;
    let data = match mount.volume.stat(&inner) {
        Ok(entry) if entry.is_dir => return Err("there's a folder with that name"),
        Ok(_) => reader_on(&mount, &inner)?.read_start(u64::MAX)?,
        Err(_) => {
            mount.volume.write(&inner, &[])?;
            Vec::new()
        }
    };
    Ok(FileEditor { mount, data, changed: false, claim })
}

impl FileEditor {
    pub fn size(&self) -> u64 {
        self.data.len() as u64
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
        self.changed = true;
        Ok(data.len())
    }

    /// Makes it `size` long: cut, or zeros added.
    pub fn set_size(&mut self, size: u64) -> Result<()> {
        if size > MAX_WHOLE {
            return Err("that file is too big to open whole (at most 128 MiB)");
        }
        let size = size as usize;
        self.data.try_reserve(size.saturating_sub(self.data.len())).map_err(|_| "there isn't enough memory to open that file")?;
        self.data.resize(size, 0);
        self.changed = true;
        Ok(())
    }

    /// Makes it hold `data` (what its memory holds, mapped shared: see
    /// linux/memfd.rs).
    pub fn set_contents(&mut self, data: Vec<u8>) {
        self.data = data;
        self.changed = true;
    }

    /// What its memory held, if it was mapped and let go of meanwhile (see
    /// `write_back`), is what it holds.
    pub fn take_back(&mut self) {
        if HANDED_BACK.lock().is_empty() {
            return;
        }
        let Some(inner) = self.place() else { return };
        let key = use_key(&self.mount, &inner);
        let handed = {
            let mut handed = HANDED_BACK.lock();
            handed.iter().position(|(k, _)| *k == key).map(|at| handed.swap_remove(at).1)
        };
        if let Some(data) = handed {
            self.set_contents(data);
        }
    }

    /// Where it is on its drive now (moved aside, if it was replaced while
    /// open).
    fn place(&self) -> Option<String> {
        IN_USE.lock().iter().find(|u| u.id == self.claim.id).map(|u| u.inner.clone())
    }

    /// Writes it back to the drive, if it was changed: where it is now.
    pub fn save(&mut self) -> Result<()> {
        self.take_back();
        let inner = self.place().ok_or("that file isn't open")?;
        if !self.changed {
            return Ok(());
        }
        let mut writer = writer_on(&self.mount, &inner, false)?;
        for piece in self.data.chunks(COPY_PIECE) {
            writer.write(piece)?;
        }
        writer.finish()?;
        self.changed = false;
        Ok(())
    }
}

/// What was in a file's memory (mapped shared and writable: see
/// linux/memfd.rs) when it was let go of while the file was open to change,
/// by key: whoever has it open takes it from here, before it uses the file
/// again (see `FileEditor::take_back`).
static HANDED_BACK: Mutex<Vec<(String, Vec<u8>)>> = Mutex::new(Vec::new());

/// Writes `data` to the file at `path`, as its memory held: now, if
/// nothing has it open to change; else what has takes it over.
pub fn write_back(path: &str, data: Vec<u8>) {
    if write(path, &data).is_ok() {
        return;
    }
    if let Ok((mount, inner)) = resolve(path) {
        let key = use_key(&mount, &inner);
        let mut handed = HANDED_BACK.lock();
        handed.retain(|(k, _)| *k != key);
        handed.push((key, data));
    }
}

/// Moves `from` to `to`, replacing the file there, as Linux's `rename`
/// does even if programs have it open: then it's first moved aside, to a
/// hidden name in its folder, for them to go on using (as Linux's do a
/// file without a name), and deleted when the last closes it. One being
/// written a piece at a time (a `FileWriter`, which becomes the file at
/// its path when it's done) can't be.
pub fn replace(from: &str, to: &str) -> Result<()> {
    let (mount, inner) = resolve_for_change(to)?;
    let key = use_key(&mount, &inner);
    let open = {
        let in_use = IN_USE.lock();
        let users: Vec<Use> = in_use.iter().filter(|u| overlaps(&u.key, &key)).map(|u| u.how).collect();
        if users.contains(&Use::Changing) {
            return Err("that file is being written or changed");
        }
        !users.is_empty()
    };
    if !open {
        remove(to)?;
        return move_to(from, to);
    }
    if mount.volume.stat(&inner)?.is_dir {
        return Err("that's a folder");
    }
    // Aside: a name of its own in the same folder.
    let (folder, _) = inner.rsplit_once('/').unwrap_or(("", &inner));
    let id = NEXT_USE.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
    let aside_name = format!(".genesis-replaced-{id}");
    let aside = if folder.is_empty() { aside_name.clone() } else { format!("{folder}/{aside_name}") };
    mount.volume.rename(&inner, &aside_name)?;
    let aside_key = use_key(&mount, &aside);
    // Its users go with it, and it goes when they're done.
    for user in IN_USE.lock().iter_mut().filter(|u| u.key == key) {
        user.key = aside_key.clone();
        user.inner = aside.clone();
    }
    {
        let mut going = GOING.lock();
        going.retain(|(k, _, _)| *k != key);
        going.push((aside_key, mount.clone(), aside));
    }
    move_to(from, to)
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
    if vault::applies(&mount.name, &inner) && vault::enabled() {
        let sealed = vault::seal(contents).ok_or("your files are encrypted, and locked: sign in first")?;
        return mount.volume.write(&inner, &sealed);
    }
    mount.volume.write(&inner, contents)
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
    if writer.sealer.is_none() {
        return Ok(false);
    }
    copy_into(&mut old, &mut writer)?;
    writer.finish()?;
    Ok(true)
}

/// Everything `reader` reads, written to `writer`, a piece at a time.
fn copy_into(reader: &mut FileReader, writer: &mut FileWriter) -> Result<()> {
    let mut piece = vec![0; COPY_PIECE];
    let mut at = 0;
    loop {
        let count = reader.read_at(at, &mut piece)?;
        if count == 0 {
            return Ok(());
        }
        writer.write(&piece[..count])?;
        at += count as u64;
    }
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
    // (By bytes: a name's 8th may be in the middle of a character.)
    !mount.read_only && (inner.eq_ignore_ascii_case("genesis") || inner.len() > 8 && inner.as_bytes()[..8].eq_ignore_ascii_case(b"genesis/"))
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
        return Err("something with that name is already there");
    }
    let mut contents = Vec::from(LINK_START);
    contents.extend_from_slice(target.as_bytes());
    contents.push(0);
    write_marked(path, &contents)
}

/// Writes a file and marks it (a link, a socket).
fn write_marked(path: &str, contents: &[u8]) -> Result<()> {
    write(path, contents)?;
    let (mount, inner) = resolve_for_change(path)?;
    mount.volume.mark_system(&inner).inspect_err(|_| {
        let _ = remove(path);
    })
}

/// What a socket's file starts with: a Linux program names a socket by a
/// file (`bind`), and others connect to it by that name. Marked as a link
/// is, it holds this and the socket's number, by which it's found.
const SOCKET_START: &[u8] = b"!<socket>";

/// Makes the file for socket `id` at `path`.
pub fn make_socket(path: &str, id: u64) -> Result<()> {
    if exists(path) {
        return Err("something with that name is already there");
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
    let contents = read_prefix(path, SOCKET_START.len() + 8).ok()?;
    Some(u64::from_le_bytes(contents.strip_prefix(SOCKET_START)?.try_into().ok()?))
}

/// Where the symbolic link at `path` points, if it's one (`entry` is what
/// `stat` says of it).
pub fn link_target(path: &str, entry: &Listed) -> Option<String> {
    if !entry.marked || entry.size > (LINK_START.len() + MAX_LINK) as u64 {
        return None;
    }
    let contents = read_prefix(path, LINK_START.len() + MAX_LINK).ok()?;
    let target = contents.strip_prefix(LINK_START)?.split(|&b| b == 0).next()?;
    core::str::from_utf8(target).ok().filter(|t| !t.is_empty()).map(String::from)
}

pub fn make_dir(path: &str) -> Result<()> {
    let (mount, inner) = resolve_for_change(path)?;
    mount.volume.make_dir(&inner)
}

pub fn remove(path: &str) -> Result<()> {
    let (mount, inner) = resolve_for_change(path)?;
    let _changing = claim(&mount, &inner, Use::Changing)?;
    mount.volume.remove(&inner)
}

/// Gives the file or folder at `path` a new name, in the same folder.
pub fn rename(path: &str, new_name: &str) -> Result<()> {
    let (mount, inner) = resolve_for_change(path)?;
    refuse_moving_account(&inner)?;
    let _changing = claim(&mount, &inner, Use::Changing)?;
    mount.volume.rename(&inner, new_name)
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
        return Err("something with that name is already there");
    }
    if is_dir(from) && to.len() > from.len() && to.as_bytes()[..from.len()].eq_ignore_ascii_case(from.as_bytes()) && to.as_bytes()[from.len()] == b'/' {
        return Err("a folder can't be moved into itself");
    }
    if from_mount.name == to_mount.name && vault::applies(&from_mount.name, &from_inner) == vault::applies(&to_mount.name, &to_inner) {
        return from_mount.volume.move_entry(&from_inner, &to_inner);
    }
    copy_within(from, to, 0)?;
    remove_all_within(from, 0)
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
    let (mount, inner) = resolve_for_change(path)?;
    mount.volume.remove(&inner)
}

/// Copies a file, or a folder and everything in it, to `to` (which
/// mustn't exist yet, and mustn't be inside `from`).
pub fn copy(from: &str, to: &str) -> Result<()> {
    let (from_mount, from_inner) = resolve(from)?;
    let (to_mount, to_inner) = resolve_for_change(to)?;
    let _claims = (claim(&from_mount, &from_inner, Use::Reading)?, claim(&to_mount, &to_inner, Use::Changing)?);
    copy_within(from, to, 0)
}

fn copy_within(from: &str, to: &str, depth: usize) -> Result<()> {
    if depth > MAX_DEPTH {
        return Err("those folders go too deep (or loop)");
    }
    if !is_dir(from) {
        // A piece at a time, so a file of any size can be copied.
        let (from_mount, from_inner) = resolve(from)?;
        let (to_mount, to_inner) = resolve_for_change(to)?;
        let mut reader = reader_on(&from_mount, &from_inner)?;
        let existed = to_mount.volume.stat(&to_inner).is_ok();
        let mut writer = writer_on(&to_mount, &to_inner, false)?;
        let copied = copy_into(&mut reader, &mut writer).and_then(|()| writer.finish());
        // (A copy that didn't finish, the disk full say, leaves nothing.)
        if copied.is_err() && !existed {
            let _ = to_mount.volume.remove(&to_inner);
        }
        return copied;
    }
    if to.starts_with(from) && to[from.len()..].starts_with('/') {
        return Err("a folder can't be copied into itself");
    }
    let (to_mount, to_inner) = resolve_for_change(to)?;
    to_mount.volume.make_dir(&to_inner)?;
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
