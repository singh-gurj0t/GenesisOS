//! A process's open files, numbered by file descriptor. 0 is the keyboard,
//! 1 and 2 are the screen, and files on disk get the numbers after that.
//!
//! Files on disk are read and written a piece at a time (see `fs`): what's
//! read comes from the disk as it's asked for, and what's written goes to
//! the disk a megabyte or so at a time, so neither waits in memory. A file
//! being written becomes its new contents when it's closed (or its process
//! ends); until then, it's as it was.

use alloc::sync::Arc;
use alloc::vec;
use alloc::vec::Vec;

use spin::Mutex;

use crate::fs;

pub type Result<T> = core::result::Result<T, &'static str>;

// Open modes; they must match user/src/lib.rs.
pub const READ: u64 = 0;
/// Create the file, or replace what's in it.
pub const WRITE: u64 = 1;
/// Create the file if needed, and write at its end.
pub const APPEND: u64 = 2;

/// The most files a process may have open (Linux's programs number some
/// of theirs from 10 up, as a shell does): as many as Linux's usual hard
/// limit, which Wine raises itself to (its processes keep a descriptor
/// for many of their handles; updating its Windows folder ran out at 256).
pub const MAX_OPEN: usize = 4096;
/// The most a program's output caught for a pipe may hold.
const MAX_CAUGHT: usize = 16 * 1024 * 1024;

pub enum OpenFile {
    Keyboard,
    Screen,
    /// A file opened to read, from `path`.
    Reading { file: fs::FileReader, position: u64, path: alloc::string::String },
    Writing(fs::FileWriter),
    /// A file opened to read and change anywhere in (Linux's O_RDWR; see
    /// `fs::FileEditor`), from `path`.
    Editing { file: alloc::boxed::Box<Edited>, position: u64, path: alloc::string::String },
    /// What the terminal piped in (`a | b`), read from the start.
    Piped { data: Vec<u8>, position: usize },
    /// Output caught for a pipe or a file (`a | b`, `a > file`).
    Caught(Arc<Mutex<Vec<u8>>>),
    /// Closed by another of the program's threads while this one used it.
    Closed,
    /// A folder, opened to list it (a Linux program's `getdents64`): its
    /// path, and the entries not handed out yet.
    Folder { path: alloc::string::String, entries: Vec<fs::Listed>, next: usize },
    /// Linux's /dev/null: reads nothing, writes go nowhere.
    Nothing,
    /// Linux's /dev/zero (zeros) and /dev/urandom (random bytes, as good
    /// as Genesis's keys'); what's written to them goes nowhere.
    Zero,
    Random,
    /// The ends of a Linux program's pipe (see linux/pipes.rs).
    PipeIn(crate::linux::PipeReader),
    PipeOut(crate::linux::PipeWriter),
    /// A Linux program's network socket (see linux/sockets.rs).
    Socket(Arc<crate::linux::Socket>),
    /// Memory a Linux program shares (`memfd_create`, see linux/memfd.rs),
    /// read and written as a file too.
    Memory { memory: Arc<crate::linux::SharedMemory>, position: u64 },
    /// Linux's ways of waiting (see linux/events.rs): a set of files to
    /// watch (epoll), a counter (eventfd), a timer (timerfd).
    Epoll(Arc<crate::linux::Epoll>),
    Counter(Arc<crate::linux::Counter>),
    Timer(Arc<crate::linux::Timer>),
    /// A pseudo-terminal's master end, and its terminal (see linux/pty.rs).
    PtyMaster(crate::linux::PtyMaster),
    PtySlave(crate::linux::PtySlave),
    /// Linux's sound devices (see linux/sound.rs): the card's control
    /// device, and a stream to play.
    SoundControl,
    SoundPcm(Arc<crate::linux::SoundPcm>),
}

/// An open file, shared with whichever of its program's threads is using
/// it: the table is held only long enough to find it.
pub type Shared = Arc<Cell>;

impl OpenFile {
    /// Opens the file at the absolute `path`.
    pub fn open(path: &str, mode: u64) -> Result<OpenFile> {
        match mode {
            READ => Ok(OpenFile::Reading { file: fs::open_read(path)?, position: 0, path: alloc::string::String::from(path) }),
            WRITE | APPEND => Ok(OpenFile::Writing(fs::open_write(path, mode == APPEND)?)),
            _ => Err("unknown open mode"),
        }
    }

