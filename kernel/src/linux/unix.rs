//! Sockets for programs on this computer to talk to each other (AF_UNIX):
//! a display server and its windows, a log and those writing to it, a
//! program and its helpers. A server names one by a file (`bind` to
//! "/run/app.sock" makes a file there, which `ls` shows as a socket) or by
//! an abstract name (no file); others connect to that name. Or a program
//! makes a connected pair (`socketpair`) and hands one end to a child.
//!
//! Three kinds: streams of bytes (as TCP), datagrams (each message whole,
//! sent to a name, as UDP), and sequenced packets (connected, each message
//! whole). With any, a message may carry open files (SCM_RIGHTS): the
//! receiver gets descriptors for the same open files, as a display server
//! hands a window its shared memory.
//!
//! What's sent waits in the receiving socket's queue (a `Channel`), held
//! in the kernel, up to 256 KiB, until it's read: a sender waits for room.

use alloc::collections::{BTreeMap, VecDeque};
use alloc::sync::{Arc, Weak};
use alloc::vec;
use alloc::vec::Vec;

use crate::sync::Mutex;
use super::signals::{self, SIGPIPE};
use super::{EACCES, EAGAIN, EINTR, EINVAL, EPIPE, ERESTART, Errno, errno, paths, processes};
use crate::files::Shared;
use crate::process::Process;
use crate::scheduler::{self, ThreadId};
use crate::{fs, random};

const EMSGSIZE: Errno = 90;
const EPROTOTYPE: Errno = 91;
const EOPNOTSUPP: Errno = 95;
const EADDRINUSE: Errno = 98;
const EISCONN: Errno = 106;
const ENOTCONN: Errno = 107;
const ECONNREFUSED: Errno = 111;

/// How much one direction holds before a sender waits (about Linux's
/// buffer), and how many messages.
const ROOM: usize = 256 * 1024;
const MAX_MESSAGES: usize = 512;
/// The most open files one message passes (Linux's SCM_MAX_FD).
pub const MAX_FILES: usize = 253;
/// The longest name (`sun_path`).
const MAX_NAME: usize = 108;

/// A socket's kind.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// Bytes, in order (SOCK_STREAM).
    Stream,
    /// Messages, each whole, to a name (SOCK_DGRAM).
    Datagram,
    /// Messages, each whole, over a connection (SOCK_SEQPACKET).
    Packets,
}

impl Kind {
    /// The kind a program asked for (`socket`'s type, its flags aside).
    pub fn of(kind: u64) -> Option<Kind> {
        match kind & 0xF {
            1 => Some(Kind::Stream),
            2 => Some(Kind::Datagram),
            5 => Some(Kind::Packets),
            _ => None,
        }
    }

    /// Linux's number for it (SO_TYPE).
    pub fn number(self) -> u32 {
        match self {
            Kind::Stream => 1,
            Kind::Datagram => 2,
            Kind::Packets => 5,
        }
    }
}

/// One message on its way: its bytes (`read` of them read, for a stream),
/// the files it passes, and the name of the socket it's from (empty: none).
struct Message {
    data: Vec<u8>,
    read: usize,
    files: Vec<Shared>,
    from: Vec<u8>,
}

/// What's been sent one way and not read yet.
pub struct Channel {
    inner: Mutex<Queue>,
}

struct Queue {
    messages: VecDeque<Message>,
    /// Bytes not read yet, in all of them.
    bytes: usize,
    /// Whether its receiving end is open (else sending fails), and, on a
    /// connection, its sending end (else a reader has reached the end).
    receiving: bool,
    sending: bool,
    /// Threads waiting for it to change.
    waiting: Vec<ThreadId>,
}

impl Queue {
    fn wait(&mut self) {
        let me = scheduler::current();
        if !self.waiting.contains(&me) {
            self.waiting.push(me);
        }
    }
}

fn wake(waiting: Vec<ThreadId>) {
    for thread in waiting {
        scheduler::wake(thread);
    }
}

/// What a receive gave: how many bytes went into the buffer, how long the
/// message was (a datagram's, cut short if the buffer was smaller), the
/// files it passed, and who sent it (a name; empty: none).
#[derive(Default)]
pub struct Received {
    pub count: usize,
    pub whole: usize,
    pub files: Vec<Shared>,
    pub from: Vec<u8>,
}

