//! Network sockets for Linux programs, over Genesis's own network stack
//! (see net/): TCP connections, made or waited for (a server), and UDP
//! datagrams; and pairs of connected sockets (`socketpair`), made of two
//! pipes. IPv4 only: a program asking for IPv6 is told it isn't there,
//! and falls back to IPv4. Sockets named by files (AF_UNIX) aren't there
//! yet, but pairs are.
//!
//! A server takes connections from this computer itself (127.0.0.1), and
//! from others only on a port the user opened in the firewall (`firewall
//! open 8080`). Names are looked up by the programs themselves (their C
//! library asks the name server in /etc/resolv.conf, which Genesis writes:
//! the one the network gave it).

use alloc::format;
use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec;
use alloc::vec::Vec;

use spin::Mutex;

use super::pipes::Pipe;
use super::signals::{self, SIGPIPE};
use super::{EAGAIN, EBADF, EINTR, EINVAL, EPIPE, ERESTART, Errno, PipeReader, PipeWriter, errno, get, processes, put};
use crate::files::{self, OpenFile, Shared};
use crate::net::{self, Ip, tcp};
use crate::process::Process;
use crate::scheduler;
use crate::syscall::{user_bytes, user_bytes_mut};

pub const AF_UNIX: u64 = 1;
const AF_INET: u64 = 2;
const SOCK_STREAM: u64 = 1;
const SOCK_DGRAM: u64 = 2;
const SOCK_NONBLOCK: u64 = 0o4000;
const SOCK_CLOEXEC: u64 = 0o2000000;
const MSG_PEEK: u64 = 0x2;
const MSG_TRUNC: u64 = 0x20;
const MSG_DONTWAIT: u64 = 0x40;
const MSG_NOSIGNAL: u64 = 0x4000;

const EDESTADDRREQ: Errno = 89;
const EMSGSIZE: Errno = 90;
const EPROTONOSUPPORT: Errno = 93;
const EOPNOTSUPP: Errno = 95;
const EAFNOSUPPORT: Errno = 97;
const EADDRINUSE: Errno = 98;
const ENETUNREACH: Errno = 101;
const ECONNRESET: Errno = 104;
const EISCONN: Errno = 106;
const ENOTCONN: Errno = 107;
const ETIMEDOUT: Errno = 110;
const ECONNREFUSED: Errno = 111;
const EALREADY: Errno = 114;
const EINPROGRESS: Errno = 115;
const ENOTSOCK: Errno = 88;
const ENOPROTOOPT: Errno = 92;

/// The biggest UDP datagram.
const MAX_DATAGRAM: usize = 65_507;

/// A socket, which descriptors (and processes) may share.
pub struct Socket {
    state: Mutex<State>,
}

enum State {
    /// Made, not connected or waiting yet: TCP (`stream`) or UDP, and the
    /// port it's bound to, if it is.
    New { stream: bool, port: Option<u16> },
    /// Waiting for connections on `port` (a server).
    Listening { port: u16 },
    /// A TCP connection, being made or made.
    Tcp { id: u32, port: u16, peer: (Ip, u16) },
    /// A UDP port, and where its datagrams go and come from (if it's
    /// connected).
    Udp { port: u16, peer: Option<(Ip, u16)> },
    /// One of a connected pair: a pipe in, a pipe out (either gone once
    /// shut).
    Pair { reader: Option<PipeReader>, writer: Option<PipeWriter> },
}

impl Drop for Socket {
    /// The last descriptor for it closed: a connection finishes sending and
    /// closes, a port is let go of.
    fn drop(&mut self) {
        match *self.state.get_mut() {
            State::Listening { port } => tcp::unlisten(port),
            State::Tcp { id, .. } => tcp::let_go(id),
            State::Udp { port, .. } => {
                net::with(|net| net.close_udp(port));
            }
            _ => {}
        }
    }
}

fn shared(state: State, nonblocking: bool) -> Shared {
    let status = if nonblocking { SOCK_NONBLOCK as u32 } else { 0 };
    files::shared_with(OpenFile::Socket(Arc::new(Socket { state: Mutex::new(state) })), status)
}

