//! A process's open files, numbered by file descriptor. 0 is the keyboard,
//! 1 and 2 are the screen, and files on disk get the numbers after that.
//!
//! Files on disk are read and written a piece at a time (see `fs`): what's
//! read comes from the disk as it's asked for, and what's written goes to
//! the disk a megabyte or so at a time, so neither waits in memory. A file
//! being written becomes its new contents when it's closed (or its process
//! ends); until then, it's as it was.
//!
//! A file one program has open to write may be opened by others meanwhile,
//! and by itself again, as on Linux: from then on it's held in memory, once
//! for all of them (`Edited`), each reading what the others write, and
//! written back when the last that writes to it closes it.

use alloc::string::String;
use alloc::sync::{Arc, Weak};
use alloc::vec;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering::SeqCst};

use crate::fs::{self, watch};
use crate::sync::Mutex;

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
    /// A file opened to read.
    Reading { file: fs::FileReader, position: u64 },
    Writing(Stream),
    /// A file held in memory while it's open to read and change anywhere in
    /// (Linux's O_RDWR; see `fs::FileEditor`), or to read while another
    /// writes to it.
    Editing { file: Edit, position: u64 },
    /// What the terminal piped in (`a | b`), read from the start.
    Piped { data: Vec<u8>, position: usize },
    /// Output caught for a pipe or a file (`a | b`, `a > file`).
    Caught(Arc<Mutex<Vec<u8>>>),
    /// Closed by another of the program's threads while this one used it.
    Closed,
    /// A folder, opened to list it (a Linux program's `getdents64`): its
    /// path when it was opened, what follows it if it's moved (on a drive),
    /// and the entries not handed out yet.
    Folder { path: String, follows: Option<fs::Claim>, entries: Vec<fs::Listed>, next: usize },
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
    /// Files and folders watched for what's done to them (see
    /// linux/inotify.rs).
    Watcher(Arc<watch::Watcher>),
    /// A pseudo-terminal's master end, and its terminal (see linux/pty.rs).
    PtyMaster(crate::linux::PtyMaster),
    PtySlave(crate::linux::PtySlave),
    /// Linux's sound devices (see linux/sound.rs): the card's control
    /// device, and a stream to play.
    SoundControl,
    SoundPcm(Arc<crate::linux::SoundPcm>),
    /// The graphics chip's render node (see linux/drm.rs).
    RenderNode(Arc<crate::linux::RenderClient>),
}

/// An open file, shared with whichever of its program's threads is using
/// it: the table is held only long enough to find it.
pub type Shared = Arc<Cell>;

impl OpenFile {
    /// Opens the file at the absolute `path`, as Genesis's own programs do:
    /// to write to only if no one else has it open.
    pub fn open(path: &str, mode: u64) -> Result<OpenFile> {
        match mode {
            READ => OpenFile::open_to_read(path),
            WRITE | APPEND => Ok(OpenFile::Writing(Stream::new(fs::open_write(path, mode == APPEND)?)).opened()),
            _ => Err("unknown open mode"),
        }
    }

    /// Opens the file at `path` to read: if a program writes to it, what
    /// it's written so far is there, and what it writes from now on.
    fn open_to_read(path: &str) -> Result<OpenFile> {
        share_or(path, false, || {
            Ok(OpenFile::Reading { file: fs::open_read(path)?, position: 0 })
        })
        .map(OpenFile::opened)
    }

    /// (Told to who watches it.)
    fn opened(self) -> OpenFile {
        watch::done(self.claim(), watch::OPENED);
        self
    }

    /// Opens the file at the absolute `path`, which is there, to read and
    /// change anywhere in: with whoever else has it open.
    pub fn edit(path: &str) -> Result<OpenFile> {
        share_or(path, true, || Ok(OpenFile::editing(Edited::new(fs::open_edit(path, fs::Start::AsItIs)?), true))).map(OpenFile::opened)
    }

    /// Opens the file at `path`, which is there, to write from its start
    /// (what's in it goes) or, to `append`, on its end, with whoever else
    /// has it open. Written a piece at a time, if no one has.
    pub fn open_to_write(path: &str, append: bool) -> Result<OpenFile> {
        let start = if append { fs::Start::AsItIs } else { fs::Start::Emptied };
        let opened = share_or(path, true, || OpenFile::start_writing(path, start))?;
        match &opened {
            _ if append => {}
            OpenFile::Editing { file, .. } => file.set_size(0)?,
            _ => watch::done(opened.claim(), watch::CHANGED),
        }
        Ok(opened.opened())
    }