impl Channel {
    fn new() -> Arc<Channel> {
        Arc::new(Channel { inner: Mutex::new(Queue { messages: VecDeque::new(), bytes: 0, receiving: true, sending: true, waiting: Vec::new() }) })
    }

    /// One end closes: the receiving end lets go of what's waiting (and
    /// the files in it); the sending end, and the reader hears the end.
    fn close(&self, receiving_end: bool) {
        let mut queue = self.inner.lock();
        let mut gone = VecDeque::new();
        if receiving_end {
            queue.receiving = false;
            gone = core::mem::take(&mut queue.messages);
            queue.bytes = 0;
        } else {
            queue.sending = false;
        }
        let waiting = core::mem::take(&mut queue.waiting);
        drop(queue);
        // (Let go of outside the lock: a file passed may be a socket whose
        // own closing comes back here.)
        drop(gone);
        wake(waiting);
    }

    fn watch(&self) {
        self.inner.lock().wait();
    }

    /// Sends `data` with `files` (all of it, for a stream, waiting for room
    /// as it's read; a message whole, for the others). EPIPE for a
    /// connection nobody reads any more, ECONNREFUSED for a datagram.
    fn send(&self, kind: Kind, data: &[u8], mut files: Vec<Shared>, from: &[u8], nonblocking: bool, slot: usize) -> Result<usize, Errno> {
        if kind == Kind::Stream && data.is_empty() {
            return Ok(0);
        }
        if kind != Kind::Stream && data.len() > ROOM {
            return Err(EMSGSIZE);
        }
        let mut done = 0;
        loop {
            {
                let mut queue = self.inner.lock();
                if !queue.receiving {
                    return if done > 0 {
                        Ok(done)
                    } else {
                        Err(if kind == Kind::Datagram { ECONNREFUSED } else { EPIPE })
                    };
                }
                let room = ROOM.saturating_sub(queue.bytes);
                let fits = match kind {
                    Kind::Stream => room > 0,
                    _ => room >= data.len(),
                } && queue.messages.len() < MAX_MESSAGES;
                if fits {
                    let count = if kind == Kind::Stream { room.min(data.len() - done) } else { data.len() };
                    let piece = &data[done..done + count];
                    // A stream's bytes join the last message's, unless
                    // either passes files (they arrive with their own).
                    match queue.messages.back_mut() {
                        Some(last) if kind == Kind::Stream && files.is_empty() && last.files.is_empty() => last.data.extend_from_slice(piece),
                        _ => queue.messages.push_back(Message { data: piece.to_vec(), read: 0, files: core::mem::take(&mut files), from: from.to_vec() }),
                    }
                    queue.bytes += count;
                    done += count;
                    let waiting = core::mem::take(&mut queue.waiting);
                    drop(queue);
                    wake(waiting);
                    if done == data.len() {
                        return Ok(done);
                    }
                    continue;
                }
                if nonblocking {
                    return if done > 0 { Ok(done) } else { Err(EAGAIN) };
                }
                // Waiting, said under the lock: a reader from now on wakes it.
                queue.wait();
            }
            if signals::interrupted(slot) {
                return if done > 0 { Ok(done) } else { Err(ERESTART) };
            }
            if scheduler::should_stop() {
                return Ok(done);
            }
            scheduler::block_for(None);
        }
    }

