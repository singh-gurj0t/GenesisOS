//! The library every Genesis OS program uses: system calls, printing,
//! files, command-line arguments, memory (programs can use `alloc`'s `Box`,
//! `Vec` and `String`), the clipboard, windows (in `gui`), the app toolkit
//! (in `ui`), threads (in `thread`) and locks (in `sync`), what the
//! processor can do (in `cpu`) and the entry point.
//!
//! A program looks like this:
//!
//! ```ignore
//! #![no_std]
//! #![no_main]
//!
//! genesis::entry!(main);
//!
//! fn main() {
//!     genesis::println!("Hello, {}!", genesis::args());
//! }
//! ```

#![no_std]

extern crate alloc;

use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;
use core::arch::asm;
use core::cell::UnsafeCell;
use core::fmt::{self, Write};
use core::panic::PanicInfo;
use core::sync::atomic::{AtomicUsize, Ordering::{Acquire, Release}};

/// System call numbers; they must match kernel/src/syscall.rs.
mod call {
    pub const EXIT: u64 = 0;
    pub const WRITE: u64 = 1;
    pub const READ_KEY: u64 = 2;
    pub const SLEEP: u64 = 3;
    pub const UPTIME_MS: u64 = 4;
    pub const YIELD: u64 = 5;
    pub const OPEN: u64 = 6;
    pub const READ: u64 = 7;
    pub const CLOSE: u64 = 8;
    pub const DELETE: u64 = 9;
    pub const MAKE_DIR: u64 = 10;
    pub const LIST: u64 = 11;
    pub const ARGS: u64 = 12;
    pub const LAST_ERROR: u64 = 13;
    pub const WINDOW_CREATE: u64 = 14;
    pub const WINDOW_PRESENT: u64 = 15;
    pub const WINDOW_EVENT: u64 = 16;
    pub const WINDOW_CLOSE: u64 = 17;
    pub const MEMORY_GROW: u64 = 18;
    pub const WINDOW_SET_TITLE: u64 = 19;
    pub const WINDOW_GUARD_CLOSE: u64 = 20;
    pub const CLIPBOARD_SET: u64 = 21;
    pub const CLIPBOARD_GET: u64 = 22;
    pub const SETTINGS_GET: u64 = 23;
    pub const SETTINGS_SET: u64 = 24;
    pub const SYSTEM_INFO: u64 = 25;
    pub const WINDOW_RESIZE: u64 = 26;
    pub const WINDOW_SET_RESIZABLE: u64 = 27;
    pub const ACCOUNT_INFO: u64 = 28;
    pub const ACCOUNT_PASSWORD: u64 = 29;
    pub const ACCOUNT_RENAME: u64 = 30;
    pub const AUDIO_WRITE: u64 = 31;
    pub const AUDIO_CHIME: u64 = 32;
    pub const NET_FETCH: u64 = 33;
    pub const VAULT_STATE: u64 = 34;
    pub const VAULT_ENABLE: u64 = 35;
    pub const CLOCK: u64 = 36;
    pub const THREAD_START: u64 = 37;
    pub const THREAD_EXIT: u64 = 38;
    pub const THREAD_JOIN: u64 = 39;
    pub const THREAD_DETACH: u64 = 40;
    pub const FUTEX_WAIT: u64 = 41;
    pub const FUTEX_WAKE: u64 = 42;
    pub const NET_STREAM_OPEN: u64 = 43;
    pub const NET_STREAM_HEAD: u64 = 44;
    pub const NET_STREAM_READ: u64 = 45;
    pub const NET_STREAM_CLOSE: u64 = 46;
    pub const AUDIO_PENDING: u64 = 48;
    pub const AUDIO_FLUSH: u64 = 49;
    pub const NET_STREAM_WRITE: u64 = 50;
    pub const INPUT_PIPED: u64 = 51;
    pub const WINDOW_TAKE_FILES: u64 = 52;
    pub const WINDOW_DROPPED: u64 = 53;
    pub const FILE_SIZE: u64 = 54;
    pub const FILE_SEEK: u64 = 55;
    pub const MEMORY_MAP: u64 = 56;
    pub const MEMORY_UNMAP: u64 = 57;
    pub const MEMORY_RESIZE: u64 = 58;
    pub const WINDOW_TRACK_KEYS: u64 = 59;
}

pub mod cpu;
pub mod gui;
mod heap;
mod mem;
pub mod sync;
pub mod thread;
pub mod ui;
pub mod world;
pub use gui::{Color, Event, Key, Window};