    /// Makes the file at `path`, and opens it to write from its start.
    /// `fs::THERE`, if there's one by now.
    pub fn make(path: &str) -> Result<OpenFile> {
        fs::patiently(&[path], || OpenFile::start_writing(path, fs::Start::New)).map(OpenFile::opened)
    }

    fn start_writing(path: &str, start: fs::Start) -> Result<OpenFile> {
        match fs::open_stream(path, start) {
            Ok(writer) => Ok(OpenFile::Writing(Stream::new(writer))),
            // (Open to read, say, or it or its folder is being copied.)
            Err(problem) if fs::says_in_use(problem) => Ok(OpenFile::editing(Edited::new(fs::open_edit(path, start)?), true)),
            Err(problem) => Err(problem),
        }
    }

    fn editing(file: Arc<Edited>, writes: bool) -> OpenFile {
        OpenFile::Editing { file: Edit::new(file, if writes { Hold::Writes } else { Hold::Reads }), position: 0 }
    }

    /// Notices what others have done with the file since: another opened it
    /// to change, or it has new contents on the drive.
    fn catch_up(&mut self) {
        match self {
            OpenFile::Writing(stream) if stream.0.made.load(SeqCst) => {
                if let Some((file, position)) = stream.take_made() {
                    *self = OpenFile::Editing { file, position };
                }
            }
            OpenFile::Reading { file, position } => {
                if file.superseded()
                    && let Some(writer) = file.claim().and_then(fs::writer_beside)
                {
                    if let Some(edited) = edited(writer) {
                        *self = OpenFile::Editing { file: Edit::new(edited, Hold::Reads), position: *position };
                        return;
                    }
                    // (Being opened still: next time.)
                    file.supersede();
                }
                // (A problem shows when it's read.)
                let _ = file.refresh();
            }
            _ => {}
        }
    }

    /// A file being written a piece at a time that's to be changed where
    /// it's been written already (a program going back to fill in what it
    /// left blank, as a database's maker does): what's written is made
    /// the file, which is opened to change (`edit`), where it ends.
    pub fn make_editable(&mut self) -> Result<()> {
        if let OpenFile::Writing(stream) = self {
            stream.0.make_edited()?;
            self.catch_up();
        }
        Ok(())
    }

    /// Where the file (one on a drive) or folder is now: it may have been
    /// moved since it was opened.
    pub fn place(&self) -> Option<String> {
        match (self, self.claim()) {
            (_, Some(claim)) => fs::claimed_path(claim),
            (OpenFile::Folder { path, .. }, None) => Some(path.clone()),
            _ => None,
        }
    }

    /// The number that tells the file (or folder) from others (see
    /// `fs::number`), wherever it's moved. None for what isn't on a drive.
    pub fn number(&self) -> Option<u64> {
        match (self, self.claim()) {
            (_, Some(claim)) => fs::claimed_number(claim),
            (OpenFile::Folder { path, .. }, None) => Some(fs::number(path)),
            _ => None,
        }
    }

    /// Whether it's a symbolic link's file: a link took the place of the
    /// file that was to be opened, just then.
    pub fn is_link(&self) -> bool {
        self.claim().is_some_and(fs::claimed_link)
    }

    /// The number of its claim (see `fs::claimed_path`), if it's a file or
    /// folder on a drive.
    pub fn claim(&self) -> Option<u64> {
        match self {
            OpenFile::Folder { follows, .. } => follows.as_ref().map(fs::Claim::id),
            OpenFile::Reading { file, .. } => file.claim(),
            OpenFile::Writing(stream) => Some(stream.0.claim),
            OpenFile::Editing { file, .. } => Some(file.claim),
            _ => None,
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
            OpenFile::PipeIn(_) | OpenFile::PipeOut(_) | OpenFile::Socket(_) | OpenFile::Epoll(_) | OpenFile::Counter(_) | OpenFile::Timer(_) | OpenFile::Watcher(_) | OpenFile::PtyMaster(_) | OpenFile::PtySlave(_) | OpenFile::SoundControl | OpenFile::SoundPcm(_) | OpenFile::RenderNode(_) => {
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
                file.write(data, false)?;
                Ok(data.len())
            }
            OpenFile::Editing { file, .. } if !file.writes() => Err("the file was opened for reading only"),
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
            OpenFile::PipeIn(_) | OpenFile::PipeOut(_) | OpenFile::Socket(_) | OpenFile::Epoll(_) | OpenFile::Counter(_) | OpenFile::Timer(_) | OpenFile::Watcher(_) | OpenFile::PtyMaster(_) | OpenFile::PtySlave(_) | OpenFile::SoundControl | OpenFile::SoundPcm(_) | OpenFile::RenderNode(_) => {
                Err("a pipe is read and written by Linux's calls")
            }
        }
    }