    /// Receives into `buffer`: for a stream, what's there (up to the end of
    /// a message passing files, which come with it); for the others, the
    /// next message (what doesn't fit is lost). Waits for something, unless
    /// it doesn't wait; nothing at the end (the sending end closed). With
    /// `peek`, it stays to be read again (and its files aren't taken).
    fn receive(&self, kind: Kind, buffer: &mut [u8], peek: bool, nonblocking: bool, slot: usize) -> Result<Received, Errno> {
        if kind == Kind::Stream && buffer.is_empty() {
            return Ok(Received::default());
        }
        loop {
            {
                let mut queue = self.inner.lock();
                if !queue.messages.is_empty() {
                    let mut got = Received::default();
                    let mut finished = Vec::new();
                    if kind == Kind::Stream {
                        let mut index = 0;
                        while got.count < buffer.len() && index < queue.messages.len() {
                            let message = &mut queue.messages[index];
                            let left = &message.data[message.read..];
                            let count = left.len().min(buffer.len() - got.count);
                            buffer[got.count..got.count + count].copy_from_slice(&left[..count]);
                            got.count += count;
                            if got.from.is_empty() {
                                got.from = message.from.clone();
                            }
                            let passes = !message.files.is_empty();
                            if peek {
                                index += 1;
                            } else {
                                got.files.append(&mut message.files);
                                message.read += count;
                                if message.read == message.data.len() {
                                    finished.extend(queue.messages.pop_front());
                                }
                            }
                            if passes {
                                break;
                            }
                        }
                        if !peek {
                            queue.bytes -= got.count;
                        }
                    } else if peek {
                        copy_message(&queue.messages[0], buffer, &mut got);
                    } else {
                        let mut message = queue.messages.pop_front().expect("a message");
                        queue.bytes -= message.data.len();
                        copy_message(&message, buffer, &mut got);
                        got.files = core::mem::take(&mut message.files);
                        finished.push(message);
                    }
                    if kind == Kind::Stream {
                        got.whole = got.count;
                    }
                    let waiting = core::mem::take(&mut queue.waiting);
                    drop(queue);
                    drop(finished);
                    wake(waiting);
                    return Ok(got);
                }
                if !queue.sending {
                    return Ok(Received::default());
                }
                if nonblocking {
                    return Err(EAGAIN);
                }
                queue.wait();
            }
            if signals::interrupted(slot) {
                return Err(ERESTART);
            }
            if scheduler::should_stop() {
                return Ok(Received::default());
            }
            scheduler::block_for(None);
        }
    }

    /// Readable now (something's there, or it has ended), and whether its
    /// sending end has gone.
    fn readable(&self) -> (bool, bool) {
        let queue = self.inner.lock();
        (!queue.messages.is_empty() || !queue.sending, !queue.sending)
    }

    /// Writable now (there's room, or nobody reads: a send fails at once),
    /// and whether its receiving end has gone.
    fn writable(&self) -> (bool, bool) {
        let queue = self.inner.lock();
        (queue.bytes < ROOM && queue.messages.len() < MAX_MESSAGES || !queue.receiving, !queue.receiving)
    }

    /// What a reader may take without waiting: a stream's bytes, or the
    /// next message's.
    fn available(&self, kind: Kind) -> usize {
        let queue = self.inner.lock();
        match kind {
            Kind::Stream => queue.bytes,
            _ => queue.messages.front().map_or(0, |m| m.data.len()),
        }
    }
}

/// A whole message into `buffer` (what doesn't fit is cut off).
fn copy_message(message: &Message, buffer: &mut [u8], got: &mut Received) {
    let count = message.data.len().min(buffer.len());
    buffer[..count].copy_from_slice(&message.data[..count]);
    got.count = count;
    got.whole = message.data.len();
    got.from = message.from.clone();
}

/// A channel's receiving end, and a connection's sending end: when one
/// closes (its socket's last descriptor, or `shutdown`), the other hears.
struct Reader(Arc<Channel>);
struct Writer(Arc<Channel>);

impl Drop for Reader {
    fn drop(&mut self) {
        self.0.close(true);
    }
}

impl Drop for Writer {
    fn drop(&mut self) {
        self.0.close(false);
    }
}

/// Connections made to a listening socket, waiting for it to take them.
struct Listener {
    inner: Mutex<Backlog>,
}

struct Backlog {
    pending: VecDeque<Arc<UnixSocket>>,
    /// The most that may wait before another connecting waits too.
    most: usize,
    /// Its socket still open (else connecting is refused).
    open: bool,
    /// Threads waiting to take one, or to connect.
    waiting: Vec<ThreadId>,
    /// Its name, and the process listening (for SO_PEERCRED).
    name: Vec<u8>,
    pid: u32,
}

impl Backlog {
    fn wait(&mut self) {
        let me = scheduler::current();
        if !self.waiting.contains(&me) {
            self.waiting.push(me);
        }
    }
}