#[global_allocator]
static HEAP: heap::Allocator = heap::Allocator::new();

/// An ELF note named "Genesis" that marks a program as Genesis's own: the
/// kernel runs a program without it as a Linux program, with Linux's system
/// calls (see kernel/src/linux.rs).
#[repr(C, align(4))]
struct Note {
    name_size: u32,
    desc_size: u32,
    kind: u32,
    name: [u8; 8],
    desc: [u8; 4],
}

#[used]
#[unsafe(link_section = ".note.genesis")]
static GENESIS_NOTE: Note = Note { name_size: 8, desc_size: 4, kind: 1, name: *b"Genesis\0", desc: [1, 0, 0, 0] };

// Open modes; they must match kernel/src/files.rs.
const READ: u64 = 0;
const WRITE: u64 = 1;
const APPEND: u64 = 2;

const SCREEN: u64 = 1;
/// What a failed system call returns.
const FAILED: u64 = u64::MAX;

/// Asks the kernel to do something. The kernel may change RDI, RSI, RDX and
/// R8-R10; the `syscall` instruction itself uses RCX and R11.
unsafe fn syscall(number: u64, a1: u64, a2: u64, a3: u64, a4: u64) -> u64 {
    unsafe { syscall5(number, a1, a2, a3, a4, 0) }
}

/// A system call with a fifth argument, in R8.
unsafe fn syscall5(number: u64, a1: u64, a2: u64, a3: u64, a4: u64, a5: u64) -> u64 {
    let result;
    unsafe {
        asm!(
            "syscall",
            inlateout("rax") number => result,
            inlateout("rdi") a1 => _,
            inlateout("rsi") a2 => _,
            inlateout("rdx") a3 => _,
            inlateout("r10") a4 => _,
            inlateout("r8") a5 => _,
            lateout("r9") _,
            lateout("rcx") _,
            lateout("r11") _,
            options(nostack),
        )
    };
    result
}

/// Why something failed, in the kernel's words.
pub struct Error {
    text: [u8; 96],
    len: usize,
}

impl Error {
    fn new(message: &str) -> Error {
        let mut error = Error { text: [0; 96], len: message.len().min(96) };
        error.text[..error.len].copy_from_slice(&message.as_bytes()[..error.len]);
        error
    }

    /// Asks the kernel why the last system call failed.
    fn last() -> Error {
        let mut error = Error { text: [0; 96], len: 0 };
        let total = unsafe { syscall(call::LAST_ERROR, error.text.as_mut_ptr() as u64, 96, 0, 0) };
        error.len = (total as usize).min(96);
        error
    }

    pub fn message(&self) -> &str {
        core::str::from_utf8(&self.text[..self.len]).unwrap_or("unknown problem")
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str(self.message())
    }
}

impl fmt::Debug for Error {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str(self.message())
    }
}

pub type Result<T> = core::result::Result<T, Error>;

fn check(result: u64) -> Result<u64> {
    if result == FAILED { Err(Error::last()) } else { Ok(result) }
}

/// Ends the program, every thread of it.
pub fn exit(code: i64) -> ! {
    unsafe { syscall(call::EXIT, code as u64, 0, 0, 0) };
    unreachable!("the kernel returned from exit");
}

/// Prints text on the screen.
pub fn write(text: &str) {
    unsafe { syscall(call::WRITE, SCREEN, text.as_ptr() as u64, text.len() as u64, 0) };
}

/// Waits for a key press and returns its character.
/// Whether the terminal piped text into this program (`a | run b`): read
/// it with `read_input`.
pub fn input_is_piped() -> bool {
    unsafe { syscall(call::INPUT_PIPED, 0, 0, 0, 0) == 1 }
}

/// Reads what was piped in into `buffer`; 0 at its end (or if nothing
/// was piped).
pub fn read_input(buffer: &mut [u8]) -> usize {
    if !input_is_piped() {
        return 0;
    }
    let count = unsafe { syscall(call::READ, 0, buffer.as_mut_ptr() as u64, buffer.len() as u64, 0) };
    if (count as i64) < 0 { 0 } else { count as usize }
}

pub fn read_key() -> u8 {
    unsafe { syscall(call::READ_KEY, 0, 0, 0, 0) as u8 }
}

pub fn sleep(milliseconds: u64) {
    unsafe { syscall(call::SLEEP, milliseconds, 0, 0, 0) };
}