    /// Writes `data` on the file's end, wherever that is by now (others may
    /// add to it too).
    fn append(&mut self, data: &[u8]) -> Result<usize> {
        match self {
            OpenFile::Writing(file) => file.write(data, true)?,
            OpenFile::Editing { file, position } if file.writes() => *position = file.append(data)?,
            _ => return self.write(data),
        }
        Ok(data.len())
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
        let claim = self.claim();
        let what = match self {
            OpenFile::Writing(_) => watch::CLOSED_WRITTEN,
            OpenFile::Editing { file, .. } if file.writes() => watch::CLOSED_WRITTEN,
            OpenFile::Folder { .. } => watch::CLOSED | watch::FOLDER,
            _ => watch::CLOSED,
        };
        // (Told once its contents are there, unless it goes for good then.)
        let mut place = watch::place(claim);
        if claim.is_some_and(fs::claimed_goes)
            && let Some(place) = place.take()
        {
            place.tell(what);
        }
        let closed = match core::mem::replace(self, OpenFile::Closed) {
            OpenFile::Writing(mut file) => file.let_go(),
            OpenFile::Editing { mut file, .. } => file.let_go(),
            _ => Ok(()),
        };
        if let Some(place) = place {
            place.tell(what);
        }
        closed
    }
}

/// The files open to write, by their claims' numbers (see `fs::writer_of`),
/// for others who open them.
static LIVE: Mutex<Vec<(u64, Live)>> = Mutex::new(Vec::new());

#[derive(Clone)]
enum Live {
    Edited(Weak<Edited>),
    Stream(Weak<Streamed>),
}

impl Live {
    /// What's been written to it so far goes to its drive, for good. Says
    /// whether there was anything to save.
    fn save(&self) -> Result<bool> {
        match self {
            Live::Edited(file) => file.upgrade().map_or(Ok(false), |file| file.save()),
            Live::Stream(stream) => stream.upgrade().map_or(Ok(false), |stream| stream.save()),
        }
    }
}

fn note_live(claim: u64, live: Live) {
    let mut all = LIVE.lock();
    all.retain(|(id, live)| *id != claim && match live {
        Live::Edited(file) => file.strong_count() > 0,
        Live::Stream(file) => file.strong_count() > 0,
    });
    all.push((claim, live));
}

fn live(claim: u64) -> Option<Live> {
    LIVE.lock().iter().find(|(id, _)| *id == claim).map(|(_, live)| live.clone())
}

/// The file whose claim is `claim`, held in memory: made so, if it's being
/// written a piece at a time. None if it's not open so (yet, or any more).
fn edited(claim: u64) -> Option<Arc<Edited>> {
    shared_edit(claim).and_then(|shared| shared.ok())
}

/// The same, or why it can't be (it's too big, say).
fn shared_edit(claim: u64) -> Option<Result<Arc<Edited>>> {
    match live(claim)? {
        Live::Edited(file) => file.upgrade().map(Ok),
        Live::Stream(stream) => stream.upgrade()?.make_edited().transpose(),
    }
}

/// Opens the file at `path` with whoever has it open to write (to write to
/// it too, if `writes`), or, if no one does, with `open`. If it's just
/// being opened or changed by someone else, waits for that.
fn share_or(path: &str, writes: bool, open: impl Fn() -> Result<OpenFile>) -> Result<OpenFile> {
    fs::patiently(&[path], || match fs::writer_of(path).and_then(shared_edit) {
        Some(shared) => shared.map(|file| OpenFile::editing(file, writes)),
        None => open(),
    })
}

/// The first `most` bytes of the file at `path` (all of it, if it's
/// shorter), as whoever has it open sees it.
pub fn read_start(path: &str, most: u64) -> Result<Vec<u8>> {
    let mut file = OpenFile::open_to_read(path)?;
    let size = file.size()?.min(most) as usize;
    let mut data = Vec::new();
    data.try_reserve_exact(size).map_err(|_| "there isn't enough memory to open that file")?;
    data.resize(size, 0);
    let mut done = 0;
    while done < size {
        match file.read(&mut data[done..])? {
            0 => break,
            count => done += count,
        }
    }
    data.truncate(done);
    let _ = file.close();
    Ok(data)
}

/// The page cache's handle on the file at `path`, for a program's loader:
/// None if it can't be cached (someone has it open to write, say).
pub fn cached(path: &str) -> Result<Option<Arc<fs::cache::Mapped>>> {
    let mut opened = OpenFile::open_to_read(path)?;
    let mapped = match &opened {
        OpenFile::Reading { file, .. } => fs::cache::map(file),
        _ => None,
    };
    let _ = opened.close();
    Ok(mapped)
}