impl Listener {
    /// Its socket closed: connections waiting are let go of (who made
    /// them hears the end), and nobody connects any more.
    fn close(&self) {
        let mut backlog = self.inner.lock();
        backlog.open = false;
        let pending = core::mem::take(&mut backlog.pending);
        let waiting = core::mem::take(&mut backlog.waiting);
        drop(backlog);
        drop(pending);
        wake(waiting);
    }
}

/// Where a datagram socket's messages go (once connected): the socket's
/// queue there, its name, and the process it's in.
struct Peer {
    inbox: Arc<Channel>,
    name: Vec<u8>,
    pid: u32,
}

enum State {
    /// Neither connected nor listening (a stream or packet socket).
    New,
    Listening(Arc<Listener>),
    /// Connected: a channel in, a channel out (either gone once shut),
    /// and the other end's name and process.
    Connected { reader: Option<Reader>, writer: Option<Writer>, peer_name: Vec<u8>, peer_pid: u32 },
    /// A datagram socket: its own queue, and where its messages go, if
    /// it's connected.
    Datagram { inbox: Reader, peer: Option<Peer> },
}

pub struct UnixSocket {
    pub kind: Kind,
    inner: Mutex<Inner>,
}

struct Inner {
    state: State,
    /// Its name (as `getsockname` gives it, after the family: a path and
    /// its 0, or 0 and an abstract name; empty: none), and how it's found.
    name: Vec<u8>,
    key: Option<Key>,
}

/// How a named socket is found: by the number in its file (a path), or by
/// its abstract name.
#[derive(Clone, PartialEq, Eq, PartialOrd, Ord)]
enum Key {
    File(u64),
    Abstract(Vec<u8>),
}

/// The sockets with names.
static NAMES: Mutex<BTreeMap<Key, Weak<UnixSocket>>> = Mutex::new(BTreeMap::new());

impl Drop for UnixSocket {
    /// Its last descriptor closed: its name is free again (a file stays, as
    /// on Linux: a server removes it before naming its next socket), and a
    /// listener's waiting connections are let go of.
    fn drop(&mut self) {
        let me: *const UnixSocket = self;
        let inner = self.inner.get_mut();
        if let Some(key) = inner.key.take() {
            let mut names = NAMES.lock();
            if names.get(&key).is_some_and(|found| core::ptr::eq(found.as_ptr(), me)) {
                names.remove(&key);
            }
        }
        if let State::Listening(listener) = &inner.state {
            listener.close();
        }
    }
}

fn made(kind: Kind, state: State, name: Vec<u8>) -> Arc<UnixSocket> {
    Arc::new(UnixSocket { kind, inner: Mutex::new(Inner { state, name, key: None }) })
}

/// A new socket of `kind`.
pub fn new(kind: Kind) -> Arc<UnixSocket> {
    let state = match kind {
        Kind::Datagram => State::Datagram { inbox: Reader(Channel::new()), peer: None },
        _ => State::New,
    };
    made(kind, state, Vec::new())
}

/// Two sockets of `kind` connected to each other (`socketpair`), made by
/// process `pid`.
pub fn pair(kind: Kind, pid: u32) -> (Arc<UnixSocket>, Arc<UnixSocket>) {
    let (there, back) = (Channel::new(), Channel::new());
    let (one, other) = match kind {
        Kind::Datagram => (
            State::Datagram { inbox: Reader(back.clone()), peer: Some(Peer { inbox: there.clone(), name: Vec::new(), pid }) },
            State::Datagram { inbox: Reader(there), peer: Some(Peer { inbox: back, name: Vec::new(), pid }) },
        ),
        _ => (
            State::Connected { reader: Some(Reader(back.clone())), writer: Some(Writer(there.clone())), peer_name: Vec::new(), peer_pid: pid },
            State::Connected { reader: Some(Reader(there)), writer: Some(Writer(back)), peer_name: Vec::new(), peer_pid: pid },
        ),
    };
    (made(kind, one, Vec::new()), made(kind, other, Vec::new()))
}

