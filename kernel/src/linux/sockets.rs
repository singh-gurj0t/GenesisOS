//! Network sockets for Linux programs, over Genesis's own network stack
//! (see net/): TCP connections, made or waited for (a server), and UDP
//! datagrams. IPv4 only: a program asking for IPv6 is told it isn't
//! there, and falls back to IPv4. Sockets for programs on this computer
//! (AF_UNIX: named by files, or pairs) are in unix.rs; the calls come here
//! first.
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

use crate::sync::Mutex;
use super::signals::{self, SIGPIPE};
use super::unix::{self, UnixSocket};
use super::{EAGAIN, EBADF, EINTR, EINVAL, EPIPE, ERESTART, Errno, USER_ID, errno, get, processes, put};
use crate::files::{self, OpenFile, Shared};
use crate::net::{self, Ip, tcp};
use crate::process::Process;
use crate::scheduler;
use crate::syscall::check_user_memory;
use crate::usercopy;

pub const AF_UNIX: u64 = 1;
const AF_INET: u64 = 2;
const SOCK_STREAM: u64 = 1;
const SOCK_DGRAM: u64 = 2;
const SOCK_NONBLOCK: u64 = 0o4000;
const SOCK_CLOEXEC: u64 = 0o2000000;
const MSG_PEEK: u64 = 0x2;
const MSG_CTRUNC: u32 = 0x8;
const MSG_TRUNC: u64 = 0x20;
const MSG_DONTWAIT: u64 = 0x40;
const MSG_NOSIGNAL: u64 = 0x4000;
const MSG_CMSG_CLOEXEC: u64 = 0x4000_0000;
const SCM_RIGHTS: u32 = 1;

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
    /// For programs on this computer (AF_UNIX): see unix.rs.
    Unix(Arc<UnixSocket>),
}