    /// Opens the file at the absolute `path` to read and change anywhere
    /// in, creating it if it's not there.
    pub fn edit(path: &str) -> Result<OpenFile> {
        let path = alloc::string::String::from(path);
        let file = Edited { editor: Mutex::new(fs::open_edit(&path)?), path: path.clone() };
        Ok(OpenFile::Editing { file: alloc::boxed::Box::new(file), position: 0, path })
    }

    /// A file being written a piece at a time that's to be changed where
    /// it's been written already (a program going back to fill in what it
    /// left blank, as a database's maker does): what's written is made
    /// the file, which is opened to change (`edit`), where it ends.
    pub fn make_editable(&mut self) -> Result<()> {
        if !matches!(self, OpenFile::Writing(_)) {
            return Ok(());
        }
        let OpenFile::Writing(writer) = core::mem::replace(self, OpenFile::Closed) else { unreachable!() };
        let path = alloc::string::String::from(writer.path());
        if path.is_empty() {
            return Err("a file being written can only be added to");
        }
        writer.finish()?;
        *self = OpenFile::edit(&path)?;
        if let OpenFile::Editing { file, position, .. } = self {
            *position = file.size();
        }
        Ok(())
    }

    /// Reads into `buffer`; returns the number of bytes read, which is 0 at
    /// the end of the file.
    pub fn read(&mut self, buffer: &mut [u8]) -> Result<usize> {
        match self {
            OpenFile::Reading { file, position, .. } => {
                let count = file.read_at(*position, buffer)?;
                *position += count as u64;
                Ok(count)
            }
            OpenFile::Piped { data, position } => {
                let available = &data[(*position).min(data.len())..];
                let count = available.len().min(buffer.len());
                buffer[..count].copy_from_slice(&available[..count]);
                *position += count;
                Ok(count)
            }
            OpenFile::Writing(_) => Err("the file was opened for writing only"),
            OpenFile::Editing { file, position, .. } => {
                let count = file.read_at(*position, buffer);
                *position += count as u64;
                Ok(count)
            }
            OpenFile::Nothing => Ok(0),
            OpenFile::Zero => {
                buffer.fill(0);
                Ok(buffer.len())
            }
            OpenFile::Random => {
                crate::random::secure(buffer);
                Ok(buffer.len())
            }
            OpenFile::Memory { memory, position } => {
                let count = memory.read_at(*position, buffer);
                *position += count as u64;
                Ok(count)
            }
            OpenFile::Folder { .. } => Err("that's a folder"),
            OpenFile::Screen | OpenFile::Caught(_) => Err("the screen can't be read"),
            OpenFile::Keyboard => Err("the keyboard is read with is_keyboard and read_key"),
            OpenFile::Closed => Err("that file isn't open"),
            OpenFile::PipeIn(_) | OpenFile::PipeOut(_) | OpenFile::Socket(_) | OpenFile::Epoll(_) | OpenFile::Counter(_) | OpenFile::Timer(_) | OpenFile::PtyMaster(_) | OpenFile::PtySlave(_) | OpenFile::SoundControl | OpenFile::SoundPcm(_) => {
                Err("a pipe is read and written by Linux's calls")
            }
        }
    }