/// The name in a program's `sockaddr_un` at `at` (`len` bytes, with the
/// family): a path and a 0 after it, or 0 and an abstract name; empty if
/// it has none.
pub fn read_name(at: u64, len: u64) -> Result<Vec<u8>, Errno> {
    if !(2..=2 + MAX_NAME as u64).contains(&len) {
        return Err(EINVAL);
    }
    let bytes = crate::usercopy::vec(at, len).map_err(errno)?;
    if u16::from_le_bytes([bytes[0], bytes[1]]) != 1 {
        return Err(EINVAL);
    }
    let path = &bytes[2..];
    Ok(match path.first() {
        None => Vec::new(),
        Some(0) => path.to_vec(),
        Some(_) => {
            let end = path.iter().position(|&b| b == 0).unwrap_or(path.len());
            let mut name = path[..end].to_vec();
            name.push(0);
            name
        }
    })
}

/// The `sockaddr_un` for a name, as a program is given it (just the family
/// for none).
pub fn address_of(name: &[u8]) -> Vec<u8> {
    let mut address = vec![1u8, 0];
    address.extend_from_slice(name);
    address
}

/// Where a path name's file is on Genesis's drives (links on the way
/// followed; the last too, if `follow`).
fn place_of(process: &Process, name: &[u8], follow: bool) -> Result<alloc::string::String, Errno> {
    let path = core::str::from_utf8(&name[..name.len() - 1]).map_err(|_| EINVAL)?;
    let place = paths::resolve(&fs::absolute(&process.cwd(), path), follow)?;
    if fs::is_private(&place) {
        return Err(EACCES);
    }
    Ok(place)
}

/// The socket a name names: ENOENT if its file isn't there, ECONNREFUSED
/// if nothing is listening by that name (any more).
pub fn find(process: &Process, name: &[u8]) -> Result<Arc<UnixSocket>, Errno> {
    let key = match name.first() {
        None => return Err(EINVAL),
        Some(0) => Key::Abstract(name[1..].to_vec()),
        Some(_) => {
            let place = place_of(process, name, true)?;
            let entry = fs::stat(&place).map_err(errno)?;
            Key::File(fs::socket_id(&place, &entry).ok_or(ECONNREFUSED)?)
        }
    };
    NAMES.lock().get(&key).and_then(Weak::upgrade).ok_or(ECONNREFUSED)
}

/// `bind`: names the socket. A path makes a file there (which mustn't be
/// there already); no name at all picks an abstract one.
pub fn bind(process: &Process, socket: &Arc<UnixSocket>, at: u64, len: u64) -> Result<u64, Errno> {
    let mut name = read_name(at, len)?;
    {
        let inner = socket.inner.lock();
        if inner.key.is_some() || matches!(inner.state, State::Listening(_) | State::Connected { .. }) {
            return Err(EINVAL);
        }
    }
    let key = match name.first() {
        None => loop {
            // (Five hex digits, as Linux picks.)
            let number = random::next() & 0xF_FFFF;
            let mut picked = vec![0u8];
            for shift in (0..5).rev() {
                picked.push(b"0123456789abcdef"[(number >> (shift * 4)) as usize & 0xF]);
            }
            let key = Key::Abstract(picked[1..].to_vec());
            if !NAMES.lock().get(&key).is_some_and(|found| found.strong_count() > 0) {
                name = picked;
                break key;
            }
        },
        Some(0) => Key::Abstract(name[1..].to_vec()),
        Some(_) => {
            let _naming = crate::files::names();
            let place = place_of(process, &name, false)?;
            if fs::exists(&place) {
                return Err(EADDRINUSE);
            }
            let id = random::secure_u64();
            fs::make_socket(&place, id).map_err(errno)?;
            Key::File(id)
        }
    };
    let mut names = NAMES.lock();
    if names.get(&key).is_some_and(|found| found.strong_count() > 0) {
        return Err(EADDRINUSE);
    }
    let mut inner = socket.inner.lock();
    if inner.key.is_some() {
        return Err(EINVAL);
    }
    names.insert(key.clone(), Arc::downgrade(socket));
    inner.key = Some(key);
    inner.name = name;
    Ok(0)
}