/// Seconds since 1970 by the PC's clock. It keeps local time on a PC that
/// also runs Windows, so it's off from UTC by the time zone: good for
/// telling how long ago something was, not for the time in another place.
pub fn clock() -> u64 {
    unsafe { syscall(call::CLOCK, 0, 0, 0, 0) }
}

/// Milliseconds since the computer started.
pub fn uptime_ms() -> u64 {
    unsafe { syscall(call::UPTIME_MS, 0, 0, 0, 0) }
}

/// The processor's cycle counter, for timing things finely: it counts
/// steadily (at a fixed rate, near the processor's base speed on modern
/// PCs), so cycles over milliseconds from `uptime_ms` across a while gives
/// its rate.
pub fn cycles() -> u64 {
    let (low, high): (u32, u32);
    unsafe { asm!("rdtsc", out("eax") low, out("edx") high, options(nomem, nostack)) };
    (high as u64) << 32 | low as u64
}

/// Lets other programs run.
pub fn yield_now() {
    unsafe { syscall(call::YIELD, 0, 0, 0, 0) };
}

const MAX_ARGS: usize = 256;

struct ArgsBuffer(UnsafeCell<[u8; MAX_ARGS]>);

// SAFETY: written once, under `ARGS_LOCK`, before `ARGS_LEN` says it's
// there; only read after that.
unsafe impl Sync for ArgsBuffer {}

static ARGS: ArgsBuffer = ArgsBuffer(UnsafeCell::new([0; MAX_ARGS]));
static ARGS_LEN: AtomicUsize = AtomicUsize::new(usize::MAX);
static ARGS_LOCK: sync::RawMutex = sync::RawMutex::new();

/// Everything typed after the program's name.
pub fn args() -> &'static str {
    if ARGS_LEN.load(Acquire) == usize::MAX {
        ARGS_LOCK.lock();
        if ARGS_LEN.load(Acquire) == usize::MAX {
            // SAFETY: nothing has borrowed it yet (see `ArgsBuffer`).
            let buffer = unsafe { &mut *ARGS.0.get() };
            let total = unsafe { syscall(call::ARGS, buffer.as_mut_ptr() as u64, MAX_ARGS as u64, 0, 0) };
            ARGS_LEN.store((total as usize).min(MAX_ARGS), Release);
        }
        ARGS_LOCK.unlock();
    }
    let buffer = unsafe { &*ARGS.0.get() };
    core::str::from_utf8(&buffer[..ARGS_LEN.load(Acquire)]).unwrap_or("")
}

/// A file on disk. Paths may be absolute ("/data/notes.txt") or relative
/// to the folder the program was started in. It's read from the disk as
/// it's read, so a file can be bigger than memory; one being written
/// becomes the file's contents when it's closed (or dropped), and until
/// then the file is as it was.
pub struct File {
    descriptor: u64,
}

impl File {
    /// Opens a file for reading.
    pub fn open(path: &str) -> Result<File> {
        File::open_with(path, READ)
    }

    /// Creates a file for writing, replacing what's in it if it exists.
    pub fn create(path: &str) -> Result<File> {
        File::open_with(path, WRITE)
    }

    /// Opens a file for writing at its end, creating it if needed.
    pub fn append(path: &str) -> Result<File> {
        File::open_with(path, APPEND)
    }

    fn open_with(path: &str, mode: u64) -> Result<File> {
        let descriptor = check(unsafe { syscall(call::OPEN, path.as_ptr() as u64, path.len() as u64, mode, 0) })?;
        Ok(File { descriptor })
    }

    /// Reads into `buffer` and returns how many bytes were read, which is 0
    /// at the end of the file.
    pub fn read(&mut self, buffer: &mut [u8]) -> Result<usize> {
        let call = unsafe { syscall(call::READ, self.descriptor, buffer.as_mut_ptr() as u64, buffer.len() as u64, 0) };
        Ok(check(call)? as usize)
    }

    /// The file's size: on the disk, or (being written) so far.
    pub fn size(&self) -> Result<u64> {
        check(unsafe { syscall(call::FILE_SIZE, self.descriptor, 0, 0, 0) })
    }

    /// Makes the next read start at byte `position` (a file opened for
    /// reading).
    pub fn seek(&mut self, position: u64) -> Result<()> {
        check(unsafe { syscall(call::FILE_SEEK, self.descriptor, position, 0, 0) }).map(|_| ())
    }