/// The socket descriptor `fd` is, and whether it waits.
fn socket_of(process: &Process, fd: u64) -> Result<(Arc<Socket>, bool), Errno> {
    let file = process.files.lock().get(fd).map_err(|_| EBADF)?;
    let nonblocking = file.status() & SOCK_NONBLOCK as u32 != 0;
    match &*file.lock() {
        OpenFile::Socket(socket) => Ok((socket.clone(), nonblocking)),
        _ => Err(ENOTSOCK),
    }
}

/// `socket`: a new socket of `domain` (IPv4) and `kind` (stream: TCP,
/// datagram: UDP).
pub fn socket(process: &Process, domain: u64, kind: u64, protocol: u64) -> Result<u64, Errno> {
    if domain != AF_INET {
        return Err(EAFNOSUPPORT);
    }
    let stream = match (kind & 0xF, protocol) {
        (SOCK_STREAM, 0 | 6) => true,
        (SOCK_DGRAM, 0 | 17) => false,
        (SOCK_STREAM | SOCK_DGRAM, _) => return Err(EPROTONOSUPPORT),
        _ => return Err(EINVAL),
    };
    add(process, State::New { stream, port: None }, kind)
}

/// Adds a socket to the process's open files, with SOCK_NONBLOCK and
/// SOCK_CLOEXEC as `flags` say.
fn add(process: &Process, state: State, flags: u64) -> Result<u64, Errno> {
    let mut files = process.files.lock();
    let fd = files.add_shared(shared(state, flags & SOCK_NONBLOCK != 0), 0).map_err(errno)?;
    files.set_close_on_exec(fd, flags & SOCK_CLOEXEC != 0);
    Ok(fd)
}

/// `socketpair`: two sockets connected to each other (each one's writes
/// the other's reads), put at `address`.
pub fn socketpair(process: &Process, domain: u64, kind: u64, address: u64) -> Result<u64, Errno> {
    if domain != AF_UNIX {
        return Err(EOPNOTSUPP);
    }
    if kind & 0xF != SOCK_STREAM {
        return Err(EOPNOTSUPP);
    }
    let (there, back) = (Pipe::new(), Pipe::new());
    let one = State::Pair { reader: Some(PipeReader(back.clone())), writer: Some(PipeWriter(there.clone())) };
    let other = State::Pair { reader: Some(PipeReader(there)), writer: Some(PipeWriter(back)) };
    let first = add(process, one, kind)?;
    let second = match add(process, other, kind) {
        Ok(fd) => fd,
        Err(code) => {
            let _ = process.files.lock().take(first);
            return Err(code);
        }
    };
    if let Err(code) = put(address, &[first as i32, second as i32]) {
        let mut files = process.files.lock();
        let _ = (files.take(first), files.take(second));
        return Err(code);
    }
    Ok(0)
}

/// An IPv4 address and port from a program's `sockaddr_in` at `address`
/// (`len` bytes long).
fn read_address(address: u64, len: u64) -> Result<(Ip, u16), Errno> {
    if len < 8 {
        return Err(EINVAL);
    }
    let raw: [u8; 8] = get(address)?;
    match u16::from_le_bytes([raw[0], raw[1]]) as u64 {
        AF_INET => Ok(([raw[4], raw[5], raw[6], raw[7]], u16::from_be_bytes([raw[2], raw[3]]))),
        _ => Err(EAFNOSUPPORT),
    }
}

/// Puts an address and port for the program at `address`, as much as it
/// has room for (the room at `len_at`, where the full length goes).
fn write_address(address: u64, len_at: u64, (ip, port): (Ip, u16)) -> Result<(), Errno> {
    if address == 0 || len_at == 0 {
        return Ok(());
    }
    let room: u32 = get(len_at)?;
    let mut record = [0u8; 16];
    record[0..2].copy_from_slice(&(AF_INET as u16).to_le_bytes());
    record[2..4].copy_from_slice(&port.to_be_bytes());
    record[4..8].copy_from_slice(&ip);
    let count = (room as usize).min(16);
    user_bytes_mut(address, count as u64).map_err(errno)?.copy_from_slice(&record[..count]);
    put(len_at, &16u32)
}