/// `listen`: waits for connections to its name, up to `backlog` at once,
/// for process `pid`.
pub fn listen(socket: &UnixSocket, backlog: u64, pid: u32) -> Result<u64, Errno> {
    if socket.kind == Kind::Datagram {
        return Err(EOPNOTSUPP);
    }
    let most = backlog.min(4095) as usize + 1;
    let mut inner = socket.inner.lock();
    match &inner.state {
        State::Listening(listener) => {
            listener.inner.lock().most = most;
            return Ok(0);
        }
        State::New if inner.key.is_some() => {}
        _ => return Err(EINVAL),
    }
    let name = inner.name.clone();
    inner.state = State::Listening(Arc::new(Listener { inner: Mutex::new(Backlog { pending: VecDeque::new(), most, open: true, waiting: Vec::new(), name, pid }) }));
    Ok(0)
}

/// `accept`: takes a connection made to a listening socket, waiting for
/// one unless it doesn't wait.
pub fn accept(socket: &UnixSocket, slot: usize, nonblocking: bool) -> Result<Arc<UnixSocket>, Errno> {
    // (Its lock let go of at once: a connecting thread takes it.)
    let listener = match &socket.inner.lock().state {
        State::Listening(listener) => listener.clone(),
        _ => return Err(EINVAL),
    };
    loop {
        {
            let mut backlog = listener.inner.lock();
            if let Some(next) = backlog.pending.pop_front() {
                let waiting = core::mem::take(&mut backlog.waiting);
                drop(backlog);
                wake(waiting);
                return Ok(next);
            }
            if nonblocking {
                return Err(EAGAIN);
            }
            backlog.wait();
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

/// `connect`: to the socket named at `at`. A connection is made at once
/// (the server takes it when it accepts), unless too many wait already:
/// then it waits, or EAGAIN. A datagram socket's messages go there from
/// then on.
pub fn connect(process: &Process, socket: &UnixSocket, slot: usize, at: u64, len: u64, nonblocking: bool) -> Result<u64, Errno> {
    let name = read_name(at, len)?;
    let target = find(process, &name)?;
    if target.kind != socket.kind {
        return Err(EPROTOTYPE);
    }
    let pid = processes::entry(slot).pid;
    let my_name = {
        let inner = socket.inner.lock();
        match inner.state {
            State::New => inner.name.clone(),
            State::Connected { .. } => return Err(EISCONN),
            State::Listening(_) => return Err(EINVAL),
            State::Datagram { .. } => {
                drop(inner);
                let peer = datagram_peer(&target)?;
                let State::Datagram { peer: mine, .. } = &mut socket.inner.lock().state else { return Err(EINVAL) };
                *mine = Some(peer);
                return Ok(0);
            }
        }
    };
    let listener = match &target.inner.lock().state {
        State::Listening(listener) => listener.clone(),
        _ => return Err(ECONNREFUSED),
    };
    loop {
        {
            let mut backlog = listener.inner.lock();
            if !backlog.open {
                return Err(ECONNREFUSED);
            }
            if backlog.pending.len() < backlog.most {
                // `there`: from this socket to the server's; `back`: the
                // other way.
                let (there, back) = (Channel::new(), Channel::new());
                let server_end = State::Connected { reader: Some(Reader(there.clone())), writer: Some(Writer(back.clone())), peer_name: my_name, peer_pid: pid };
                let server_end = made(socket.kind, server_end, backlog.name.clone());
                backlog.pending.push_back(server_end);
                let (peer_name, peer_pid) = (backlog.name.clone(), backlog.pid);
                let waiting = core::mem::take(&mut backlog.waiting);
                drop(backlog);
                wake(waiting);
                let mut inner = socket.inner.lock();
                if !matches!(inner.state, State::New) {
                    return Err(EISCONN);
                }
                inner.state = State::Connected { reader: Some(Reader(back)), writer: Some(Writer(there)), peer_name, peer_pid };
                return Ok(0);
            }
            if nonblocking {
                return Err(EAGAIN);
            }
            backlog.wait();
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

/// Where a datagram sent to `target` goes.
fn datagram_peer(target: &UnixSocket) -> Result<Peer, Errno> {
    let inner = target.inner.lock();
    let State::Datagram { inbox, .. } = &inner.state else { return Err(EPROTOTYPE) };
    Ok(Peer { inbox: inbox.0.clone(), name: inner.name.clone(), pid: 0 })
}

/// Sends `data` and `files`: on a connection, or, for a datagram, to `to`
/// (found by `find`) or the socket it's connected to. On a connection
/// nobody reads any more, EPIPE (and SIGPIPE, unless `quiet`).
#[allow(clippy::too_many_arguments)]
pub fn send(socket: &UnixSocket, slot: usize, data: &[u8], files: Vec<Shared>, to: Option<Arc<UnixSocket>>, nonblocking: bool, quiet: bool) -> Result<u64, Errno> {
    let (channel, from) = {
        let inner = socket.inner.lock();
        match &inner.state {
            State::Connected { writer, .. } => {
                if to.is_some() {
                    return Err(EISCONN);
                }
                match writer {
                    Some(writer) => (writer.0.clone(), inner.name.clone()),
                    None => {
                        drop(inner);
                        return Err(broken_pipe(slot, quiet));
                    }
                }
            }
            State::Datagram { peer, .. } => {
                let inbox = match &to {
                    Some(_) => None,
                    None => Some(peer.as_ref().ok_or(ENOTCONN)?.inbox.clone()),
                };
                let name = inner.name.clone();
                drop(inner);
                let inbox = match (inbox, to) {
                    (Some(inbox), _) => inbox,
                    (None, Some(target)) if target.kind == Kind::Datagram => datagram_peer(&target)?.inbox,
                    _ => return Err(EPROTOTYPE),
                };
                (inbox, name)
            }
            State::New | State::Listening(_) => return Err(if to.is_some() { EOPNOTSUPP } else { ENOTCONN }),
        }
    };
    match channel.send(socket.kind, data, files, &from, nonblocking, slot) {
        Err(EPIPE) => Err(broken_pipe(slot, quiet)),
        result => result.map(|n| n as u64),
    }
}

/// EPIPE, and SIGPIPE to the process, unless it asked not to be sent it.
fn broken_pipe(slot: usize, quiet: bool) -> Errno {
    if !quiet {
        let pid = processes::entry(slot).pid;
        let _ = processes::send(processes::Target::Pid(pid), SIGPIPE);
    }
    EPIPE
}

/// Receives into `buffer` (see `Channel::receive`); who sent it is the
/// other end, on a connection.
pub fn receive(socket: &UnixSocket, slot: usize, buffer: &mut [u8], nonblocking: bool, peek: bool) -> Result<Received, Errno> {
    let (channel, peer_name) = {
        let inner = socket.inner.lock();
        match &inner.state {
            State::Connected { reader: Some(reader), peer_name, .. } => (reader.0.clone(), Some(peer_name.clone())),
            State::Connected { reader: None, .. } => return Ok(Received::default()),
            State::Datagram { inbox, .. } => (inbox.0.clone(), None),
            _ => return Err(ENOTCONN),
        }
    };
    let mut got = channel.receive(socket.kind, buffer, peek, nonblocking, slot)?;
    if let Some(name) = peer_name {
        got.from = name;
    }
    Ok(got)
}

/// `shutdown`: stops reading (0: the other end's sends fail), writing (1:
/// the other end hears the end), or both (2).
pub fn shutdown(socket: &UnixSocket, how: u64) -> Result<u64, Errno> {
    let mut inner = socket.inner.lock();
    let (reader, writer) = match &mut inner.state {
        State::Connected { reader, writer, .. } => (reader, writer),
        State::Datagram { .. } => return Ok(0),
        _ => return Err(ENOTCONN),
    };
    let reader = if how != 1 { reader.take() } else { None };
    let writer = if how != 0 { writer.take() } else { None };
    drop(inner);
    drop((reader, writer));
    Ok(0)
}

/// Its name (`peer` false), or the other end's: ENOTCONN if not connected.
pub fn name(socket: &UnixSocket, peer: bool) -> Result<Vec<u8>, Errno> {
    let inner = socket.inner.lock();
    if !peer {
        return Ok(inner.name.clone());
    }
    match &inner.state {
        State::Connected { peer_name, .. } => Ok(peer_name.clone()),
        State::Datagram { peer: Some(peer), .. } => Ok(peer.name.clone()),
        _ => Err(ENOTCONN),
    }
}

/// The process at the other end (SO_PEERCRED): who connected, who
/// listened, who made the pair.
pub fn peer_pid(socket: &UnixSocket) -> Option<u32> {
    match &socket.inner.lock().state {
        State::Connected { peer_pid, .. } => Some(*peer_pid),
        State::Datagram { peer: Some(peer), .. } if peer.pid != 0 => Some(peer.pid),
        _ => None,
    }
}

pub fn is_listening(socket: &UnixSocket) -> bool {
    matches!(socket.inner.lock().state, State::Listening(_))
}

// For the kernel's own servers (the desktop's Wayland): sockets it
// listens on, and connections it reads and writes without waiting.

/// A socket the kernel listens on, named by a file at `place` (a place on
/// Genesis's drives, seen by Linux programs as `name`); one left there
/// from before goes first.
pub fn kernel_listener(place: &str, name: &str) -> Result<Arc<UnixSocket>, &'static str> {
    if fs::exists(place) {
        fs::remove(place)?;
    }
    let id = random::secure_u64();
    fs::make_socket(place, id)?;
    let mut raw = Vec::from(name.as_bytes());
    raw.push(0);
    let socket = made(Kind::Stream, State::New, raw);
    let key = Key::File(id);
    NAMES.lock().insert(key.clone(), Arc::downgrade(&socket));
    socket.inner.lock().key = Some(key);
    listen(&socket, 128, 0).map_err(|_| "the socket can't listen")?;
    Ok(socket)
}

/// A connection made to a socket the kernel listens on, if one's waiting.
pub fn kernel_accept(socket: &UnixSocket) -> Option<Arc<UnixSocket>> {
    // (Not waiting, it needs no process.)
    accept(socket, 0, true).ok()
}

/// What's arrived on a connection, without waiting: EAGAIN if nothing;
/// nothing at all once the other end has closed.
pub fn kernel_receive(socket: &UnixSocket, buffer: &mut [u8]) -> Result<Received, Errno> {
    receive(socket, 0, buffer, true, false)
}

/// Sends what fits on a connection now (and `files` with it), without
/// waiting: how much went.
pub fn kernel_send(socket: &UnixSocket, data: &[u8], files: Vec<Shared>) -> Result<u64, Errno> {
    send(socket, 0, data, files, None, true, true)
}

/// What it's ready for now: reading, writing, and whether it's done for
/// (both ways closed).
pub fn readiness(socket: &UnixSocket) -> (bool, bool, bool) {
    match &socket.inner.lock().state {
        State::New => (false, true, false),
        State::Listening(listener) => (!listener.inner.lock().pending.is_empty(), false, false),
        State::Connected { reader, writer, .. } => {
            let (readable, ended) = reader.as_ref().map_or((true, true), |r| r.0.readable());
            let (writable, gone) = writer.as_ref().map_or((true, true), |w| w.0.writable());
            (readable, writable, ended && gone)
        }
        State::Datagram { inbox, peer } => (inbox.0.readable().0, peer.as_ref().is_none_or(|p| p.inbox.writable().0), false),
    }
}

/// Notes the running thread as waiting for it to change.
pub fn watch(socket: &UnixSocket) {
    match &socket.inner.lock().state {
        State::New => {}
        State::Listening(listener) => listener.inner.lock().wait(),
        State::Connected { reader, writer, .. } => {
            if let Some(reader) = reader {
                reader.0.watch();
            }
            if let Some(writer) = writer {
                writer.0.watch();
            }
        }
        State::Datagram { inbox, peer } => {
            inbox.0.watch();
            if let Some(peer) = peer {
                peer.inbox.watch();
            }
        }
    }
}

/// What's waiting to be read (`FIONREAD`).
pub fn available(socket: &UnixSocket) -> usize {
    match &socket.inner.lock().state {
        State::Connected { reader: Some(reader), .. } => reader.0.available(socket.kind),
        State::Datagram { inbox, .. } => inbox.0.available(socket.kind),
        _ => 0,
    }
}