/// The same as `read_start`, through the page cache if it can be: for a
/// file about to be run, whose start is read there anyway.
pub fn read_start_cached(path: &str, most: u64) -> Result<Vec<u8>> {
    let Some(cached) = cached(path)? else { return read_start(path, most) };
    let mut data = vec![0; cached.size().min(most) as usize];
    let read = cached.read_at(0, &mut data)?;
    data.truncate(read);
    Ok(data)
}

/// Whether a program has the file at `path` open, or mapped, to write to it.
pub fn is_written(path: &str) -> bool {
    match fs::writer_of(path).and_then(live) {
        Some(Live::Edited(file)) => file.upgrade().is_some_and(|file| file.writers.load(SeqCst) + file.mappers.load(SeqCst) > 0),
        Some(Live::Stream(stream)) => stream.strong_count() > 0,
        None => false,
    }
}

/// The names of files are made, moved and taken away by one Linux program
/// at a time: what one finds at a name, or doesn't, is still so when it
/// acts on that. (Two may each move a file onto the other's, too.) Waited
/// for asleep.
static NAMING: AtomicBool = AtomicBool::new(false);

/// Whose turn it is, until dropped (see `names`).
pub struct Naming;

/// Waits for the turn to make, move or delete files.
pub fn names() -> Naming {
    while NAMING.swap(true, SeqCst) {
        crate::scheduler::sleep(1);
    }
    Naming
}

impl Drop for Naming {
    fn drop(&mut self) {
        NAMING.store(false, SeqCst);
    }
}

/// Deletes the file at `path`, as Linux's `unlink` does: its name is free
/// at once, and programs that have it open go on using it.
pub fn unlink(path: &str) -> Result<()> {
    in_turn(&[path], || hold(path, |held| fs::move_aside(path, held)))
}

/// Moves the file (or folder) at `from` to `to`, as Linux's `rename` does:
/// a file there is replaced (or, if not `replacing`, that's `fs::THERE`),
/// and programs that have either open, or a file in the folder, go on using
/// the one they opened.
pub fn rename(from: &str, to: &str, replacing: bool) -> Result<()> {
    const UNSAVED: &str = "what's written to that file has to be saved first";
    let mut saved = false;
    loop {
        let done = in_turn(&[from, to], || {
            // (Another name for the same one, in other letters, isn't a file
            // in the way.)
            if !fs::exists(to) || from.eq_ignore_ascii_case(to) {
                return hold_all(from, |held| fs::move_open(from, to, held));
            }
            match (replacing, saved) {
                (false, _) => Err(fs::THERE),
                (true, false) => Err(UNSAVED),
                (true, true) => hold(from, |source| hold(to, |target| fs::replace(from, to, [source, target]))),
            }
        });
        match done {
            // (Not in turn: it may take a while.)
            Err(UNSAVED) => {
                settle(from)?;
                saved = true;
            }
            // (Made just now, by a program of Genesis's own.)
            Err(fs::THERE) if replacing && !crate::scheduler::should_stop() => crate::scheduler::sleep(1),
            done => return done,
        }
    }
}

/// What's been written so far to the file at `path`, which someone may have
/// open to write still, goes to the drive: it's to replace another, and if
/// the power went before it's closed, neither one's contents would be there.
fn settle(path: &str) -> Result<()> {
    match fs::writer_of(path).and_then(live) {
        Some(live) => live.save().map(|_| ()),
        None => Ok(()),
    }
}

/// What's been written to every file that's open goes to its drive, and the
/// drives store what they still have in their caches, for good (Linux's
/// `sync`).
pub fn save_all() -> Result<()> {
    // (Saved with the list free: that may take a while.)
    let open: Vec<Live> = LIVE.lock().iter().map(|(_, live)| live.clone()).collect();
    let problem = open.iter().filter_map(|live| live.save().err()).last();
    match (problem, crate::storage::flush_all()) {
        (Some(problem), _) => Err(problem),
        (None, false) => Err("a disk couldn't store what was written to it"),
        (None, true) => Ok(()),
    }
}

/// Does `f`, which moves or deletes the files at `paths`, when it's its
/// turn: again, if someone is just using one of them. (Others have their
/// turns meanwhile.)
fn in_turn(paths: &[&str], f: impl Fn() -> Result<()>) -> Result<()> {
    loop {
        match fs::patiently(paths, || {
            let _naming = names();
            f()
        }) {
            Err(HELD) if !crate::scheduler::should_stop() => crate::scheduler::sleep(1),
            done => return done,
        }
    }
}

/// Someone's just reading or changing what a file holds in memory, or
/// saving it, which waits for whoever copies it.
const HELD: &str = "that file is being saved just now";