    pub fn write(&mut self, data: &[u8]) -> Result<usize> {
        match self {
            OpenFile::Screen => {
                print!("{}", crate::syscall::LossyText(data));
                Ok(data.len())
            }
            OpenFile::Writing(file) => {
                file.write(data)?;
                Ok(data.len())
            }
            OpenFile::Editing { file, position, .. } => {
                let count = file.write_at(*position, data)?;
                *position += count as u64;
                Ok(count)
            }
            OpenFile::Reading { .. } => Err("the file was opened for reading only"),
            OpenFile::Nothing | OpenFile::Zero | OpenFile::Random => Ok(data.len()),
            OpenFile::Memory { memory, position } => {
                let count = memory.write_at(*position, data).map_err(|refused| match refused {
                    crate::linux::Refused::Sealed => "that memory is sealed against it",
                    _ => "out of memory",
                })?;
                *position += count as u64;
                Ok(count)
            }
            OpenFile::Folder { .. } => Err("that's a folder"),
            OpenFile::Caught(caught) => {
                let mut caught = caught.lock();
                if caught.len() + data.len() > MAX_CAUGHT {
                    return Err("the output is too big for a pipe");
                }
                caught.extend_from_slice(data);
                Ok(data.len())
            }
            OpenFile::Keyboard | OpenFile::Piped { .. } => Err("the keyboard can't be written to"),
            OpenFile::Closed => Err("that file isn't open"),
            OpenFile::PipeIn(_) | OpenFile::PipeOut(_) | OpenFile::Socket(_) | OpenFile::Epoll(_) | OpenFile::Counter(_) | OpenFile::Timer(_) | OpenFile::PtyMaster(_) | OpenFile::PtySlave(_) | OpenFile::SoundControl | OpenFile::SoundPcm(_) => {
                Err("a pipe is read and written by Linux's calls")
            }
        }
    }

    /// The file's size: on the disk, or written so far.
    pub fn size(&self) -> Result<u64> {
        match self {
            OpenFile::Reading { file, .. } => Ok(file.size()),
            OpenFile::Writing(file) => Ok(file.size()),
            OpenFile::Editing { file, .. } => Ok(file.size()),
            OpenFile::Piped { data, .. } => Ok(data.len() as u64),
            OpenFile::Memory { memory, .. } => Ok(memory.size()),
            _ => Err("only files have a size"),
        }
    }

    /// Where the next read starts (or, being written, its size so far).
    pub fn position(&self) -> Result<u64> {
        match self {
            OpenFile::Reading { position, .. } => Ok(*position),
            OpenFile::Writing(file) => Ok(file.size()),
            OpenFile::Editing { position, .. } => Ok(*position),
            OpenFile::Piped { position, .. } => Ok(*position as u64),
            OpenFile::Memory { position, .. } => Ok(*position),
            OpenFile::Nothing => Ok(0),
            _ => Err("only files can be moved around in"),
        }
    }

    /// Moves where the next read starts (a file opened for reading).
    pub fn seek(&mut self, to: u64) -> Result<()> {
        match self {
            OpenFile::Reading { position, .. } => {
                *position = to;
                Ok(())
            }
            OpenFile::Piped { data, position } => {
                *position = (to as usize).min(data.len());
                Ok(())
            }
            OpenFile::Memory { position, .. } | OpenFile::Editing { position, .. } => {
                *position = to;
                Ok(())
            }
            // (Anywhere but its end: it's changed where it's written.)
            OpenFile::Writing(file) if file.size() == to => Ok(()),
            OpenFile::Writing(_) => {
                self.make_editable()?;
                self.seek(to)
            }
            _ => Err("only files can be moved around in"),
        }
    }

    /// Closes the file: one being written becomes its new contents; one
    /// changed is written back.
    pub fn close(&mut self) -> Result<()> {
        match core::mem::replace(self, OpenFile::Closed) {
            OpenFile::Writing(file) => file.finish(),
            OpenFile::Editing { file, .. } => file.save(),
            _ => Ok(()),
        }
    }
}

/// A file open to read and change anywhere in, and the memory it's mapped
/// shared as, while it is (see linux/memfd.rs). As on Linux they're one:
/// what's written through either is what the other reads, and what the
/// memory held when it was let go of is what the file holds from then on.
/// (Wine's web cache writes its index through such memory, lets go of it
/// and maps it again, to see what it wrote.)
pub struct Edited {
    editor: Mutex<fs::FileEditor>,
    path: alloc::string::String,
}

impl Edited {
    /// Does `mapped` with its memory, if it's mapped shared; else `own`
    /// with what it holds itself.
    fn with<T>(&self, mapped: impl FnOnce(&crate::linux::SharedMemory) -> T, own: impl FnOnce(&mut fs::FileEditor) -> T) -> T {
        if let Some(memory) = crate::linux::file_memory(&self.path) {
            return mapped(&memory);
        }
        let mut editor = self.editor.lock();
        editor.take_back();
        own(&mut editor)
    }

    pub fn size(&self) -> u64 {
        self.with(|memory| memory.size(), |editor| editor.size())
    }