    /// Reads until `buffer` is full or the file ends; returns how many
    /// bytes it read.
    pub fn read_full(&mut self, buffer: &mut [u8]) -> Result<usize> {
        let mut done = 0;
        while done < buffer.len() {
            match self.read(&mut buffer[done..])? {
                0 => break,
                count => done += count,
            }
        }
        Ok(done)
    }

    pub fn write_bytes(&mut self, mut data: &[u8]) -> Result<()> {
        while !data.is_empty() {
            let call = unsafe { syscall(call::WRITE, self.descriptor, data.as_ptr() as u64, data.len() as u64, 0) };
            data = &data[check(call)? as usize..];
        }
        Ok(())
    }

    /// Closes the file and saves it, reporting any problem saving.
    pub fn close(self) -> Result<()> {
        let result = check(unsafe { syscall(call::CLOSE, self.descriptor, 0, 0, 0) });
        core::mem::forget(self);
        result.map(|_| ())
    }
}

/// Lets `write!` and `writeln!` write text into files.
impl Write for File {
    fn write_str(&mut self, text: &str) -> fmt::Result {
        self.write_bytes(text.as_bytes()).map_err(|_| fmt::Error)
    }
}

impl Drop for File {
    fn drop(&mut self) {
        unsafe { syscall(call::CLOSE, self.descriptor, 0, 0, 0) };
    }
}

/// Reads a whole file, into memory of just its size.
pub fn read_file(path: &str) -> Result<Vec<u8>> {
    let mut file = File::open(path)?;
    let size = usize::try_from(file.size()?).map_err(|_| Error::new("that file is too big"))?;
    let mut contents = Vec::new();
    contents.try_reserve_exact(size).map_err(|_| Error::new("there isn't enough memory for that file"))?;
    contents.resize(size, 0);
    let got = file.read_full(&mut contents)?;
    contents.truncate(got);
    Ok(contents)
}

/// Puts `text` on the clipboard, for this or another program to paste.
pub fn set_clipboard(text: &str) {
    unsafe { syscall(call::CLIPBOARD_SET, text.as_ptr() as u64, text.len() as u64, 0, 0) };
}

/// What's on the clipboard.
pub fn clipboard() -> String {
    let length = unsafe { syscall(call::CLIPBOARD_GET, 0, 0, 0, 0) };
    if length == FAILED || length == 0 {
        return String::new();
    }
    let mut buffer = vec![0u8; length as usize];
    let copied = unsafe { syscall(call::CLIPBOARD_GET, buffer.as_mut_ptr() as u64, length, 0, 0) };
    if copied != length {
        return String::new();
    }
    String::from_utf8_lossy(&buffer).into_owned()
}

/// Text the kernel hands out with a call that takes (buffer, capacity) and
/// returns the full length: asks for the length first, then the text.
fn fetch_text(number: u64) -> String {
    let mut length = unsafe { syscall(number, 0, 0, 0, 0) };
    // (If the text changes length in between, as a progress count can, it's
    // asked for again at its new length.)
    for _ in 0..4 {
        if length == FAILED || length == 0 {
            return String::new();
        }
        let mut buffer = vec![0u8; length as usize];
        let full = unsafe { syscall(number, buffer.as_mut_ptr() as u64, length, 0, 0) };
        if full == length {
            return String::from_utf8_lossy(&buffer).into_owned();
        }
        length = full;
    }
    String::new()
}

/// The user's settings, as "name=value" lines: `appearance` (dark, light),
/// `accent` (orange, blue, green, graphite), `wallpaper` (contours, dots,
/// plain), `pointer` (slow, normal, fast), `clock` (24, 12), `volume`
/// (0 to 100) and `sounds` (on, off: the startup chime).
pub fn settings() -> String {
    fetch_text(call::SETTINGS_GET)
}

/// Changes settings, given "name=value" lines; the desktop applies them at
/// once and saves them. Every window then gets `Event::SettingsChanged`.
pub fn change_settings(changes: &str) -> Result<()> {
    check(unsafe { syscall(call::SETTINGS_SET, changes.as_ptr() as u64, changes.len() as u64, 0, 0) }).map(|_| ())
}

/// Facts about the computer, as "name=value" lines: `version`, `cores`,
/// `memory` and `memory_used` (MiB), `screen` ("1920x1080") and `uptime`
/// (seconds).
pub fn system_info() -> String {
    fetch_text(call::SYSTEM_INFO)
}