/// Does `f`, which moves the file at `path` (or deletes it), while whoever
/// has it open to write waits, if someone does (the number of their claim):
/// what they've written is saved where it was before, or where it is after.
fn hold(path: &str, f: impl FnOnce(Option<u64>) -> Result<()>) -> Result<()> {
    loop {
        let writer = fs::writer_of(path);
        match writer.and_then(live) {
            Some(Live::Edited(file)) if let Some(file) = file.upgrade() => {
                let _held = file.editor.try_lock().ok_or(HELD)?;
                return f(writer);
            }
            Some(Live::Stream(stream)) if let Some(stream) = stream.upgrade() => match &mut *stream.state.lock() {
                StreamState::Going(going) => {
                    let done = f(writer);
                    going.moved();
                    return done;
                }
                // (Held in memory since: as above, then.)
                StreamState::Made(..) => continue,
                // (Being closed: in use till it is.)
                StreamState::Failed(_) | StreamState::Gone => return f(None),
            },
            _ => return f(None),
        }
    }
}

/// `hold`, for moving a folder: while whoever has any file in it open to
/// write waits. (Or for a file: then it's just that.) None of them is waited
/// for with others held: if one's busy, it's all let go of, to try again.
fn hold_all(path: &str, f: impl FnOnce(&[u64]) -> Result<()>) -> Result<()> {
    enum Open {
        Edited(Arc<Edited>),
        Stream(Arc<Streamed>),
    }
    // (One that's being opened, or closed, is no one's yet, or any more: it
    // isn't held, so it's in use till that's done.)
    let open: Vec<(u64, Open)> = fs::writers_in(path)
        .into_iter()
        .filter_map(|claim| {
            let open = match live(claim)? {
                Live::Edited(file) => Open::Edited(file.upgrade()?),
                Live::Stream(stream) => Open::Stream(stream.upgrade()?),
            };
            Some((claim, open))
        })
        .collect();
    let (mut held, mut editors, mut streams) = (Vec::new(), Vec::new(), Vec::new());
    for (claim, open) in &open {
        match open {
            Open::Edited(file) => editors.push(file.editor.try_lock().ok_or(HELD)?),
            Open::Stream(stream) => {
                let state = stream.state.try_lock().ok_or(HELD)?;
                match &*state {
                    StreamState::Going(_) => streams.push(state),
                    // (Held in memory since: it's found so next time.)
                    StreamState::Made(..) => return Err(HELD),
                    StreamState::Failed(_) | StreamState::Gone => continue,
                }
            }
        }
        held.push(*claim);
    }
    let done = f(&held);
    for state in &mut streams {
        if let StreamState::Going(going) = &mut **state {
            going.moved();
        }
    }
    done
}

/// A file being written from its start or on its end, a piece at a time,
/// by the one program that has it open.
pub struct Streamed {
    /// The number of its claim (see `fs::claimed_path`).
    claim: u64,
    state: Mutex<StreamState>,
    /// Another opened it: it's `Made`, for its writer to take up.
    made: AtomicBool,
}

enum StreamState {
    Going(fs::FileWriter),
    /// Held in memory now, with others: its writer's part in it, and where
    /// its writer was.
    Made(Edit, u64),
    /// What was written couldn't be saved when another opened it, or it was
    /// moved: its writer is told why when it writes more, or closes it.
    Failed(&'static str),
    /// Its writer has taken that up, or closed it.
    Gone,
}

impl StreamState {
    /// After `problem`: its writer goes on with `writer`, if there is one.
    fn left(writer: Option<fs::FileWriter>, problem: &'static str) -> StreamState {
        writer.map_or(StreamState::Failed(problem), StreamState::Going)
    }
}

impl Streamed {
    /// What's written so far is made the file's contents, for good, and more
    /// may be written on its end. Says whether there was anything to save.
    fn save(&self) -> Result<bool> {
        let mut state = self.state.lock();
        match core::mem::replace(&mut *state, StreamState::Gone) {
            StreamState::Going(writer) => match writer.settle() {
                Ok((writer, saved)) => {
                    *state = StreamState::Going(writer);
                    return Ok(saved);
                }
                Err((writer, problem)) => {
                    *state = StreamState::left(writer, problem);
                    return Err(problem);
                }
            },
            other => *state = other,
        }
        match &*state {
            StreamState::Made(file, _) => file.save(),
            StreamState::Failed(problem) => Err(problem),
            _ => Ok(false),
        }
    }