/// Whether `ip` can be reached: this computer itself, or the network once
/// it has an address.
fn reachable(ip: Ip) -> bool {
    net::with(|net| net.is_local(ip) || net.config.is_some()).unwrap_or(ip[0] == 127)
}

/// A free port (none in use, TCP or UDP).
fn free_port() -> Option<u16> {
    net::with(|net| net.free_port())
}

/// `bind`: the port (and address: any, or this computer's) the socket
/// uses. A UDP socket bound to a port waits for anyone's datagrams there.
pub fn bind(process: &Process, fd: u64, address: u64, len: u64) -> Result<u64, Errno> {
    let (socket, _) = socket_of(process, fd)?;
    let (_, port) = read_address(address, len)?;
    let mut state = socket.state.lock();
    match *state {
        State::New { stream: true, port: None } => {
            let port = if port == 0 { free_port().ok_or(ENETUNREACH)? } else { port };
            let taken = net::with(|net| net.listeners.iter().any(|l| l.port == port)).unwrap_or(false);
            if taken {
                return Err(EADDRINUSE);
            }
            *state = State::New { stream: true, port: Some(port) };
        }
        State::New { stream: false, port: None } => {
            let port = net::with(|net| net.open_udp_port((port != 0).then_some(port), true)).ok_or(ENETUNREACH)?.ok_or(EADDRINUSE)?;
            *state = State::Udp { port, peer: None };
        }
        _ => return Err(EINVAL),
    }
    Ok(0)
}

/// `listen`: waits for connections (a server), up to `backlog` at once.
pub fn listen(process: &Process, fd: u64, backlog: u64) -> Result<u64, Errno> {
    let (socket, _) = socket_of(process, fd)?;
    let mut state = socket.state.lock();
    match *state {
        State::New { stream: true, port } => {
            let port = port.or_else(free_port).ok_or(ENETUNREACH)?;
            if !tcp::listen(port, backlog.clamp(1, 128) as usize) {
                return Err(EADDRINUSE);
            }
            *state = State::Listening { port };
            Ok(0)
        }
        State::Listening { .. } => Ok(0),
        State::New { stream: false, .. } | State::Udp { .. } => Err(EOPNOTSUPP),
        _ => Err(EINVAL),
    }
}