/// The user's account, as "name=value" lines: `name`, and `password`
/// (yes or no). Empty if there's no account (no data disk).
pub fn account_info() -> String {
    fetch_text(call::ACCOUNT_INFO)
}

/// Changes the account's password; `current` must be right ("" for none).
pub fn change_password(current: &str, new: &str) -> Result<()> {
    let call = unsafe {
        syscall(call::ACCOUNT_PASSWORD, current.as_ptr() as u64, current.len() as u64, new.as_ptr() as u64, new.len() as u64)
    };
    check(call).map(|_| ())
}

/// Changes the account's name.
pub fn rename_account(name: &str) -> Result<()> {
    check(unsafe { syscall(call::ACCOUNT_RENAME, name.as_ptr() as u64, name.len() as u64, 0, 0) }).map(|_| ())
}

/// Whether the files on the data drive are encrypted, as "name=value"
/// lines: `state` (off, on, or working while the files already there are
/// being encrypted, with `done` and `total`).
pub fn files_encryption() -> String {
    fetch_text(call::VAULT_STATE)
}

/// Turns encryption of the files on; `password` is the account's.
pub fn encrypt_files(password: &str) -> Result<()> {
    check(unsafe { syscall(call::VAULT_ENABLE, password.as_ptr() as u64, password.len() as u64, 0, 0) }).map(|_| ())
}

/// Sound: 48,000 stereo samples a second, 16 bits each, left and right
/// interleaved.
pub mod audio {
    use super::{Result, call, check, syscall};

    pub const RATE: u32 = 48_000;

    /// Queues samples to play, waiting while half a second is already
    /// waiting. Fails if there's no sound card.
    pub fn play(samples: &[i16]) -> Result<()> {
        let call = unsafe { syscall(call::AUDIO_WRITE, samples.as_ptr() as u64, samples.len() as u64, 0, 0) };
        check(call).map(|_| ())
    }

    /// How many of the samples this thread queued haven't been heard yet
    /// (still queued, or in the sound card's buffer). What a player has
    /// queued minus this is what has played: its audio clock. Fails if
    /// there's no sound card.
    pub fn pending() -> Result<usize> {
        let call = unsafe { syscall(call::AUDIO_PENDING, 0, 0, 0, 0) };
        check(call).map(|n| n as usize)
    }

    /// Drops this thread's queued samples that the mixer hasn't taken yet
    /// (when seeking); the few milliseconds already in the card still
    /// play.
    pub fn flush() {
        unsafe { syscall(call::AUDIO_FLUSH, 0, 0, 0, 0) };
    }

    /// Genesis's chime (the startup sound), at the current volume.
    pub fn chime() {
        unsafe { syscall(call::AUDIO_CHIME, 0, 0, 0, 0) };
    }
}

/// The network.
pub mod net {
    use alloc::string::String;
    use alloc::vec;
    use alloc::vec::Vec;

    use super::{FAILED, Result, call, check, syscall};

    /// Sends a form's answer (`name=value&...`, already encoded) to `url`
    /// (a POST), and returns the whole response, as `fetch` does.
    pub fn post(url: &str, form: &str) -> Result<Vec<u8>> {
        fetch(&alloc::format!("{url}\n{form}"))
    }

    /// Asks for `url`, sending `form` (a POST) if there's one, and the
    /// site's cookies (a `Cookie` header's value) if there are some.
    pub fn request(url: &str, form: Option<&str>, cookies: Option<&str>) -> Result<Vec<u8>> {
        let mut text = alloc::string::String::from(url);
        if let Some(form) = form {
            text.push('\n');
            text.push_str(form);
        }
        if let Some(cookies) = cookies {
            text.push_str("\nCookie: ");
            text.push_str(cookies);
        }
        fetch(&text)
    }

    /// Sends a request of any kind: `method` ("PUT"), extra `headers`
    /// (not those Genesis writes itself: Host, Content-Length, Cookie...),
    /// a `body` of any text, and `cookies`. Returns the whole response, as
    /// `fetch` does.
    pub fn send(url: &str, method: &str, headers: &[(&str, &str)], body: Option<&str>, cookies: Option<&str>) -> Result<Vec<u8>> {
        fetch(&request_text(url, method, headers, body, cookies, false)?)
    }