impl Socket {
    /// It, if it's for programs on this computer.
    fn unix(&self) -> Option<Arc<UnixSocket>> {
        match &*self.state.lock() {
            State::Unix(socket) => Some(socket.clone()),
            _ => None,
        }
    }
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

/// `socket`: a new socket of `domain` (IPv4: `kind` stream for TCP,
/// datagram for UDP; or AF_UNIX).
pub fn socket(process: &Process, domain: u64, kind: u64, protocol: u64) -> Result<u64, Errno> {
    if domain == AF_UNIX {
        if protocol != 0 && protocol != AF_UNIX {
            return Err(EPROTONOSUPPORT);
        }
        let socket = unix::new(unix::Kind::of(kind).ok_or(EINVAL)?);
        return add(process, State::Unix(socket), kind);
    }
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

/// `socketpair`: two sockets connected to each other (each one's sends
/// the other's to receive), put at `address`.
pub fn socketpair(process: &Process, slot: usize, domain: u64, kind: u64, address: u64) -> Result<u64, Errno> {
    if domain != AF_UNIX {
        return Err(EOPNOTSUPP);
    }
    let (one, other) = unix::pair(unix::Kind::of(kind).ok_or(EINVAL)?, processes::entry(slot).pid);
    let first = add(process, State::Unix(one), kind)?;
    let second = match add(process, State::Unix(other), kind) {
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

/// Puts an address and port for the program at `address` (see
/// `write_record`).
fn write_address(address: u64, len_at: u64, (ip, port): (Ip, u16)) -> Result<(), Errno> {
    let mut record = [0u8; 16];
    record[0..2].copy_from_slice(&(AF_INET as u16).to_le_bytes());
    record[2..4].copy_from_slice(&port.to_be_bytes());
    record[4..8].copy_from_slice(&ip);
    write_record(address, len_at, &record)
}

/// Puts an address for the program at `address`, as much as it has room
/// for (the room at `len_at`, where the full length goes).
fn write_record(address: u64, len_at: u64, record: &[u8]) -> Result<(), Errno> {
    if address == 0 || len_at == 0 {
        return Ok(());
    }
    let room: u32 = get(len_at)?;
    let count = (room as usize).min(record.len());
    if count > 0 {
        usercopy::write(address, &record[..count]).map_err(errno)?;
    }
    put(len_at, &(record.len() as u32))
}

/// Puts who a Unix socket's message came from for the program: its name,
/// or none (length 0).
fn write_sender(address: u64, len_at: u64, from: &[u8]) -> Result<(), Errno> {
    if from.is_empty() {
        return if address != 0 && len_at != 0 { put(len_at, &0u32) } else { Ok(()) };
    }
    write_record(address, len_at, &unix::address_of(from))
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
    if let Some(unix) = socket.unix() {
        return unix::bind(process, &unix, address, len);
    }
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
pub fn listen(process: &Process, slot: usize, fd: u64, backlog: u64) -> Result<u64, Errno> {
    let (socket, _) = socket_of(process, fd)?;
    if let Some(unix) = socket.unix() {
        return unix::listen(&unix, backlog, processes::entry(slot).pid);
    }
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
    if let Some(unix) = socket.unix() {
        let new = unix::accept(&unix, slot, nonblocking)?;
        let peer = unix::name(&new, true).unwrap_or_default();
        let fd = add(process, State::Unix(new), flags)?;
        write_record(address, len_at, &unix::address_of(&peer))?;
        return Ok(fd);
    }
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
    if let Some(unix) = socket.unix() {
        return unix::connect(process, &unix, slot, address, len, nonblocking);
    }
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
        State::Unix(_) => Err(EINVAL),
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
    if let Some(unix) = socket.unix() {
        // (Files passed with what's read are closed: `read` can't take them.)
        return unix::receive(&unix, slot, buffer, nonblocking, false).map(|got| got.count as u64);
    }
    receive(socket, slot, buffer, nonblocking, 0).map(|(n, _)| n as u64)
}

/// A socket's `write`.
pub fn write(socket: &Socket, slot: usize, data: &[u8], nonblocking: bool) -> Result<u64, Errno> {
    if let Some(unix) = socket.unix() {
        return unix::send(&unix, slot, data, Vec::new(), None, nonblocking, false);
    }
    send(socket, slot, data, None, nonblocking, 0)
}

/// The Unix socket a program names at `address` (`len` bytes), if any.
fn unix_target(process: &Process, address: u64, len: u64) -> Result<Option<Arc<UnixSocket>>, Errno> {
    if address == 0 || len == 0 {
        return Ok(None);
    }
    unix::find(process, &unix::read_name(address, len)?).map(Some)
}

/// `sendto`: `len` bytes at `buffer` (to the address at `address`, if
/// given).
#[allow(clippy::too_many_arguments)]
pub fn sendto(process: &Process, slot: usize, fd: u64, buffer: u64, len: u64, flags: u64, address: u64, address_len: u64) -> Result<u64, Errno> {
    let (socket, nonblocking) = socket_of(process, fd)?;
    let data = &usercopy::vec(buffer, len.min(1 << 20)).map_err(errno)?[..];
    if let Some(unix) = socket.unix() {
        let to = unix_target(process, address, address_len)?;
        return unix::send(&unix, slot, data, Vec::new(), to, nonblocking || flags & MSG_DONTWAIT != 0, flags & MSG_NOSIGNAL != 0);
    }
    let to = if address != 0 { Some(read_address(address, address_len)?) } else { None };
    send(&socket, slot, data, to, nonblocking, flags)
}

/// `recvfrom`: into `len` bytes at `buffer`; who it came from at
/// `address`.
#[allow(clippy::too_many_arguments)]
pub fn recvfrom(process: &Process, slot: usize, fd: u64, buffer: u64, len: u64, flags: u64, address: u64, len_at: u64) -> Result<u64, Errno> {
    let (socket, nonblocking) = socket_of(process, fd)?;
    // Received here, then copied (see `usercopy`).
    let (to, len) = (buffer, len.min(1 << 20));
    check_user_memory(to, len, true).map_err(errno)?;
    let mut buffer = vec![0u8; len as usize];
    if let Some(unix) = socket.unix() {
        let got = unix::receive(&unix, slot, &mut buffer, nonblocking || flags & MSG_DONTWAIT != 0, flags & MSG_PEEK != 0)?;
        usercopy::write(to, &buffer[..got.count.min(buffer.len())]).map_err(errno)?;
        write_sender(address, len_at, &got.from)?;
        return Ok(if flags & MSG_TRUNC != 0 { got.whole } else { got.count } as u64);
    }
    let (count, from) = receive(&socket, slot, &mut buffer, nonblocking, flags)?;
    usercopy::write(to, &buffer[..count.min(buffer.len())]).map_err(errno)?;
    if let Some(from) = from {
        write_address(address, len_at, from)?;
    }
    Ok(count as u64)
}

/// A `msghdr`'s parts: where the address is and its length, the pieces of
/// memory (`iovec`s: where each is and how long), and where the control
/// messages are and their length.
struct Header {
    name: u64,
    name_len: u64,
    pieces: Vec<(u64, u64)>,
    control: u64,
    control_len: u64,
}

fn message(at: u64) -> Result<Header, Errno> {
    let header: [u64; 7] = get(at)?;
    let (iov, count) = (header[2], header[3]);
    if count > 1024 {
        return Err(EMSGSIZE);
    }
    let pieces = (0..count).map(|i| get::<[u64; 2]>(iov + i * 16).map(|[base, len]| (base, len))).collect::<Result<Vec<_>, _>>()?;
    Ok(Header { name: header[0], name_len: header[1] & 0xFFFF_FFFF, pieces, control: header[4], control_len: header[5] })
}

/// The open files a message's control messages pass (SCM_RIGHTS: their
/// descriptors), for a Unix socket.
fn passed_files(process: &Process, control: u64, len: u64) -> Result<Vec<Shared>, Errno> {
    let mut descriptors = Vec::new();
    let mut at = 0;
    while control != 0 && at + 16 <= len {
        let size: u64 = get(control + at)?;
        let (level, kind): (u32, u32) = (get(control + at + 8)?, get(control + at + 12)?);
        if size < 16 || at + size > len {
            return Err(EINVAL);
        }
        if level == SOL_SOCKET as u32 && kind == SCM_RIGHTS {
            let count = (size - 16) / 4;
            if descriptors.len() as u64 + count > unix::MAX_FILES as u64 {
                return Err(EINVAL);
            }
            for i in 0..count {
                descriptors.push(get::<i32>(control + at + 16 + i * 4)?);
            }
        }
        at += size.next_multiple_of(8);
    }
    let files = process.files.lock();
    descriptors.into_iter().map(|fd| if fd < 0 { Err(EBADF) } else { files.get(fd as u64).map_err(|_| EBADF) }).collect()
}

/// Gives the process files passed with a message: new descriptors for
/// them, in a control message at `control` (SCM_RIGHTS), as many as there's
/// room for (MSG_CTRUNC in `flags` if not all: the rest are closed).
/// Returns how much of the room it used.
fn take_files(process: &Process, control: u64, room: u64, mut files: Vec<Shared>, close_on_exec: bool, flags: &mut u32) -> Result<u64, Errno> {
    if files.is_empty() {
        return Ok(0);
    }
    let fit = if control != 0 && room >= 16 { ((room - 16) / 4) as usize } else { 0 };
    if fit < files.len() {
        *flags |= MSG_CTRUNC;
    }
    let left_out = files.split_off(fit.min(files.len()));
    drop(left_out);
    if files.is_empty() {
        return Ok(0);
    }
    let mut descriptors = Vec::with_capacity(files.len());
    let mut no_room = Vec::new();
    {
        let mut table = process.files.lock();
        for file in files {
            match table.add_shared(file.clone(), 0) {
                Ok(fd) => {
                    table.set_close_on_exec(fd, close_on_exec);
                    descriptors.push(fd as i32);
                }
                Err(_) => no_room.push(file),
            }
        }
    }
    if !no_room.is_empty() {
        *flags |= MSG_CTRUNC;
    }
    drop(no_room);
    let size = 16 + 4 * descriptors.len() as u64;
    put(control, &size)?;
    put(control + 8, &[SOL_SOCKET as u32, SCM_RIGHTS])?;
    for (i, fd) in descriptors.iter().enumerate() {
        put(control + 16 + i as u64 * 4, fd)?;
    }
    Ok(size.next_multiple_of(8).min(room))
}

/// `sendmsg`: the pieces, together, as one `sendto` (with the files its
/// control messages pass, on a Unix socket).
pub fn sendmsg(process: &Process, slot: usize, fd: u64, at: u64, flags: u64) -> Result<u64, Errno> {
    let (socket, nonblocking) = socket_of(process, fd)?;
    let header = message(at)?;
    let mut data = Vec::new();
    for &(base, len) in &header.pieces {
        if data.len() as u64 + len > 1 << 20 {
            return Err(EMSGSIZE);
        }
        let start = data.len();
        data.resize(start + len as usize, 0);
        usercopy::read(base, &mut data[start..]).map_err(errno)?;
    }
    if let Some(unix) = socket.unix() {
        let files = passed_files(process, header.control, header.control_len)?;
        let to = unix_target(process, header.name, header.name_len)?;
        return unix::send(&unix, slot, &data, files, to, nonblocking || flags & MSG_DONTWAIT != 0, flags & MSG_NOSIGNAL != 0);
    }
    let to = if header.name != 0 { Some(read_address(header.name, header.name_len)?) } else { None };
    send(&socket, slot, &data, to, nonblocking, flags)
}

/// Spreads what was received over the pieces.
fn scatter(pieces: &[(u64, u64)], data: &[u8]) -> Result<(), Errno> {
    let mut done = 0;
    for &(base, len) in pieces {
        let take = (len as usize).min(data.len() - done);
        if take == 0 {
            break;
        }
        usercopy::write(base, &data[done..done + take]).map_err(errno)?;
        done += take;
    }
    Ok(())
}

/// `recvmsg`: one `recvfrom`, spread over the pieces (and, on a Unix
/// socket, the files passed with it).
pub fn recvmsg(process: &Process, slot: usize, fd: u64, at: u64, flags: u64) -> Result<u64, Errno> {
    let (socket, nonblocking) = socket_of(process, fd)?;
    let header = message(at)?;
    let total: u64 = header.pieces.iter().map(|&(_, len)| len).sum::<u64>().min(1 << 20);
    let mut buffer = vec![0u8; total as usize];
    if let Some(unix) = socket.unix() {
        let got = unix::receive(&unix, slot, &mut buffer, nonblocking || flags & MSG_DONTWAIT != 0, flags & MSG_PEEK != 0)?;
        scatter(&header.pieces, &buffer[..got.count])?;
        // (msg_namelen is the second word.)
        if header.name != 0 {
            write_sender(header.name, at + 8, &got.from)?;
        }
        let mut out = if got.whole > got.count { MSG_TRUNC as u32 } else { 0 };
        let used = take_files(process, header.control, header.control_len, got.files, flags & MSG_CMSG_CLOEXEC != 0, &mut out)?;
        put(at + 40, &used)?;
        put(at + 48, &out)?;
        return Ok(if flags & MSG_TRUNC != 0 { got.whole } else { got.count } as u64);
    }
    let (count, from) = receive(&socket, slot, &mut buffer, nonblocking, flags)?;
    scatter(&header.pieces, &buffer[..count.min(buffer.len())])?;
    if let Some(from) = from {
        write_address(header.name, at + 8, from)?;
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
    if let Some(unix) = socket.unix() {
        return unix::shutdown(&unix, how);
    }
    let mut state = socket.state.lock();
    match &mut *state {
        State::Tcp { id, .. } => {
            if how != 0 {
                tcp::shut(*id);
            }
            Ok(0)
        }
        _ => Err(ENOTCONN),
    }
}

/// `getsockname` (`peer` false) and `getpeername` (true).
pub fn name(process: &Process, fd: u64, address: u64, len_at: u64, peer: bool) -> Result<u64, Errno> {
    let (socket, _) = socket_of(process, fd)?;
    if let Some(unix) = socket.unix() {
        let name = unix::name(&unix, peer)?;
        write_record(address, len_at, &unix::address_of(&name))?;
        return Ok(0);
    }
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
const SO_PASSCRED: u64 = 16;
const SO_PEERCRED: u64 = 17;
const SO_ACCEPTCONN: u64 = 30;
const SO_PROTOCOL: u64 = 38;
const SO_DOMAIN: u64 = 39;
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
/// why), whether it's listening, its buffers' sizes, who's at the other
/// end of a Unix socket.
pub fn getsockopt(process: &Process, fd: u64, level: u64, option: u64, value: u64, len_at: u64) -> Result<u64, Errno> {
    let (socket, _) = socket_of(process, fd)?;
    if (level, option) == (SOL_SOCKET, SO_PEERCRED) {
        // `struct ucred`: the process, its user and group (none: -1).
        let pid = socket.unix().and_then(|unix| unix::peer_pid(&unix));
        let credentials = match pid {
            Some(pid) => [pid, USER_ID as u32, USER_ID as u32],
            None => [0, u32::MAX, u32::MAX],
        };
        let mut bytes = [0u8; 12];
        for (to, word) in bytes.as_chunks_mut::<4>().0.iter_mut().zip(credentials) {
            *to = word.to_le_bytes();
        }
        write_record(value, len_at, &bytes)?;
        return Ok(0);
    }
    // Those that are records, not numbers: a linger (off) and the
    // timeouts for sending and receiving (none).
    const SO_LINGER: u64 = 13;
    const SO_RCVTIMEO: u64 = 20;
    const SO_SNDTIMEO: u64 = 21;
    match (level, option) {
        (SOL_SOCKET, SO_LINGER) => return write_record(value, len_at, &[0u8; 8]).map(|()| 0),
        (SOL_SOCKET, SO_RCVTIMEO | SO_SNDTIMEO) => return write_record(value, len_at, &[0u8; 16]).map(|()| 0),
        _ => {}
    }
    let state = socket.state.lock();
    let answer: u32 = match (level, option) {
        (SOL_SOCKET, SO_TYPE) => match &*state {
            State::Unix(unix) => unix.kind.number(),
            State::New { stream: false, .. } | State::Udp { .. } => SOCK_DGRAM as u32,
            _ => SOCK_STREAM as u32,
        },
        (SOL_SOCKET, SO_DOMAIN) => if matches!(*state, State::Unix(_)) { AF_UNIX as u32 } else { AF_INET as u32 },
        (SOL_SOCKET, SO_PROTOCOL) => match &*state {
            State::Unix(_) => 0,
            State::New { stream: false, .. } | State::Udp { .. } => 17,
            _ => 6,
        },
        (SOL_SOCKET, SO_PASSCRED) => 0,
        (SOL_SOCKET, SO_ERROR) => match *state {
            State::Tcp { id, .. } => match tcp::ready(id).status {
                tcp::Status::Failed { refused: true } => ECONNREFUSED as u32,
                tcp::Status::Failed { refused: false } => ETIMEDOUT as u32,
                _ => 0,
            },
            _ => 0,
        },
        (SOL_SOCKET, SO_ACCEPTCONN) => match &*state {
            State::Unix(unix) => unix::is_listening(unix) as u32,
            other => matches!(other, State::Listening { .. }) as u32,
        },
        (SOL_SOCKET, SO_SNDBUF | SO_RCVBUF) => 256 * 1024,
        // SO_RCVLOWAT, SO_SNDLOWAT
        (SOL_SOCKET, 18 | 19) => 1,
        // Switches that are off, and numbers that are 0: SO_DEBUG,
        // SO_REUSEADDR, SO_DONTROUTE, SO_BROADCAST, SO_KEEPALIVE,
        // SO_OOBINLINE, SO_NO_CHECK, SO_PRIORITY, SO_REUSEPORT,
        // SO_TIMESTAMP, SO_PASSSEC, SO_MARK, SO_RXQ_OVFL, SO_BUSY_POLL.
        (SOL_SOCKET, 1 | 2 | 5 | 6 | 9 | 10 | 11 | 12 | 15 | 29 | 34 | 36 | 40 | 46) => 0,
        (IPPROTO_TCP, TCP_NODELAY) => 1,
        (IPPROTO_TCP | 0, _) => 0,
        // Others Genesis doesn't have (SO_PEERPIDFD, a descriptor for the
        // process at the other end, say): said so, as an older Linux does.
        // (Answering 0 there handed out descriptor 0, which zbus then
        // closed: a GTK program's own files went with it.)
        _ => return Err(ENOPROTOOPT),
    };
    drop(state);
    let room: u32 = get(len_at)?;
    let bytes = answer.to_le_bytes();
    let count = (room as usize).min(4);
    usercopy::write(value, &bytes[..count]).map_err(errno)?;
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
        State::Unix(unix) => unix::readiness(unix),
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
        State::Unix(unix) => unix::watch(unix),
        State::New { .. } => {}
    }
}

/// What's waiting to be read (`FIONREAD`).
pub fn available(socket: &Socket) -> usize {
    match &*socket.state.lock() {
        State::Tcp { id, .. } => tcp::ready(*id).available,
        State::Udp { port, .. } => net::with(|net| net.udp_waiting(*port)).flatten().unwrap_or(0),
        State::Unix(unix) => unix::available(unix),
        _ => 0,
    }
}

/// What /etc/resolv.conf says to a Linux program: the name server the
/// network gave Genesis (as Windows' Linux does). `None` without a network.
pub fn resolv_conf() -> Option<String> {
    let dns = net::with(|net| net.config.map(|config| config.dns)).flatten()?;
    Some(format!("# Written by Genesis: the network's name server.\nnameserver {}\n", net::ip_text(&dns)))
}