    /// Makes it a file held in memory, for others to open too. None if its
    /// writer has closed it.
    fn make_edited(&self) -> Result<Option<Arc<Edited>>> {
        let mut state = self.state.lock();
        match core::mem::replace(&mut *state, StreamState::Gone) {
            StreamState::Going(writer) => match writer.into_editor() {
                Ok(editor) => {
                    let file = Edited::new(editor);
                    let position = file.size();
                    *state = StreamState::Made(Edit::new(file, Hold::Writes), position);
                    self.made.store(true, SeqCst);
                }
                Err((writer, problem)) => {
                    *state = StreamState::left(writer, problem);
                    return Err(problem);
                }
            },
            other => *state = other,
        }
        match &*state {
            StreamState::Made(edit, _) => Ok(Some(edit.file.clone())),
            StreamState::Failed(problem) => Err(problem),
            _ => Ok(None),
        }
    }
}

/// The writer's own hold on a file it's writing a piece at a time.
pub struct Stream(Arc<Streamed>);

impl Stream {
    fn new(writer: fs::FileWriter) -> Stream {
        let claim = writer.claim().unwrap_or(0);
        let stream = Arc::new(Streamed { claim, state: Mutex::new(StreamState::Going(writer)), made: AtomicBool::new(false) });
        note_live(claim, Live::Stream(Arc::downgrade(&stream)));
        Stream(stream)
    }

    /// Writes `data` where its writer is, or `at_end`: where the file ends
    /// by now.
    fn write(&mut self, data: &[u8], at_end: bool) -> Result<()> {
        match &mut *self.0.state.lock() {
            StreamState::Going(writer) => writer.write(data),
            // (Opened by another just now, who may have added to it.)
            StreamState::Made(file, position) if at_end => {
                *position = file.append(data)?;
                Ok(())
            }
            StreamState::Made(file, position) => {
                *position += file.write_at(*position, data)? as u64;
                Ok(())
            }
            StreamState::Failed(problem) => Err(problem),
            StreamState::Gone => Err("that file isn't open"),
        }
    }

    /// Its size so far.
    pub fn size(&self) -> u64 {
        match &*self.0.state.lock() {
            StreamState::Going(writer) => writer.size(),
            StreamState::Made(file, _) => file.size(),
            StreamState::Failed(_) | StreamState::Gone => 0,
        }
    }

    /// Its writer's part in the file held in memory it was made.
    fn take_made(&self) -> Option<(Edit, u64)> {
        let mut state = self.0.state.lock();
        match core::mem::replace(&mut *state, StreamState::Gone) {
            StreamState::Made(file, position) => Some((file, position)),
            other => {
                *state = other;
                None
            }
        }
    }

    /// Its writer is done: what's written is the file's contents, or it's
    /// told why not.
    fn let_go(&mut self) -> Result<()> {
        let state = core::mem::replace(&mut *self.0.state.lock(), StreamState::Gone);
        match state {
            StreamState::Going(writer) => writer.finish(),
            StreamState::Made(mut file, _) => file.let_go(),
            StreamState::Failed(problem) => Err(problem),
            StreamState::Gone => Ok(()),
        }
    }
}

/// A hold on a file held in memory: an opening's, or that of a program that
/// has it mapped.
pub struct Edit {
    file: Arc<Edited>,
    hold: Hold,
}

/// What for: to read it, to write to it too, or mapped, for programs to
/// write to its memory.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Hold {
    Reads,
    Writes,
    Maps,
}

impl core::ops::Deref for Edit {
    type Target = Edited;

    fn deref(&self) -> &Edited {
        &self.file
    }
}

impl Edit {
    fn new(file: Arc<Edited>, hold: Hold) -> Edit {
        match hold {
            Hold::Reads => 0,
            Hold::Writes => file.writers.fetch_add(1, SeqCst),
            Hold::Maps => file.mappers.fetch_add(1, SeqCst),
        };
        Edit { file, hold }
    }

    /// The hold of a program that maps it through this one: `shared`, to
    /// write to it, if that may be through this one.
    pub fn mapped(&self, shared: bool) -> Edit {
        Edit::new(self.file.clone(), if shared && self.writes() { Hold::Maps } else { Hold::Reads })
    }

    /// Whether it may be written to through this.
    pub fn writes(&self) -> bool {
        self.hold == Hold::Writes
    }

    /// Lets go of it: the last who has it open to write to it saves it, and
    /// the last who has it mapped so, if no one has it open so by then.
    fn let_go(&mut self) -> Result<()> {
        let last = match core::mem::replace(&mut self.hold, Hold::Reads) {
            Hold::Reads => false,
            Hold::Writes => self.file.writers.fetch_sub(1, SeqCst) == 1,
            Hold::Maps => self.file.mappers.fetch_sub(1, SeqCst) == 1 && self.file.writers.load(SeqCst) == 0,
        };
        if last { self.file.save().map(|_| ()) } else { Ok(()) }
    }
}