    /// A request as the text the kernel takes: the address, then a line
    /// each for the method, the cookies and each header, then the body.
    /// (With `gzip`, the body is asked for compressed: the program unpacks
    /// it, as `Content-Encoding: gzip` in the answer says.)
    fn request_text(url: &str, method: &str, headers: &[(&str, &str)], body: Option<&str>, cookies: Option<&str>, gzip: bool) -> Result<String> {
        // Line breaks would start lines of their own.
        let broken = |text: &str| text.contains(['\n', '\r']);
        if broken(url) || broken(method) || headers.iter().any(|(name, value)| broken(name) || broken(value)) || cookies.is_some_and(broken) {
            return Err(super::Error::new("a request's address, method and headers can't have line breaks"));
        }
        let mut text = String::from(url);
        text.push_str("\nMethod: ");
        text.push_str(method);
        if let Some(cookies) = cookies {
            text.push_str("\nCookie: ");
            text.push_str(cookies);
        }
        for (name, value) in headers {
            text.push_str(&alloc::format!("\nHeader: {name}: {value}"));
        }
        if gzip {
            text.push_str("\nEncoding: gzip");
        }
        if let Some(body) = body {
            text.push_str(&alloc::format!("\nBody: {}\n{body}", body.len()));
        }
        Ok(text)
    }

    /// Downloads `url` (https:// or http://) and returns the whole
    /// response, headers first (unpacked, if the server compressed it).
    /// Waits until it's all here.
    pub fn fetch(url: &str) -> Result<Vec<u8>> {
        let mut buffer = vec![0u8; 1 << 20];
        loop {
            let call = unsafe { syscall(call::NET_FETCH, url.as_ptr() as u64, url.len() as u64, buffer.as_mut_ptr() as u64, buffer.len() as u64) };
            let length = check(call)? as usize;
            if length <= buffer.len() || call == FAILED {
                buffer.truncate(length);
                return Ok(buffer);
            }
            buffer = vec![0u8; length];
        }
    }

    /// What NET_STREAM_READ says when nothing came in the time allowed.
    const WAITING: u64 = u64::MAX - 1;

    /// An answer read as it arrives: its status and headers as soon as
    /// they're in, then its body a piece at a time. For big files (video):
    /// no more is downloaded than is read (the kernel holds up to 1 MiB
    /// ahead, and the server waits), and the connection stays open for the
    /// next request to the same server, so asking for one range of a file
    /// after another doesn't connect (or do TLS's handshake) again.
    ///
    /// ```ignore
    /// let mut stream = genesis::net::Stream::range("https://example.com/clip.webm", 0, Some(1 << 20))?;
    /// let total = stream.total_length();      // the whole file's size
    /// let mut piece = vec![0u8; 64 * 1024];
    /// loop {
    ///     let count = stream.read(&mut piece)?;
    ///     if count == 0 { break }             // all of the range is here
    ///     use_it(&piece[..count]);
    /// }
    /// ```
    ///
    /// Redirects aren't followed: a 3xx answer comes back as it is, with
    /// its `location` header. Closed when dropped.
    pub struct Stream {
        handle: u64,
        status: u16,
        /// The status line and header lines, each ending "\r\n".
        head: String,
    }

    impl Stream {
        /// Asks for `url` (http:// or https://), with extra `headers`.
        pub fn open(url: &str, headers: &[(&str, &str)]) -> Result<Stream> {
            Stream::request(url, "GET", headers, None, None)
        }

        /// Asks for bytes `start` to `end` (inclusive; `None`: to the end)
        /// of `url`. A server that can sends just those (status 206, with
        /// `total_length` the whole file's); one that can't sends it all
        /// (200).
        pub fn range(url: &str, start: u64, end: Option<u64>) -> Result<Stream> {
            let range = match end {
                Some(end) => alloc::format!("bytes={start}-{end}"),
                None => alloc::format!("bytes={start}-"),
            };
            Stream::open(url, &[("Range", &range)])
        }

        /// Sends a request of any kind, as `send` does, and waits for the
        /// answer's head.
        pub fn request(url: &str, method: &str, headers: &[(&str, &str)], body: Option<&str>, cookies: Option<&str>) -> Result<Stream> {
            Stream::request_with(url, method, headers, body, cookies, false)
        }

        /// The same, asking for the body compressed (gzip) if the server
        /// can: then the answer says `Content-Encoding: gzip`, and the
        /// program unpacks what it reads.
        pub fn request_compressed(url: &str, method: &str, headers: &[(&str, &str)], body: Option<&str>, cookies: Option<&str>) -> Result<Stream> {
            Stream::request_with(url, method, headers, body, cookies, true)
        }