/// `accept4`: takes a connection made to a listening socket (waiting for
/// one, unless it doesn't wait), as a new socket; who it's from goes at
/// `address`.
pub fn accept(process: &Process, slot: usize, fd: u64, address: u64, len_at: u64, flags: u64) -> Result<u64, Errno> {
    let (socket, nonblocking) = socket_of(process, fd)?;
    let State::Listening { port } = *socket.state.lock() else { return Err(EINVAL) };
    let me = scheduler::current();
    loop {
        tcp::watch_listener(port, me);
        if let Some(id) = tcp::accept(port) {
            let (peer, port) = tcp::ends(id).unwrap_or((([0; 4], 0), port));
            let new = add(process, State::Tcp { id, port, peer }, flags)?;
            write_address(address, len_at, peer)?;
            return Ok(new);
        }
        if nonblocking {
            return Err(EAGAIN);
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

/// `connect`: a TCP connection to the address at `address` (waiting for it
/// to be made, unless the socket doesn't wait: EINPROGRESS then); for UDP,
/// where its datagrams go and come from.
pub fn connect(process: &Process, slot: usize, fd: u64, address: u64, len: u64) -> Result<u64, Errno> {
    let (socket, nonblocking) = socket_of(process, fd)?;
    let (ip, port) = read_address(address, len)?;
    let id = {
        let mut state = socket.state.lock();
        match *state {
            State::New { stream: true, port: bound } => {
                if !reachable(ip) {
                    return Err(ENETUNREACH);
                }
                let (id, local) = tcp::open(ip, port, bound).ok_or(ENETUNREACH)?;
                *state = State::Tcp { id, port: local, peer: (ip, port) };
                id
            }
            State::Tcp { id, .. } => {
                return match tcp::ready(id).status {
                    tcp::Status::Connecting => Err(EALREADY),
                    _ => Err(EISCONN),
                };
            }
            State::New { stream: false, .. } => {
                let local = net::with(|net| net.open_udp_port(None, false)).flatten().ok_or(ENETUNREACH)?;
                *state = State::Udp { port: local, peer: Some((ip, port)) };
                return Ok(0);
            }
            State::Udp { port: local, .. } => {
                *state = State::Udp { port: local, peer: Some((ip, port)) };
                return Ok(0);
            }
            _ => return Err(EINVAL),
        }
    };
    if nonblocking {
        return Err(EINPROGRESS);
    }
    let me = scheduler::current();
    loop {
        tcp::watch(id, me);
        match tcp::ready(id).status {
            tcp::Status::Connected => return Ok(0),
            tcp::Status::Failed { refused: true } => return Err(ECONNREFUSED),
            tcp::Status::Failed { refused: false } => return Err(ETIMEDOUT),
            tcp::Status::Gone => return Err(ECONNRESET),
            tcp::Status::Connecting => {}
        }
        // (A connect cut short goes on being made.)
        if signals::interrupted(slot) || scheduler::should_stop() {
            return Err(EINTR);
        }
        scheduler::block_for(None);
    }
}

/// Sends `data` (to `to`, for UDP), as `write` and `sendto` do.
fn send(socket: &Socket, slot: usize, data: &[u8], to: Option<(Ip, u16)>, nonblocking: bool, flags: u64) -> Result<u64, Errno> {
    let nonblocking = nonblocking || flags & MSG_DONTWAIT != 0;
    let mut state = socket.state.lock();
    match &mut *state {
        State::Tcp { id, .. } => {
            let id = *id;
            drop(state);
            send_tcp(id, slot, data, nonblocking, flags)
        }
        State::Pair { writer, .. } => {
            let pipe = writer.as_ref().ok_or(EPIPE)?.0.clone();
            drop(state);
            pipe.write(data, nonblocking, slot).map(|n| n as u64)
        }
        State::New { stream: false, .. } | State::Udp { .. } => {
            if data.len() > MAX_DATAGRAM {
                return Err(EMSGSIZE);
            }
            let (port, peer) = match *state {
                State::Udp { port, peer } => (port, peer),
                _ => {
                    let port = net::with(|net| net.open_udp_port(None, false)).flatten().ok_or(ENETUNREACH)?;
                    *state = State::Udp { port, peer: None };
                    (port, None)
                }
            };
            drop(state);
            let (ip, to_port) = to.or(peer).ok_or(EDESTADDRREQ)?;
            if !reachable(ip) {
                return Err(ENETUNREACH);
            }
            net::with_now(|net| net.send_udp_from(port, ip, to_port, data));
            Ok(data.len() as u64)
        }
        State::New { stream: true, .. } | State::Listening { .. } => Err(ENOTCONN),
    }
}

/// Sends all of `data` on TCP connection `id`, waiting for room as it goes
/// (unless it doesn't wait).
fn send_tcp(id: u32, slot: usize, data: &[u8], nonblocking: bool, flags: u64) -> Result<u64, Errno> {
    let me = scheduler::current();
    let mut done = 0;
    loop {
        tcp::watch(id, me);
        let ready = tcp::ready(id);
        if ready.broken || matches!(ready.status, tcp::Status::Failed { .. } | tcp::Status::Gone) {
            if done > 0 {
                return Ok(done as u64);
            }
            if flags & MSG_NOSIGNAL == 0 {
                let pid = processes::entry(slot).pid;
                let _ = processes::send(processes::Target::Pid(pid), SIGPIPE);
            }
            return Err(EPIPE);
        }
        if ready.status == tcp::Status::Connected && ready.room > 0 {
            done += tcp::queue(id, &data[done..]);
            if done == data.len() {
                return Ok(done as u64);
            }
            continue;
        }
        if nonblocking {
            return if done > 0 { Ok(done as u64) } else { Err(EAGAIN) };
        }
        if signals::interrupted(slot) {
            return if done > 0 { Ok(done as u64) } else { Err(ERESTART) };
        }
        if scheduler::should_stop() {
            return Ok(done as u64);
        }
        scheduler::block_for(None);
    }
}

/// Receives into `buffer`, as `read` and `recvfrom` do: what's arrived, or
/// waits for something (0 at the end). Returns how much, and who it came
/// from (for UDP; the peer for TCP).
fn receive(socket: &Socket, slot: usize, buffer: &mut [u8], nonblocking: bool, flags: u64) -> Result<(usize, Option<(Ip, u16)>), Errno> {
    let nonblocking = nonblocking || flags & MSG_DONTWAIT != 0;
    let peek = flags & MSG_PEEK != 0;
    let state = socket.state.lock();
    match &*state {
        State::Tcp { id, peer, .. } => {
            let (id, peer) = (*id, *peer);
            drop(state);
            receive_tcp(id, slot, buffer, nonblocking, peek).map(|n| (n, Some(peer)))
        }
        State::Pair { reader, .. } => {
            let Some(reader) = reader else { return Ok((0, None)) };
            let pipe = reader.0.clone();
            drop(state);
            pipe.read(buffer, nonblocking, slot).map(|n| (n, None))
        }
        State::Udp { port, peer } => {
            let (port, peer) = (*port, *peer);
            drop(state);
            receive_udp(port, peer, slot, buffer, nonblocking, flags)
        }
        _ => Err(ENOTCONN),
    }
}

fn receive_tcp(id: u32, slot: usize, buffer: &mut [u8], nonblocking: bool, peek: bool) -> Result<usize, Errno> {
    if buffer.is_empty() {
        return Ok(0);
    }
    let me = scheduler::current();
    loop {
        tcp::watch(id, me);
        let ready = tcp::ready(id);
        if ready.available > 0 {
            let data = tcp::take(id, buffer.len(), peek);
            buffer[..data.len()].copy_from_slice(&data);
            return Ok(data.len());
        }
        match ready.status {
            tcp::Status::Failed { refused: true } => return Err(ECONNREFUSED),
            tcp::Status::Failed { refused: false } => return Err(ETIMEDOUT),
            _ if ready.peer_closed || ready.status == tcp::Status::Gone => return Ok(0),
            _ if ready.broken => return Err(ECONNRESET),
            _ => {}
        }
        if nonblocking {
            return Err(EAGAIN);
        }
        if signals::interrupted(slot) {
            return Err(ERESTART);
        }
        if scheduler::should_stop() {
            return Ok(0);
        }
        scheduler::block_for(None);
    }
}

fn receive_udp(port: u16, peer: Option<(Ip, u16)>, slot: usize, buffer: &mut [u8], nonblocking: bool, flags: u64) -> Result<(usize, Option<(Ip, u16)>), Errno> {
    let me = scheduler::current();
    loop {
        let datagram = net::with(|net| {
            net.watch_udp(port, me);
            loop {
                let (ip, from, data) = if flags & MSG_PEEK != 0 { net.peek_udp(port)? } else { net.take_udp(port)? };
                // A connected socket takes only its peer's.
                if peer.is_none_or(|peer| peer == (ip, from)) {
                    return Some((ip, from, data));
                }
                if flags & MSG_PEEK != 0 {
                    net.take_udp(port);
                }
            }
        })
        .flatten();
        if let Some((ip, from, data)) = datagram {
            let count = data.len().min(buffer.len());
            buffer[..count].copy_from_slice(&data[..count]);
            let told = if flags & MSG_TRUNC != 0 { data.len() } else { count };
            return Ok((told, Some((ip, from))));
        }
        if nonblocking {
            return Err(EAGAIN);
        }
        if signals::interrupted(slot) {
            return Err(ERESTART);
        }
        if scheduler::should_stop() {
            return Ok((0, None));
        }
        scheduler::block_for(None);
    }
}

/// A socket's `read`.
pub fn read(socket: &Socket, slot: usize, buffer: &mut [u8], nonblocking: bool) -> Result<u64, Errno> {
    receive(socket, slot, buffer, nonblocking, 0).map(|(n, _)| n as u64)
}

/// A socket's `write`.
pub fn write(socket: &Socket, slot: usize, data: &[u8], nonblocking: bool) -> Result<u64, Errno> {
    send(socket, slot, data, None, nonblocking, 0)
}

/// `sendto`: `len` bytes at `buffer` (to the address at `address`, if
/// given).
#[allow(clippy::too_many_arguments)]
pub fn sendto(process: &Process, slot: usize, fd: u64, buffer: u64, len: u64, flags: u64, address: u64, address_len: u64) -> Result<u64, Errno> {
    let (socket, nonblocking) = socket_of(process, fd)?;
    let data = user_bytes(buffer, len.min(1 << 20)).map_err(errno)?;
    let to = if address != 0 { Some(read_address(address, address_len)?) } else { None };
    send(&socket, slot, data, to, nonblocking, flags)
}

/// `recvfrom`: into `len` bytes at `buffer`; who it came from at
/// `address`.
#[allow(clippy::too_many_arguments)]
pub fn recvfrom(process: &Process, slot: usize, fd: u64, buffer: u64, len: u64, flags: u64, address: u64, len_at: u64) -> Result<u64, Errno> {
    let (socket, nonblocking) = socket_of(process, fd)?;
    let buffer = user_bytes_mut(buffer, len.min(1 << 20)).map_err(errno)?;
    let (count, from) = receive(&socket, slot, buffer, nonblocking, flags)?;
    if let Some(from) = from {
        write_address(address, len_at, from)?;
    }
    Ok(count as u64)
}

/// A `msghdr`'s parts: where the address is, its length, and the pieces of
/// memory (`iovec`s: where each is and how long).
type Message = (u64, u64, Vec<(u64, u64)>);

fn message(at: u64) -> Result<Message, Errno> {
    let header: [u64; 7] = get(at)?;
    let (name, name_len, iov, count) = (header[0], header[1] & 0xFFFF_FFFF, header[2], header[3]);
    if count > 1024 {
        return Err(EMSGSIZE);
    }
    let pieces = (0..count).map(|i| get::<[u64; 2]>(iov + i * 16).map(|[base, len]| (base, len))).collect::<Result<Vec<_>, _>>()?;
    Ok((name, name_len, pieces))
}

/// `sendmsg`: the pieces, together, as one `sendto`.
pub fn sendmsg(process: &Process, slot: usize, fd: u64, at: u64, flags: u64) -> Result<u64, Errno> {
    let (socket, nonblocking) = socket_of(process, fd)?;
    let (name, name_len, pieces) = message(at)?;
    let mut data = Vec::new();
    for (base, len) in pieces {
        if data.len() as u64 + len > 1 << 20 {
            return Err(EMSGSIZE);
        }
        data.extend_from_slice(user_bytes(base, len).map_err(errno)?);
    }
    let to = if name != 0 { Some(read_address(name, name_len)?) } else { None };
    send(&socket, slot, &data, to, nonblocking, flags)
}

/// `recvmsg`: one `recvfrom`, spread over the pieces.
pub fn recvmsg(process: &Process, slot: usize, fd: u64, at: u64, flags: u64) -> Result<u64, Errno> {
    let (socket, nonblocking) = socket_of(process, fd)?;
    let (name, _, pieces) = message(at)?;
    let total: u64 = pieces.iter().map(|&(_, len)| len).sum::<u64>().min(1 << 20);
    let mut buffer = vec![0u8; total as usize];
    let (count, from) = receive(&socket, slot, &mut buffer, nonblocking, flags)?;
    let mut done = 0;
    for (base, len) in pieces {
        let take = (len as usize).min(count.min(buffer.len()).saturating_sub(done));
        if take == 0 {
            break;
        }
        user_bytes_mut(base, take as u64).map_err(errno)?.copy_from_slice(&buffer[done..done + take]);
        done += take;
    }
    if let Some(from) = from {
        // (msg_namelen is the second word.)
        write_address(name, at + 8, from)?;
    }
    // No control messages; msg_flags clear.
    put(at + 40, &0u64)?;
    put(at + 48, &0u32)?;
    Ok(count as u64)
}

/// `shutdown`: stops reading (0), writing (1: the other end hears the end)
/// or both (2).
pub fn shutdown(process: &Process, fd: u64, how: u64) -> Result<u64, Errno> {
    let (socket, _) = socket_of(process, fd)?;
    if how > 2 {
        return Err(EINVAL);
    }
    let mut state = socket.state.lock();
    match &mut *state {
        State::Tcp { id, .. } => {
            if how != 0 {
                tcp::shut(*id);
            }
            Ok(0)
        }
        State::Pair { reader, writer } => {
            if how != 1 {
                *reader = None;
            }
            if how != 0 {
                *writer = None;
            }
            Ok(0)
        }
        _ => Err(ENOTCONN),
    }
}

/// `getsockname` (`peer` false) and `getpeername` (true).
pub fn name(process: &Process, fd: u64, address: u64, len_at: u64, peer: bool) -> Result<u64, Errno> {
    let (socket, _) = socket_of(process, fd)?;
    let here = |to: Option<Ip>| -> Ip {
        match to {
            Some(ip) if ip[0] == 127 => [127, 0, 0, 1],
            Some(_) => net::with(|net| net.ip()).unwrap_or([0; 4]),
            None => [0; 4],
        }
    };
    let found = match *socket.state.lock() {
        State::Tcp { port, peer: far, .. } => Some(if peer { far } else { (here(Some(far.0)), port) }),
        State::Udp { port, peer: far } => match (peer, far) {
            (true, far) => far,
            (false, far) => Some((here(far.map(|f| f.0)), port)),
        },
        State::Listening { port } if !peer => Some(([0; 4], port)),
        State::New { port, .. } if !peer => Some(([0; 4], port.unwrap_or(0))),
        State::Pair { .. } => {
            // (A pair has no address: just its kind.)
            if address != 0 && len_at != 0 {
                put(address, &(AF_UNIX as u16))?;
                put(len_at, &2u32)?;
            }
            return Ok(0);
        }
        _ => None,
    };
    write_address(address, len_at, found.ok_or(ENOTCONN)?)?;
    Ok(0)
}

const SOL_SOCKET: u64 = 1;
const SO_TYPE: u64 = 3;
const SO_ERROR: u64 = 4;
const SO_SNDBUF: u64 = 7;
const SO_RCVBUF: u64 = 8;
const SO_ACCEPTCONN: u64 = 30;
const IPPROTO_TCP: u64 = 6;
const TCP_NODELAY: u64 = 1;

/// `setsockopt`: taken (Genesis's network does as it does: no delays to
/// turn off, its buffers fixed), but for options it doesn't know.
pub fn setsockopt(process: &Process, fd: u64, level: u64, _option: u64) -> Result<u64, Errno> {
    socket_of(process, fd)?;
    match level {
        // SOL_SOCKET, IPPROTO_IP, IPPROTO_TCP, IPPROTO_UDP.
        SOL_SOCKET | 0 | IPPROTO_TCP | 17 => Ok(0),
        _ => Err(ENOPROTOOPT),
    }
}

/// `getsockopt`: its kind, whether a connection being made failed (and
/// why), whether it's listening, its buffers' sizes.
pub fn getsockopt(process: &Process, fd: u64, level: u64, option: u64, value: u64, len_at: u64) -> Result<u64, Errno> {
    let (socket, _) = socket_of(process, fd)?;
    let state = socket.state.lock();
    let answer: u32 = match (level, option) {
        (SOL_SOCKET, SO_TYPE) => match *state {
            State::New { stream: false, .. } | State::Udp { .. } => SOCK_DGRAM as u32,
            _ => SOCK_STREAM as u32,
        },
        (SOL_SOCKET, SO_ERROR) => match *state {
            State::Tcp { id, .. } => match tcp::ready(id).status {
                tcp::Status::Failed { refused: true } => ECONNREFUSED as u32,
                tcp::Status::Failed { refused: false } => ETIMEDOUT as u32,
                _ => 0,
            },
            _ => 0,
        },
        (SOL_SOCKET, SO_ACCEPTCONN) => matches!(*state, State::Listening { .. }) as u32,
        (SOL_SOCKET, SO_SNDBUF | SO_RCVBUF) => 256 * 1024,
        (IPPROTO_TCP, TCP_NODELAY) => 1,
        (SOL_SOCKET | IPPROTO_TCP | 0, _) => 0,
        _ => return Err(ENOPROTOOPT),
    };
    drop(state);
    let room: u32 = get(len_at)?;
    let bytes = answer.to_le_bytes();
    let count = (room as usize).min(4);
    user_bytes_mut(value, count as u64).map_err(errno)?.copy_from_slice(&bytes[..count]);
    put(len_at, &4u32).map(|()| 0)
}

/// What a socket is ready for now: reading, writing, and whether it's
/// done for (closed, broken, failed to connect).
pub fn readiness(socket: &Socket) -> (bool, bool, bool) {
    match &*socket.state.lock() {
        State::Listening { port } => (tcp::made(*port) > 0, false, false),
        State::Tcp { id, .. } => {
            let ready = tcp::ready(*id);
            match ready.status {
                tcp::Status::Connecting => (false, false, false),
                tcp::Status::Failed { .. } | tcp::Status::Gone => (true, true, true),
                tcp::Status::Connected => (ready.available > 0 || ready.peer_closed || ready.broken, ready.room > 0 || ready.broken, ready.broken),
            }
        }
        State::Udp { port, .. } => (net::with(|net| net.udp_waiting(*port).is_some()).unwrap_or(false), true, false),
        State::Pair { reader, writer } => {
            let (readable, ended) = reader.as_ref().map_or((true, true), |r| r.0.readable());
            let (writable, gone) = writer.as_ref().map_or((true, true), |w| w.0.writable());
            (readable, writable, ended && gone)
        }
        State::New { .. } => (false, true, false),
    }
}

/// Notes the running thread as waiting for the socket to change.
pub fn watch(socket: &Socket) {
    let me = scheduler::current();
    match &*socket.state.lock() {
        State::Listening { port } => tcp::watch_listener(*port, me),
        State::Tcp { id, .. } => tcp::watch(*id, me),
        State::Udp { port, .. } => {
            net::with(|net| net.watch_udp(*port, me));
        }
        State::Pair { reader, writer } => {
            if let Some(reader) = reader {
                reader.0.watch();
            }
            if let Some(writer) = writer {
                writer.0.watch();
            }
        }
        State::New { .. } => {}
    }
}

/// What's waiting to be read (`FIONREAD`).
pub fn available(socket: &Socket) -> usize {
    match &*socket.state.lock() {
        State::Tcp { id, .. } => tcp::ready(*id).available,
        State::Udp { port, .. } => net::with(|net| net.udp_waiting(*port)).flatten().unwrap_or(0),
        State::Pair { reader: Some(reader), .. } => reader.0.available(),
        _ => 0,
    }
}

/// What /etc/resolv.conf says to a Linux program: the name server the
/// network gave Genesis (as Windows' Linux does). `None` without a network.
pub fn resolv_conf() -> Option<String> {
    let dns = net::with(|net| net.config.map(|config| config.dns)).flatten()?;
    Some(format!("# Written by Genesis: the network's name server.\nnameserver {}\n", net::ip_text(&dns)))
}
