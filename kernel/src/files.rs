//! A process's open files, numbered by file descriptor. 0 is the keyboard,
//! 1 and 2 are the screen, and files on disk get the numbers after that.
//!
//! A file is read into memory when it's opened and written back when it's
//! closed (or its process ends). That's simple, and fine for the small files
//! programs use today.

use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec;
use alloc::vec::Vec;

use spin::Mutex;

use crate::fs;

pub type Result<T> = core::result::Result<T, &'static str>;

// Open modes; they must match user/src/lib.rs.
pub const READ: u64 = 0;
/// Create the file, or empty it if it exists.
pub const WRITE: u64 = 1;
/// Create the file if needed, and write at its end.
pub const APPEND: u64 = 2;

const MAX_OPEN: usize = 16;
const MAX_FILE_SIZE: usize = 64 * 1024 * 1024;
/// The most a program's output caught for a pipe may hold.
const MAX_CAUGHT: usize = 16 * 1024 * 1024;

enum OpenFile {
    Keyboard,
    Screen,
    Disk(DiskFile),
    /// What the terminal piped in (`a | b`), read from the start.
    Piped { data: Vec<u8>, position: usize },
    /// Output caught for a pipe or a file (`a | b`, `a > file`).
    Caught(Arc<Mutex<Vec<u8>>>),
}

struct DiskFile {
    path: String,
    contents: Vec<u8>,
    position: usize,
    writable: bool,
    changed: bool,
}

impl DiskFile {
    fn save(&mut self) -> Result<()> {
        if self.changed {
            fs::write(&self.path, &self.contents)?;
            self.changed = false;
        }
        Ok(())
    }
}

pub struct FileTable {
    files: Vec<Option<OpenFile>>,
}

impl FileTable {
    pub fn new() -> FileTable {
        FileTable { files: vec![Some(OpenFile::Keyboard), Some(OpenFile::Screen), Some(OpenFile::Screen)] }
    }

    /// For a program in a pipe: its input `piped` in (else the keyboard),
    /// and its output `caught` (else the screen). Errors (descriptor 2)
    /// still go to the screen.
    pub fn piped(piped: Option<Vec<u8>>, caught: Option<Arc<Mutex<Vec<u8>>>>) -> FileTable {
        let input = piped.map_or(OpenFile::Keyboard, |data| OpenFile::Piped { data, position: 0 });
        let output = caught.map_or(OpenFile::Screen, OpenFile::Caught);
        FileTable { files: vec![Some(input), Some(output), Some(OpenFile::Screen)] }
    }

    /// Whether descriptor 0 is text piped in, not the keyboard.
    pub fn input_is_piped(&mut self) -> bool {
        matches!(self.get(0), Ok(OpenFile::Piped { .. }))
    }

    /// Opens the file at the absolute `path` and returns its descriptor.
    pub fn open(&mut self, path: &str, mode: u64) -> Result<u64> {
        let (contents, position, writable) = match mode {
            READ => (fs::read(path)?, 0, false),
            WRITE => {
                // Create it now, so problems show up when opening.
                fs::write(path, &[])?;
                (Vec::new(), 0, true)
            }
            APPEND => {
                let contents = match fs::read(path) {
                    Ok(contents) => contents,
                    Err(_) => {
                        fs::write(path, &[])?;
                        Vec::new()
                    }
                };
                let end = contents.len();
                (contents, end, true)
            }
            _ => return Err("unknown open mode"),
        };
        let file = OpenFile::Disk(DiskFile { path: String::from(path), contents, position, writable, changed: false });
        let descriptor = match self.files.iter().position(Option::is_none) {
            Some(free) => free,
            None if self.files.len() < MAX_OPEN => {
                self.files.push(None);
                self.files.len() - 1
            }
            None => return Err("too many open files"),
        };
        self.files[descriptor] = Some(file);
        Ok(descriptor as u64)
    }

    fn get(&mut self, descriptor: u64) -> Result<&mut OpenFile> {
        self.files.get_mut(descriptor as usize).and_then(Option::as_mut).ok_or("that file isn't open")
    }

    /// Whether `descriptor` is the keyboard, whose reads wait for a key.
    pub fn is_keyboard(&mut self, descriptor: u64) -> bool {
        matches!(self.get(descriptor), Ok(OpenFile::Keyboard))
    }

    /// Reads from a file on disk into `buffer`; returns the number of bytes
    /// read, which is 0 at the end of the file.
    pub fn read(&mut self, descriptor: u64, buffer: &mut [u8]) -> Result<usize> {
        match self.get(descriptor)? {
            OpenFile::Disk(file) => {
                let available = &file.contents[file.position.min(file.contents.len())..];
                let count = available.len().min(buffer.len());
                buffer[..count].copy_from_slice(&available[..count]);
                file.position += count;
                Ok(count)
            }
            OpenFile::Piped { data, position } => {
                let available = &data[(*position).min(data.len())..];
                let count = available.len().min(buffer.len());
                buffer[..count].copy_from_slice(&available[..count]);
                *position += count;
                Ok(count)
            }
            OpenFile::Screen | OpenFile::Caught(_) => Err("the screen can't be read"),
            OpenFile::Keyboard => Err("the keyboard is read with is_keyboard and read_key"),
        }
    }

    pub fn write(&mut self, descriptor: u64, data: &[u8]) -> Result<usize> {
        match self.get(descriptor)? {
            OpenFile::Screen => {
                print!("{}", crate::syscall::LossyText(data));
                Ok(data.len())
            }
            OpenFile::Disk(file) if file.writable => {
                let end = file.position + data.len();
                if end > MAX_FILE_SIZE {
                    return Err("files over 64 MiB aren't supported yet");
                }
                if file.contents.len() < end {
                    // Grown a step at a time (at most 8 MiB more than
                    // asked, not doubled), and refused rather than
                    // panicking if memory runs out: a big download mustn't
                    // bring the kernel down.
                    if file.contents.capacity() < end {
                        let step = end.max(file.contents.len() + file.contents.len().min(8 << 20)).min(MAX_FILE_SIZE);
                        if file.contents.try_reserve_exact(step - file.contents.len()).is_err() {
                            return Err("there isn't enough memory for a file that big");
                        }
                    }
                    file.contents.resize(end, 0);
                }
                file.contents[file.position..end].copy_from_slice(data);
                file.position = end;
                file.changed = true;
                Ok(data.len())
            }
            OpenFile::Disk(_) => Err("the file was opened for reading only"),
            OpenFile::Caught(caught) => {
                let mut caught = caught.lock();
                if caught.len() + data.len() > MAX_CAUGHT {
                    return Err("the output is too big for a pipe");
                }
                caught.extend_from_slice(data);
                Ok(data.len())
            }
            OpenFile::Keyboard | OpenFile::Piped { .. } => Err("the keyboard can't be written to"),
        }
    }

    /// Closes a file, saving it to disk if it was changed.
    pub fn close(&mut self, descriptor: u64) -> Result<()> {
        self.get(descriptor)?;
        match self.files[descriptor as usize].take() {
            Some(OpenFile::Disk(mut file)) => file.save(),
            _ => Ok(()),
        }
    }
}

impl Drop for FileTable {
    /// Saves whatever a process left open when it ended.
    fn drop(&mut self) {
        for file in self.files.iter_mut().flatten() {
            if let OpenFile::Disk(file) = file
                && let Err(problem) = file.save()
            {
                console_warning(&file.path, problem);
            }
        }
    }
}

fn console_warning(path: &str, problem: &str) {
    crate::console::warn(format_args!("Couldn't save {path}: {problem}"));
}