        fn request_with(url: &str, method: &str, headers: &[(&str, &str)], body: Option<&str>, cookies: Option<&str>, gzip: bool) -> Result<Stream> {
            let text = request_text(url, method, headers, body, cookies, gzip)?;
            let handle = check(unsafe { syscall(call::NET_STREAM_OPEN, text.as_ptr() as u64, text.len() as u64, 0, 0) })?;
            Ok(Stream::with_head(handle))
        }

        /// Opens a WebSocket: asks `url` (http:// or https://, for ws://
        /// and wss://) to switch to one, with `headers` (the
        /// `Sec-WebSocket-*` ones and `Origin`; Genesis writes `Upgrade`
        /// and `Connection`) and `cookies`, and waits for the answer's
        /// head. If the server agrees (status 101), the stream is two-way:
        /// `read` gives the server's bytes as they come, and `write` sends
        /// the program's (the program does the WebSocket's framing).
        pub fn websocket(url: &str, headers: &[(&str, &str)], cookies: Option<&str>) -> Result<Stream> {
            let mut text = request_text(url, "GET", headers, None, cookies, false)?;
            text.push_str("\nUpgrade: websocket");
            let handle = check(unsafe { syscall(call::NET_STREAM_OPEN, text.as_ptr() as u64, text.len() as u64, 0, 0) })?;
            Ok(Stream::with_head(handle))
        }

        /// The stream for `handle`, with the answer's head read.
        fn with_head(handle: u64) -> Stream {
            let length = unsafe { syscall(call::NET_STREAM_HEAD, handle, 0, 0, 0) };
            let mut head = vec![0u8; if length == FAILED { 0 } else { length as usize }];
            unsafe { syscall(call::NET_STREAM_HEAD, handle, head.as_mut_ptr() as u64, head.len() as u64, 0) };
            let head = String::from_utf8_lossy(&head).into_owned();
            let status = head.split(' ').nth(1).and_then(|code| code.parse().ok()).unwrap_or(0);
            Stream { handle, status, head }
        }

        /// Sends bytes on a stream that switched to a WebSocket (at most 1
        /// MiB at a time).
        pub fn write(&mut self, data: &[u8]) -> Result<()> {
            check(unsafe { syscall(call::NET_STREAM_WRITE, self.handle, data.as_ptr() as u64, data.len() as u64, 0) }).map(|_| ())
        }

        /// The status code: 200, 206 for a range, 404...
        pub fn status(&self) -> u16 {
            self.status
        }

        /// The status line and header lines, each ending "\r\n".
        pub fn head(&self) -> &str {
            &self.head
        }

        /// The headers, as (name, value).
        pub fn headers(&self) -> impl Iterator<Item = (&str, &str)> {
            self.head.split("\r\n").skip(1).filter_map(|line| line.split_once(':')).map(|(name, value)| (name.trim(), value.trim()))
        }

        /// A header's value, by name in any case.
        pub fn header(&self, name: &str) -> Option<&str> {
            self.headers().find(|(n, _)| n.eq_ignore_ascii_case(name)).map(|(_, value)| value)
        }

        /// How long the body is, if the server said.
        pub fn length(&self) -> Option<u64> {
            self.header("content-length")?.parse().ok()
        }

        /// For a range: the whole file's size ("Content-Range: bytes
        /// 0-99/5000" says 5000), if the server said; otherwise the body's
        /// length.
        pub fn total_length(&self) -> Option<u64> {
            match self.header("content-range") {
                Some(range) => range.rsplit_once('/')?.1.trim().parse().ok(),
                None => self.length(),
            }
        }

        /// Reads body bytes into `buffer`, waiting until some arrive (or the
        /// server sends nothing for a minute, an error). 0 at the end.
        pub fn read(&mut self, buffer: &mut [u8]) -> Result<usize> {
            Ok(self.read_waiting(buffer, u64::MAX)?.unwrap_or(0))
        }

        /// The same, waiting at most `milliseconds` (0 just looks):
        /// `None` if nothing arrived in that time, so a player can go on
        /// drawing.
        pub fn read_timeout(&mut self, buffer: &mut [u8], milliseconds: u64) -> Result<Option<usize>> {
            self.read_waiting(buffer, milliseconds.min(u64::MAX - 1))
        }

