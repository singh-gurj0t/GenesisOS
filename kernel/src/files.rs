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

const MAX_OPEN: usize = 16;
/// The most a program's output caught for a pipe may hold.
const MAX_CAUGHT: usize = 16 * 1024 * 1024;

pub enum OpenFile {
    Keyboard,
    Screen,
    Reading { file: fs::FileReader, position: u64 },
    Writing(fs::FileWriter),
    /// What the terminal piped in (`a | b`), read from the start.
    Piped { data: Vec<u8>, position: usize },
    /// Output caught for a pipe or a file (`a | b`, `a > file`).
    Caught(Arc<Mutex<Vec<u8>>>),
    /// Closed by another of the program's threads while this one used it.
    Closed,
}

/// An open file, shared with whichever of its program's threads is using
/// it: the table is held only long enough to find it.
pub type Shared = Arc<Mutex<OpenFile>>;

impl OpenFile {
    /// Opens the file at the absolute `path`.
    pub fn open(path: &str, mode: u64) -> Result<OpenFile> {
        match mode {
            READ => Ok(OpenFile::Reading { file: fs::open_read(path)?, position: 0 }),
            WRITE | APPEND => Ok(OpenFile::Writing(fs::open_write(path, mode == APPEND)?)),
            _ => Err("unknown open mode"),
        }
    }

    /// Reads into `buffer`; returns the number of bytes read, which is 0 at
    /// the end of the file.
    pub fn read(&mut self, buffer: &mut [u8]) -> Result<usize> {
        match self {
            OpenFile::Reading { file, position } => {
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
            OpenFile::Screen | OpenFile::Caught(_) => Err("the screen can't be read"),
            OpenFile::Keyboard => Err("the keyboard is read with is_keyboard and read_key"),
            OpenFile::Closed => Err("that file isn't open"),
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
            OpenFile::Reading { .. } => Err("the file was opened for reading only"),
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
        }
    }

    /// The file's size: on the disk, or written so far.
    pub fn size(&self) -> Result<u64> {
        match self {
            OpenFile::Reading { file, .. } => Ok(file.size()),
            OpenFile::Writing(file) => Ok(file.size()),
            OpenFile::Piped { data, .. } => Ok(data.len() as u64),
            _ => Err("only files have a size"),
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
            OpenFile::Writing(_) => Err("a file being written can only be added to"),
            _ => Err("only files can be moved around in"),
        }
    }

    /// Closes the file: one being written becomes its new contents.
    pub fn close(&mut self) -> Result<()> {
        match core::mem::replace(self, OpenFile::Closed) {
            OpenFile::Writing(file) => file.finish(),
            _ => Ok(()),
        }
    }
}

pub struct FileTable {
    files: Vec<Option<Shared>>,
}

fn shared(file: OpenFile) -> Option<Shared> {
    Some(Arc::new(Mutex::new(file)))
}

impl FileTable {
    pub fn new() -> FileTable {
        FileTable { files: vec![shared(OpenFile::Keyboard), shared(OpenFile::Screen), shared(OpenFile::Screen)] }
    }

    /// For a program in a pipe: its input `piped` in (else the keyboard),
    /// and its output `caught` (else the screen). Errors (descriptor 2)
    /// still go to the screen.
    pub fn piped(piped: Option<Vec<u8>>, caught: Option<Arc<Mutex<Vec<u8>>>>) -> FileTable {
        let input = piped.map_or(OpenFile::Keyboard, |data| OpenFile::Piped { data, position: 0 });
        let output = caught.map_or(OpenFile::Screen, OpenFile::Caught);
        FileTable { files: vec![shared(input), shared(output), shared(OpenFile::Screen)] }
    }

    /// Whether descriptor 0 is text piped in, not the keyboard.
    pub fn input_is_piped(&mut self) -> bool {
        self.get(0).is_ok_and(|file| matches!(*file.lock(), OpenFile::Piped { .. }))
    }

    /// Adds an opened file and returns its descriptor.
    pub fn add(&mut self, file: OpenFile) -> Result<u64> {
        let descriptor = match self.files.iter().position(Option::is_none) {
            Some(free) => free,
            None if self.files.len() < MAX_OPEN => {
                self.files.push(None);
                self.files.len() - 1
            }
            None => return Err("too many open files"),
        };
        self.files[descriptor] = shared(file);
        Ok(descriptor as u64)
    }

    /// Whether another file can be opened.
    pub fn has_room(&self) -> bool {
        self.files.len() < MAX_OPEN || self.files.iter().any(Option::is_none)
    }

    pub fn get(&self, descriptor: u64) -> Result<Shared> {
        self.files.get(descriptor as usize).and_then(Option::clone).ok_or("that file isn't open")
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
    /// Saves whatever a process left open when it ended.
    fn drop(&mut self) {
        for file in self.files.iter().flatten() {
            if let Err(problem) = file.lock().close() {
                crate::console::warn(format_args!("Couldn't save a file a program left open: {problem}"));
            }
        }
    }
}