impl Drop for Edit {
    fn drop(&mut self) {
        warn_unsaved(self.let_go());
    }
}

/// There's no one to tell why a file couldn't be saved: a program let go of
/// its memory, or ended, with the file open.
fn warn_unsaved(saved: Result<()>) {
    if let Err(problem) = saved {
        crate::console::warn(format_args!("Couldn't save a file a program left open: {problem}"));
    }
}

/// A file open to read and change anywhere in. Everyone who has the file
/// open shares it, while someone writes to it.
///
/// Mapped shared (MAP_SHARED), memory every program that maps it shares
/// holds what's in it from then on (see linux/memfd.rs): as on Linux, what's
/// written to the file or to that memory is what both read. (Wine's web
/// cache writes its index through such memory, lets go of it and maps it
/// again, to see what it wrote.) And as on Linux it stays open while it's
/// mapped, whether or not its descriptor is closed (see `Edit::mapped`): who
/// opens it then shares it, and what was written to the memory is saved
/// where the file is by then.
pub struct Edited {
    /// The number of its claim: where it is (see `fs::claimed_path`), say.
    claim: u64,
    editor: Mutex<fs::FileEditor>,
    /// The memory it's mapped as, once it has been.
    memory: spin::Once<Arc<crate::linux::SharedMemory>>,
    /// How many have it open to write to, and how many mapped so.
    writers: AtomicUsize,
    mappers: AtomicUsize,
    /// Held while something's added to its end.
    appending: Mutex<()>,
}

impl Drop for Edited {
    /// The last has closed it: what couldn't be saved is tried again.
    fn drop(&mut self) {
        if !fs::claimed_goes(self.claim) {
            warn_unsaved(self.editor.get_mut().save().map(|_| ()));
        }
    }
}

impl Edited {
    fn new(editor: fs::FileEditor) -> Arc<Edited> {
        let claim = editor.claim();
        let file = Arc::new(Edited { claim, editor: Mutex::new(editor), memory: spin::Once::new(), writers: AtomicUsize::new(0), mappers: AtomicUsize::new(0), appending: Mutex::new(()) });
        note_live(claim, Live::Edited(Arc::downgrade(&file)));
        file
    }

    /// The memory it's mapped as, if it has been.
    pub fn memory(&self) -> Option<Arc<crate::linux::SharedMemory>> {
        self.memory.get().cloned()
    }

    /// Does `mapped` with its memory, if it has been mapped; else `own`
    /// with what it holds itself.
    fn with<T>(&self, mapped: impl FnOnce(&crate::linux::SharedMemory) -> T, own: impl FnOnce(&mut fs::FileEditor) -> T) -> T {
        if let Some(memory) = self.memory.get() {
            return mapped(memory);
        }
        let mut editor = self.editor.lock();
        // (Mapped while this waited for it.)
        match self.memory.get() {
            Some(memory) => mapped(memory),
            None => own(&mut editor),
        }
    }

    /// Its memory, to map, made if it hasn't been yet: from then on that's
    /// what holds it.
    pub fn map(&self) -> core::result::Result<Arc<crate::linux::SharedMemory>, crate::linux::Refused> {
        let mut editor = self.editor.lock();
        if let Some(memory) = self.memory() {
            return Ok(memory);
        }
        let memory = crate::linux::SharedMemory::new(false);
        memory.write_at(0, editor.contents())?;
        editor.handed_over();
        Ok(self.memory.call_once(|| memory).clone())
    }

    pub fn size(&self) -> u64 {
        self.with(|memory| memory.size(), |editor| editor.size())
    }

    /// Reads from `offset` into `buffer`: how much (0 at the end).
    pub fn read_at(&self, offset: u64, buffer: &mut [u8]) -> usize {
        // (Only one of the two runs.)
        let buffer = core::cell::RefCell::new(buffer);
        let count = self.with(|memory| memory.read_at(offset, &mut buffer.borrow_mut()), |editor| editor.read_at(offset, &mut buffer.borrow_mut()));
        if count > 0 {
            watch::done(Some(self.claim), watch::READ);
        }
        count
    }

    /// Writes `data` at `offset` (past the end: zeros between).
    pub fn write_at(&self, offset: u64, data: &[u8]) -> Result<usize> {
        let count = self.with(|memory| memory.write_at(offset, data).map_err(|_| "there isn't enough memory to change that file"), |editor| editor.write_at(offset, data))?;
        if count > 0 {
            watch::done(Some(self.claim), watch::CHANGED);
        }
        Ok(count)
    }