        fn read_waiting(&mut self, buffer: &mut [u8], milliseconds: u64) -> Result<Option<usize>> {
            if buffer.is_empty() {
                return Ok(Some(0));
            }
            let call = unsafe { syscall(call::NET_STREAM_READ, self.handle, buffer.as_mut_ptr() as u64, buffer.len() as u64, milliseconds) };
            if call == WAITING {
                return Ok(None);
            }
            Ok(Some(check(call)? as usize))
        }

        /// Reads the rest of the body onto the end of `out`; returns how
        /// much it read.
        pub fn read_to_end(&mut self, out: &mut Vec<u8>) -> Result<usize> {
            let start = out.len();
            let mut piece = vec![0u8; 256 * 1024];
            loop {
                let count = self.read(&mut piece)?;
                if count == 0 {
                    return Ok(out.len() - start);
                }
                out.extend_from_slice(&piece[..count]);
            }
        }
    }

    impl Drop for Stream {
        /// Closes it; if its body was all read, the connection is kept for
        /// the next request to the same server.
        fn drop(&mut self) {
            unsafe { syscall(call::NET_STREAM_CLOSE, self.handle, 0, 0, 0) };
        }
    }
}

/// Deletes a file or an empty folder.
pub fn delete(path: &str) -> Result<()> {
    check(unsafe { syscall(call::DELETE, path.as_ptr() as u64, path.len() as u64, 0, 0) }).map(|_| ())
}

pub fn make_dir(path: &str) -> Result<()> {
    check(unsafe { syscall(call::MAKE_DIR, path.as_ptr() as u64, path.len() as u64, 0, 0) }).map(|_| ())
}

/// A file or folder in a listing.
pub struct DirEntry<'a> {
    pub name: &'a str,
    pub is_dir: bool,
    pub size: u64,
}

/// Lists the folder at `path`, using `buffer` to hold the names.
pub fn list<'a>(path: &str, buffer: &'a mut [u8]) -> Result<impl Iterator<Item = DirEntry<'a>> + use<'a>> {
    let (address, capacity) = (buffer.as_mut_ptr() as u64, buffer.len() as u64);
    let call = unsafe { syscall(call::LIST, path.as_ptr() as u64, path.len() as u64, address, capacity) };
    let needed = check(call)? as usize;
    if needed > buffer.len() {
        return Err(Error::new("the folder has too many entries for the buffer"));
    }
    let buffer: &'a [u8] = buffer;
    let text = core::str::from_utf8(&buffer[..needed]).unwrap_or("");
    // One line per entry: "D name" for a folder, "F size name" for a file.
    Ok(text.lines().filter_map(|line| match line.split_once(' ')? {
        ("D", name) => Some(DirEntry { name, is_dir: true, size: 0 }),
        ("F", rest) => {
            let (size, name) = rest.split_once(' ')?;
            Some(DirEntry { name, is_dir: false, size: size.parse().ok()? })
        }
        _ => None,
    }))
}

struct Screen;

impl Write for Screen {
    fn write_str(&mut self, text: &str) -> fmt::Result {
        write(text);
        Ok(())
    }
}

#[doc(hidden)]
pub fn _print(args: fmt::Arguments) {
    let _ = Screen.write_fmt(args);
}

#[macro_export]
macro_rules! print {
    ($($arg:tt)*) => ($crate::_print(format_args!($($arg)*)));
}

#[macro_export]
macro_rules! println {
    () => ($crate::print!("\n"));
    ($($arg:tt)*) => ($crate::print!("{}\n", format_args!($($arg)*)));
}

/// Makes `$main` the program's entry point. The program exits with code 0
/// when it returns.
#[macro_export]
macro_rules! entry {
    ($main:path) => {
        #[unsafe(no_mangle)]
        extern "C" fn _start() -> ! {
            $main();
            $crate::exit(0)
        }
    };
}

#[panic_handler]
fn panic(info: &PanicInfo) -> ! {
    println!("panic: {info}");
    exit(101)
}

// Programs are built for x86_64-unknown-linux-gnu (for its floating point),
// whose ready-made `alloc` was compiled to unwind on panic and so names
// these two. A panic here ends the program instead, so nothing unwinds and
// neither is ever called.
#[cfg(target_os = "linux")]
#[unsafe(no_mangle)]
extern "C" fn _Unwind_Resume() -> ! {
    exit(101)
}

#[cfg(target_os = "linux")]
#[unsafe(no_mangle)]
extern "C" fn rust_eh_personality() {}