    /// Reads from `offset` into `buffer`: how much (0 at the end).
    pub fn read_at(&self, offset: u64, buffer: &mut [u8]) -> usize {
        // (Only one of the two runs.)
        let buffer = core::cell::RefCell::new(buffer);
        self.with(|memory| memory.read_at(offset, &mut buffer.borrow_mut()), |editor| editor.read_at(offset, &mut buffer.borrow_mut()))
    }

    /// Writes `data` at `offset` (past the end: zeros between).
    pub fn write_at(&self, offset: u64, data: &[u8]) -> Result<usize> {
        self.with(|memory| memory.write_at(offset, data).map_err(|_| "there isn't enough memory to change that file"), |editor| editor.write_at(offset, data))
    }

    /// Makes it `size` long: cut, or zeros added.
    pub fn set_size(&self, size: u64) -> Result<()> {
        self.with(|memory| memory.resize(size).map_err(|_| "there isn't enough memory to change that file"), |editor| editor.set_size(size))
    }

    /// Writes it back to the drive, if it was changed (and, mapped still,
    /// what its memory holds now).
    fn save(&self) -> Result<()> {
        let mapped = crate::linux::file_memory(&self.path).and_then(|memory| memory.contents());
        let mut editor = self.editor.lock();
        if let Some(data) = mapped {
            editor.set_contents(data);
        }
        editor.save()
    }
}

/// An open file, which descriptors (and processes, after a Linux program's
/// `fork`) may share (Linux's `dup`), with how it's used: Linux's file
/// status flags (O_NONBLOCK, O_APPEND), which belong to it, not to a
/// descriptor.
pub struct Cell(Mutex<OpenFile>, core::sync::atomic::AtomicU32);

impl core::ops::Deref for Cell {
    type Target = Mutex<OpenFile>;

    fn deref(&self) -> &Mutex<OpenFile> {
        &self.0
    }
}

impl Cell {
    /// Linux's status flags for it.
    pub fn status(&self) -> u32 {
        self.1.load(core::sync::atomic::Ordering::Relaxed)
    }

    pub fn set_status(&self, flags: u32) {
        self.1.store(flags, core::sync::atomic::Ordering::Relaxed);
    }
}

impl Drop for Cell {
    /// A file being written that's let go of (the last descriptor for it
    /// closed) becomes its new contents, as if closed.
    fn drop(&mut self) {
        let _ = self.0.get_mut().close();
    }
}

/// A process's open files, by descriptor: each with whether it's closed
/// when a Linux program runs another (`execve`; FD_CLOEXEC).
pub struct FileTable {
    files: Vec<Option<Shared>>,
    close_on_exec: Vec<bool>,
}

fn shared(file: OpenFile) -> Option<Shared> {
    Some(shared_with(file, 0))
}

/// `file`, to share, with Linux's status `flags`.
pub fn shared_with(file: OpenFile, flags: u32) -> Shared {
    Arc::new(Cell(Mutex::new(file), core::sync::atomic::AtomicU32::new(flags)))
}

impl FileTable {
    pub fn new() -> FileTable {
        FileTable::of(vec![shared(OpenFile::Keyboard), shared(OpenFile::Screen), shared(OpenFile::Screen)])
    }

    fn of(files: Vec<Option<Shared>>) -> FileTable {
        let close_on_exec = vec![false; files.len()];
        FileTable { files, close_on_exec }
    }

    /// No open files at all.
    pub fn empty() -> FileTable {
        FileTable::of(Vec::new())
    }

    /// For a program in a pipe: its input `piped` in (else the keyboard),
    /// and its output `caught` (else the screen). Errors (descriptor 2)
    /// still go to the screen.
    pub fn piped(piped: Option<Vec<u8>>, caught: Option<Arc<Mutex<Vec<u8>>>>) -> FileTable {
        let input = piped.map_or(OpenFile::Keyboard, |data| OpenFile::Piped { data, position: 0 });
        let output = caught.map_or(OpenFile::Screen, OpenFile::Caught);
        FileTable::of(vec![shared(input), shared(output), shared(OpenFile::Screen)])
    }