    /// Writes `data` on its end, wherever that is now (O_APPEND: two
    /// programs adding to one log don't write over each other). Returns
    /// where it ends then.
    pub fn append(&self, data: &[u8]) -> Result<u64> {
        let _one = self.appending.lock();
        let end = self.size();
        Ok(end + self.write_at(end, data)? as u64)
    }

    /// Makes it `size` long: cut, or zeros added.
    pub fn set_size(&self, size: u64) -> Result<()> {
        self.with(|memory| memory.resize(size).map_err(|_| "there isn't enough memory to change that file"), |editor| editor.set_size(size))?;
        watch::done(Some(self.claim), watch::CHANGED);
        Ok(())
    }

    /// Writes it to the drive, if it was changed (and isn't deleted, with
    /// no one else to read it), where it's stored for good then. Says
    /// whether it did.
    fn save(&self) -> Result<bool> {
        let mut editor = self.editor.lock();
        if fs::claimed_goes(self.claim) {
            return Ok(false);
        }
        match self.memory.get() {
            Some(memory) => editor.save_from(memory.size(), |offset, buffer| memory.read_at(offset, buffer)),
            None => editor.save(),
        }
    }

    /// Makes sure what's been written to it, or to its memory, is on its
    /// drive for good (Linux's `msync`).
    pub fn save_for_good(&self) -> Result<()> {
        match (self.save()?, fs::claimed_path(self.claim)) {
            (false, Some(path)) => fs::flush(&path),
            _ => Ok(()),
        }
    }
}

/// An open file, which descriptors (and processes, after a Linux program's
/// `fork`) may share (Linux's `dup`), with how it's used: Linux's file
/// status flags (O_NONBLOCK, O_APPEND), which belong to it, not to a
/// descriptor.
pub struct Cell(Mutex<OpenFile>, AtomicU32);

/// What `Cell::save` says of a pipe, say.
pub const NOT_KEPT: &str = "only files and folders are kept on a drive";

/// The status flag of a file opened to add to: each write goes on its end
/// (Linux's O_APPEND).
pub const ADDS: u32 = 0o2000;

impl Cell {
    /// The open file, for one thread at a time, as it is now (see
    /// `OpenFile::catch_up`).
    pub fn lock(&self) -> crate::sync::MutexGuard<'_, OpenFile> {
        let mut file = self.0.lock();
        file.catch_up();
        file
    }

    /// Writes `data` where the file is, or on its end if it was opened to
    /// add to: how much it took.
    pub fn write(&self, data: &[u8]) -> Result<usize> {
        let mut file = self.lock();
        if self.status() & ADDS != 0 { file.append(data) } else { file.write(data) }
    }

    /// Makes sure what's been written to the file so far, through this or by
    /// anyone else, is on its drive for good (Linux's `fsync`): a folder's
    /// names too. `NOT_KEPT`, if it's not something a drive keeps.
    pub fn save(&self) -> Result<()> {
        // (Saved with this free: others may go on reading it.)
        let (live, place) = {
            let file = self.lock();
            let live = match &*file {
                OpenFile::Writing(stream) => Some(Live::Stream(Arc::downgrade(&stream.0))),
                OpenFile::Editing { file, .. } => Some(Live::Edited(Arc::downgrade(&file.file))),
                OpenFile::Reading { .. } | OpenFile::Folder { .. } => None,
                OpenFile::Memory { .. } => return Ok(()),
                _ => return Err(NOT_KEPT),
            };
            (live, file.place())
        };
        let saved = live.map_or(Ok(false), |live| live.save())?;
        match place {
            Some(path) if !saved => fs::flush(&path),
            _ => Ok(()),
        }
    }

    /// Linux's status flags for it.
    pub fn status(&self) -> u32 {
        self.1.load(SeqCst)
    }

    pub fn set_status(&self, flags: u32) {
        self.1.store(flags, SeqCst);
    }
}

impl Drop for Cell {
    /// A file being written that's let go of (the last descriptor for it
    /// closed) becomes its new contents, as if closed; and what it had
    /// locked is free.
    fn drop(&mut self) {
        crate::linux::unlock_opening(self);
        warn_unsaved(self.0.get_mut().close());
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
    Arc::new(Cell(Mutex::new(file), AtomicU32::new(flags)))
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

    /// Takes out the descriptors marked to close when another program runs,
    /// for closing.
    pub fn close_on_exec(&mut self) -> Vec<Shared> {
        let mut closed = Vec::new();
        for (file, close) in self.files.iter_mut().zip(&mut self.close_on_exec) {
            if core::mem::take(close) {
                closed.extend(file.take());
            }
        }
        closed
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