    /// The same files, shared, for a copy of a Linux program (`fork`).
    pub fn fork(&self) -> FileTable {
        FileTable { files: self.files.clone(), close_on_exec: self.close_on_exec.clone() }
    }

    /// Closes the descriptors marked to close when another program runs.
    pub fn close_on_exec(&mut self) {
        for (file, close) in self.files.iter_mut().zip(&mut self.close_on_exec) {
            if core::mem::take(close) {
                *file = None;
            }
        }
    }

    /// Whether `descriptor` closes when another program runs.
    pub fn closes_on_exec(&self, descriptor: u64) -> bool {
        self.close_on_exec.get(descriptor as usize).copied().unwrap_or(false)
    }

    pub fn set_close_on_exec(&mut self, descriptor: u64, close: bool) {
        if let Some(slot) = self.close_on_exec.get_mut(descriptor as usize) {
            *slot = close;
        }
    }

    /// Takes every file out (a Linux program ending lets go of them at
    /// once, so the other end of a pipe hears).
    pub fn take_all(&mut self) -> Vec<Shared> {
        self.close_on_exec.clear();
        core::mem::take(&mut self.files).into_iter().flatten().collect()
    }

    /// Whether descriptor 0 is text piped in, not the keyboard.
    pub fn input_is_piped(&mut self) -> bool {
        self.get(0).is_ok_and(|file| matches!(*file.lock(), OpenFile::Piped { .. }))
    }

    /// Adds an opened file and returns its descriptor.
    pub fn add(&mut self, file: OpenFile) -> Result<u64> {
        let file = shared(file).expect("a new file");
        self.add_shared(file, 0)
    }

    /// Whether another file can be opened.
    /// How many descriptors there's room for now (the highest, plus one).
    pub fn slots(&self) -> u64 {
        self.files.len() as u64
    }

    pub fn has_room(&self) -> bool {
        self.files.len() < MAX_OPEN || self.files.iter().any(Option::is_none)
    }

    pub fn get(&self, descriptor: u64) -> Result<Shared> {
        self.files.get(descriptor as usize).and_then(Option::clone).ok_or("that file isn't open")
    }

    /// Adds an open file another descriptor has too (Linux's `dup`), at the
    /// first free descriptor from `from` on.
    pub fn add_shared(&mut self, file: Shared, from: usize) -> Result<u64> {
        let descriptor = match self.files.iter().skip(from).position(Option::is_none) {
            Some(free) => free + from,
            None if self.files.len().max(from) < MAX_OPEN => {
                self.files.resize(self.files.len().max(from) + 1, None);
                self.files.len() - 1
            }
            None => return Err("too many open files"),
        };
        self.files[descriptor] = Some(file);
        self.close_on_exec.resize(self.files.len(), false);
        self.close_on_exec[descriptor] = false;
        Ok(descriptor as u64)
    }

    /// Puts an open file at `descriptor` (Linux's `dup2`), returning
    /// whatever was there before, for closing.
    pub fn put(&mut self, descriptor: u64, file: Shared) -> Result<Option<Shared>> {
        let at = descriptor as usize;
        if at >= MAX_OPEN {
            return Err("too many open files");
        }
        if self.files.len() <= at {
            self.files.resize(at + 1, None);
        }
        self.close_on_exec.resize(self.files.len(), false);
        self.close_on_exec[at] = false;
        Ok(self.files[at].replace(file))
    }

    /// Takes a file out of the table, for closing.
    pub fn take(&mut self, descriptor: u64) -> Result<Shared> {
        self.files.get_mut(descriptor as usize).and_then(Option::take).ok_or("that file isn't open")
    }

    /// Whether `descriptor` is the keyboard, whose reads wait for a key.
    pub fn is_keyboard(&self, descriptor: u64) -> bool {
        self.get(descriptor).is_ok_and(|file| matches!(*file.lock(), OpenFile::Keyboard))
    }
}

impl Drop for FileTable {
    /// Saves whatever a process left open when it ended (what another
    /// process shares stays open for it).
    fn drop(&mut self) {
        for file in self.files.iter().flatten() {
            if Arc::strong_count(file) == 1
                && let Err(problem) = file.lock().close()
            {
                crate::console::warn(format_args!("Couldn't save a file a program left open: {problem}"));
            }
        }
    }
}
