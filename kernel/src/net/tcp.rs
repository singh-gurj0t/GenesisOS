//! TCP: reliable, ordered connections, as a client. Enough to talk to a
//! web server: the three-way handshake, sending with retransmission when
//! acknowledgements don't come, receiving in order, and closing.
//!
//! It's kept simple: what we send that's lost is resent from the first
//! unacknowledged byte on ("go back N"). What arrives after a gap (a lost
//! or late segment) is kept, up to `AHEAD_LIMIT`, until the gap is filled,
//! rather than dropped: with several connections at once, a burst can
//! overflow the network card's ring, and throwing away everything after
//! one lost packet would make the sender resend a whole window, slowly. A
//! segment sent again that overlaps what's in already gives its new part.

use alloc::collections::VecDeque;
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use super::{Ip, Net, TCP, checksum, pseudo_header, resolve, wait_for, with};
use crate::interrupts;

const FIN: u8 = 0x01;
const SYN: u8 = 0x02;
const RST: u8 = 0x04;
const PSH: u8 = 0x08;
const ACK: u8 = 0x10;
/// The most we put in one segment (fits a 1500-byte Ethernet frame).
const MSS: usize = 1460;
/// The most the window can say (without window scaling).
const WINDOW: usize = 65535;
/// How much of what's arrived is kept until it's read, unless a connection
/// says otherwise (`set_receive_limit`); the window we advertise shrinks
/// as it fills, so the sender waits rather than having data dropped.
const RECEIVE_LIMIT: usize = 4 << 20;
/// Reading frees room: if the window had shrunk below this, say so.
const WINDOW_UPDATE: usize = 8 * MSS;
/// The most kept of what arrived after a gap.
const AHEAD_LIMIT: usize = 256 * 1024;
const MAX_RETRIES: u32 = 8;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum State {
    SynSent,
    Established,
    Closed,
}

pub struct Connection {
    pub id: u32,
    local_port: u16,
    remote: Ip,
    remote_port: u16,
    state: State,
    /// The first byte not yet acknowledged, the next to send, and the next
    /// we expect to receive.
    unacknowledged: u32,
    next: u32,
    expected: u32,
    /// Bytes from `unacknowledged` on: sent and waiting for an
    /// acknowledgement, then not yet sent.
    outgoing: Vec<u8>,
    /// The program has finished sending: a FIN follows the data.
    closing: bool,
    fin_sent: bool,
    received: VecDeque<u8>,
    peer_closed: bool,
    reset: bool,
    peer_window: usize,
    retransmit_at: Option<u64>,
    retries: u32,
    /// The most of `received` kept until it's read.
    receive_limit: usize,
    /// Segments that came after a gap: (their first byte's sequence
    /// number, their bytes), kept until the gap fills.
    ahead: Vec<(u32, Vec<u8>)>,
}

impl Connection {
    pub fn local_port(&self) -> u16 {
        self.local_port
    }

    /// The room left for what arrives, which the window advertises.
    fn window(&self) -> usize {
        self.receive_limit.saturating_sub(self.received.len()).min(WINDOW)
    }

    /// One line for the `firewall` command.
    pub fn describe(&self) -> String {
        let state = match self.state {
            State::SynSent => "connecting",
            State::Established => "connected",
            State::Closed => "closed",
        };
        format!("TCP {}  {state} to {}:{} (Genesis opened it)", self.local_port, super::ip_text(&self.remote), self.remote_port)
    }
}

fn be16(data: &[u8], at: usize) -> u16 {
    u16::from_be_bytes([data[at], data[at + 1]])
}

fn be32(data: &[u8], at: usize) -> u32 {
    u32::from_be_bytes([data[at], data[at + 1], data[at + 2], data[at + 3]])
}

/// Builds a segment and sends it.
fn send_segment(net: &mut Net, index: usize, flags: u8, sequence: u32, payload: &[u8]) {
    let c = &net.tcp[index];
    let options: &[u8] = if flags & SYN != 0 { &[2, 4, (MSS >> 8) as u8, MSS as u8] } else { &[] };
    let header = 20 + options.len();
    let mut segment = Vec::with_capacity(header + payload.len());
    segment.extend_from_slice(&c.local_port.to_be_bytes());
    segment.extend_from_slice(&c.remote_port.to_be_bytes());
    segment.extend_from_slice(&sequence.to_be_bytes());
    segment.extend_from_slice(&(if flags & ACK != 0 { c.expected } else { 0 }).to_be_bytes());
    segment.push(((header / 4) as u8) << 4);
    segment.push(flags);
    segment.extend_from_slice(&(c.window() as u16).to_be_bytes());
    segment.extend_from_slice(&[0, 0, 0, 0]);
    segment.extend_from_slice(options);
    segment.extend_from_slice(payload);
    let remote = c.remote;

    let sum = checksum(&segment, pseudo_header(net.ip(), remote, TCP, segment.len()));
    segment[16..18].copy_from_slice(&sum.to_be_bytes());
    net.send_ip(remote, TCP, &segment);
}

/// Sends whatever new data the peer has room for, then the FIN once all
/// the data is out.
fn push(net: &mut Net, index: usize) {
    loop {
        let c = &net.tcp[index];
        if c.state != State::Established {
            return;
        }
        let in_flight = c.next.wrapping_sub(c.unacknowledged) as usize;
        let sent_data = in_flight.saturating_sub(c.fin_sent as usize).min(c.outgoing.len());
        let room = c.peer_window.saturating_sub(in_flight);
        let unsent = c.outgoing.len() - sent_data;
        if unsent > 0 && room > 0 {
            let count = unsent.min(room).min(MSS);
            let chunk = c.outgoing[sent_data..sent_data + count].to_vec();
            let sequence = c.next;
            send_segment(net, index, ACK | PSH, sequence, &chunk);
            let c = &mut net.tcp[index];
            c.next = c.next.wrapping_add(count as u32);
            c.retransmit_at.get_or_insert(interrupts::ticks() + interrupts::TIMER_HZ / 2);
            continue;
        }
        if unsent == 0 && c.closing && !c.fin_sent {
            let sequence = c.next;
            send_segment(net, index, ACK | FIN, sequence, &[]);
            let c = &mut net.tcp[index];
            c.next = c.next.wrapping_add(1);
            c.fin_sent = true;
            c.retransmit_at.get_or_insert(interrupts::ticks() + interrupts::TIMER_HZ / 2);
        }
        return;
    }
}

/// A segment for us.
pub fn handle(net: &mut Net, source: Ip, destination: Ip, segment: &[u8]) {
    if segment.len() < 20 || checksum(segment, pseudo_header(source, destination, TCP, segment.len())) != 0 {
        return;
    }
    let (from_port, to_port) = (be16(segment, 0), be16(segment, 2));
    let (sequence, acknowledged) = (be32(segment, 4), be32(segment, 8));
    let offset = (segment[12] >> 4) as usize * 4;
    if offset < 20 || offset > segment.len() {
        return;
    }
    let (flags, window) = (segment[13], be16(segment, 14) as usize);
    let payload = &segment[offset..];
    // Only segments on connections Genesis opened get in (the firewall):
    // nothing can connect to it, and it doesn't answer, not even "closed".
    let Some(index) = net.tcp.iter().position(|c| c.local_port == to_port && c.remote == source && c.remote_port == from_port) else {
        net.firewall.blocked.tcp += 1;
        return;
    };
    let c = &mut net.tcp[index];
    if flags & RST != 0 {
        // A reset counts only if it's exactly where the connection is, so
        // someone who merely knows the addresses and ports can't cut it off
        // with a forged one.
        let genuine = match c.state {
            State::SynSent => flags & ACK != 0 && acknowledged == c.next,
            State::Established => sequence == c.expected,
            State::Closed => false,
        };
        if genuine {
            (c.reset, c.state) = (true, State::Closed);
        } else {
            net.firewall.blocked.tcp += 1;
        }
        return;
    }
    match c.state {
        State::SynSent => {
            if flags & (SYN | ACK) == SYN | ACK && acknowledged == c.next {
                c.peer_window = window.max(1);
                c.expected = sequence.wrapping_add(1);
                c.unacknowledged = acknowledged;
                (c.state, c.retransmit_at, c.retries) = (State::Established, None, 0);
                let next = c.next;
                send_segment(net, index, ACK, next, &[]);
                push(net, index);
            }
        }
        State::Established => {
            let mut answer = false;
            if flags & ACK != 0 {
                let advance = acknowledged.wrapping_sub(c.unacknowledged);
                let in_flight = c.next.wrapping_sub(c.unacknowledged);
                // Only a believable segment (acknowledging what we sent, or
                // exactly where we are) may change how much we can send.
                if (advance > 0 && advance <= in_flight) || (advance == 0 && sequence == c.expected) {
                    c.peer_window = window.max(1);
                }
                if advance > 0 && advance <= in_flight {
                    let data = (advance as usize).min(c.outgoing.len());
                    c.outgoing.drain(..data);
                    c.unacknowledged = acknowledged;
                    c.retries = 0;
                    c.retransmit_at = (c.unacknowledged != c.next).then(|| interrupts::ticks() + interrupts::TIMER_HZ / 2);
                }
            }
            if !payload.is_empty() {
                take_in(c, sequence, payload);
                answer = true; // in order or not, say where we are
            }
            if flags & FIN != 0 && sequence.wrapping_add(payload.len() as u32) == c.expected {
                c.expected = c.expected.wrapping_add(1);
                c.peer_closed = true;
                answer = true;
            }
            if answer {
                let next = c.next;
                send_segment(net, index, ACK, next, &[]);
            }
            let c = &net.tcp[index];
            if c.peer_closed && c.fin_sent && c.unacknowledged == c.next {
                net.tcp[index].state = State::Closed;
            }
            push(net, index);
        }
        State::Closed => {}
    }
}

/// How far `sequence` is past `from` (negative: before it), in the
/// sequence numbers' wrapping arithmetic.
fn distance(from: u32, sequence: u32) -> i64 {
    sequence.wrapping_sub(from) as i32 as i64
}

/// Takes in a segment's payload: what follows on from what's expected goes
/// into `received` (the part that's new, if it overlaps what's in), with
/// any kept segments that then follow on; one that comes after a gap is
/// kept for later, within the window and `AHEAD_LIMIT`.
fn take_in(c: &mut Connection, sequence: u32, payload: &[u8]) {
    let offset = distance(c.expected, sequence);
    if offset > 0 {
        let fits = offset as usize + payload.len() <= c.window().max(MSS);
        let kept: usize = c.ahead.iter().map(|(_, data)| data.len()).sum();
        if fits && kept + payload.len() <= AHEAD_LIMIT && !c.ahead.iter().any(|(seq, data)| *seq == sequence && data.len() >= payload.len()) {
            c.ahead.retain(|(seq, _)| *seq != sequence);
            c.ahead.push((sequence, payload.to_vec()));
        }
        return;
    }
    append(c, -offset as usize, payload);
    // Kept segments that now follow on (or overlap): in, in order.
    loop {
        let expected = c.expected;
        let next = c.ahead.iter().position(|(seq, _)| distance(expected, *seq) <= 0);
        let Some(at) = next else { break };
        let (seq, data) = c.ahead.swap_remove(at);
        append(c, -distance(expected, seq) as usize, &data);
    }
    // (Any wholly behind now are of no use.)
    let expected = c.expected;
    c.ahead.retain(|(seq, data)| distance(expected, seq.wrapping_add(data.len() as u32)) > 0);
}

/// Adds `payload` past its first `skip` bytes (those in already), as far as
/// there's room.
fn append(c: &mut Connection, skip: usize, payload: &[u8]) {
    if skip >= payload.len() {
        return;
    }
    let new = &payload[skip..];
    let room = c.receive_limit.saturating_sub(c.received.len());
    let take = new.len().min(room);
    c.received.extend(&new[..take]);
    c.expected = c.expected.wrapping_add(take as u32);
}

/// Resends what hasn't been acknowledged in time.
pub fn tick(net: &mut Net) {
    let now = interrupts::ticks();
    for index in 0..net.tcp.len() {
        let c = &mut net.tcp[index];
        if c.state == State::Closed || c.retransmit_at.is_none_or(|at| now < at) {
            continue;
        }
        c.retries += 1;
        if c.retries > MAX_RETRIES {
            (c.state, c.reset) = (State::Closed, true);
            continue;
        }
        // Wait twice as long each time.
        c.retransmit_at = Some(now + (interrupts::TIMER_HZ / 2 << c.retries.min(5)));
        match c.state {
            State::SynSent => {
                let sequence = c.unacknowledged;
                send_segment(net, index, SYN, sequence, &[]);
            }
            _ => {
                // Go back to the first unacknowledged byte.
                c.next = c.unacknowledged;
                c.fin_sent = false;
                push(net, index);
            }
        }
    }
}

/// Opens a connection to `remote`'s `port`. Returns its id.
pub fn connect(remote: Ip, port: u16) -> Result<u32, &'static str> {
    super::wait_for_address(4000).ok_or("there's no network connection (no address from DHCP)")?;
    let id = with(|net| {
        let id = crate::random::next() as u32;
        let start = crate::random::secure_u64() as u32;
        let local_port = net.free_port();
        net.tcp.push(Connection {
            id,
            local_port,
            remote,
            remote_port: port,
            state: State::SynSent,
            unacknowledged: start,
            next: start.wrapping_add(1),
            expected: 0,
            outgoing: Vec::new(),
            closing: false,
            fin_sent: false,
            received: VecDeque::new(),
            peer_closed: false,
            reset: false,
            peer_window: MSS,
            retransmit_at: Some(interrupts::ticks() + interrupts::TIMER_HZ),
            retries: 0,
            receive_limit: RECEIVE_LIMIT,
            ahead: Vec::new(),
        });
        let index = net.tcp.len() - 1;
        send_segment(net, index, SYN, start, &[]);
        id
    })
    .ok_or("there's no network card")?;
    let state = wait_for(8000, |net| {
        let c = net.tcp.iter().find(|c| c.id == id)?;
        (c.state != State::SynSent).then_some(c.state)
    });
    match state {
        Some(State::Established) => Ok(id),
        _ => {
            release(id);
            Err("the connection was refused or timed out")
        }
    }
}

/// Queues `data` to send.
pub fn send(id: u32, data: &[u8]) -> Result<(), &'static str> {
    with(|net| {
        let index = net.tcp.iter().position(|c| c.id == id).ok_or("the connection is gone")?;
        if net.tcp[index].state != State::Established {
            return Err("the connection is closed");
        }
        net.tcp[index].outgoing.extend_from_slice(data);
        push(net, index);
        Ok(())
    })
    .ok_or("there's no network card")?
}

/// Says we've finished sending.
pub fn finish(id: u32) {
    with(|net| {
        if let Some(index) = net.tcp.iter().position(|c| c.id == id) {
            net.tcp[index].closing = true;
            push(net, index);
        }
    });
}

/// Takes what's arrived. `None` once the other end has closed and
/// everything's been read (or the connection broke).
pub fn receive(id: u32, ms: u64) -> Option<Vec<u8>> {
    wait_for(ms, |net| {
        let Some(c) = net.tcp.iter_mut().find(|c| c.id == id) else { return Some(None) };
        if !c.received.is_empty() {
            return Some(Some(c.received.drain(..).collect()));
        }
        (c.peer_closed || c.reset || c.state == State::Closed).then_some(None)
    })
    .flatten()
}

/// Takes up to `max` bytes of what's arrived, waiting up to `ms`
/// milliseconds for some. `Ok` with nothing if none came in time (or the
/// program is being ended); `Err` once the other end has closed and
/// everything's been read, or the connection broke. If the window had
/// nearly closed, tells the other end there's room again.
pub fn receive_up_to(id: u32, max: usize, ms: u64) -> Result<Vec<u8>, ()> {
    wait_for(ms, |net| {
        let Some(index) = net.tcp.iter().position(|c| c.id == id) else { return Some(Err(())) };
        let c = &mut net.tcp[index];
        if !c.received.is_empty() {
            let window_before = c.window();
            let data: Vec<u8> = c.received.drain(..c.received.len().min(max)).collect();
            if window_before < WINDOW_UPDATE && c.state == State::Established {
                let next = c.next;
                send_segment(net, index, ACK, next, &[]);
            }
            return Some(Ok(data));
        }
        (c.peer_closed || c.reset || c.state == State::Closed).then_some(Err(()))
    })
    .unwrap_or(Ok(Vec::new()))
}

/// Sets how much of what arrives on connection `id` is kept until it's
/// read (the window shrinks to match).
pub fn set_receive_limit(id: u32, bytes: usize) {
    with(|net| {
        if let Some(c) = net.tcp.iter_mut().find(|c| c.id == id) {
            c.receive_limit = bytes.max(WINDOW);
        }
    });
}

/// Whether connection `id`, kept open between requests, can carry
/// another: still open both ways, with nothing unexpected waiting on it.
pub fn reusable(id: u32) -> bool {
    with(|net| {
        net.tcp.iter().find(|c| c.id == id).is_some_and(|c| {
            c.state == State::Established && !c.peer_closed && !c.reset && !c.closing && c.received.is_empty()
        })
    })
    .unwrap_or(false)
}

/// Forgets the connection.
pub fn release(id: u32) {
    with(|net| net.tcp.retain(|c| c.id != id));
}

/// The most of a response kept.
const MAX_RESPONSE: usize = 8 << 20;

/// Fetches `url` (http:// or https://) and returns the whole response,
/// headers and all.
pub fn http_get(url: &str) -> Result<Vec<u8>, String> {
    fetch(url).map(|fetched| fetched.response)
}

/// What a fetch brought back: the whole response, headers and all, and how
/// the connection was secured ("TLS 1.3, ChaCha20-Poly1305"), if it was.
pub struct Fetched {
    pub response: Vec<u8>,
    pub security: Option<String>,
}

/// The most a compressed page is unpacked to.
const MAX_PLAIN: usize = 24 << 20;

/// The longest Cookie header a program may send, and the most other
/// headers.
const MAX_COOKIE: usize = 8192;
const MAX_HEADERS: usize = 40;

/// The methods a request may use.
const METHODS: &[&str] = &["GET", "HEAD", "POST", "PUT", "PATCH", "DELETE", "OPTIONS"];

/// Headers Genesis writes itself, which a program can't add.
const OWN_HEADERS: &[&str] = &["host", "content-length", "connection", "transfer-encoding", "accept-encoding", "cookie", "keep-alive", "te", "trailer", "upgrade", "expect", "proxy-connection"];

/// Whether `name` can be a header's name (a token).
fn header_name(name: &str) -> bool {
    !name.is_empty() && name.len() <= 100 && name.bytes().all(|b| b.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&b))
}

/// Fetches `url` (http:// or https://). Lines may follow the address:
///
/// - a form's answer (it's then sent, a POST, rather than just asked for);
/// - "Cookie: ..." to send the site's cookies back;
/// - "Method: PUT" (GET, HEAD, POST, PUT, PATCH, DELETE or OPTIONS);
/// - "Header: Name: value", for other headers (one each);
/// - "Body: <length>", last, then a line break and the body itself (any
///   text).
///
/// Pages may come compressed (gzip), and are unpacked.
pub fn fetch(url: &str) -> Result<Fetched, String> {
    // The body comes last, and may hold line breaks of its own.
    let (head, body) = match url.find("\nBody: ") {
        Some(at) => {
            let (length, body) = url[at + 7..].split_once('\n').ok_or("the request's body is missing")?;
            if length.trim().parse::<usize>().ok() != Some(body.len()) {
                return Err(String::from("the request's body isn't as long as it says"));
            }
            (&url[..at], Some(body))
        }
        None => (url, None),
    };
    let mut lines = head.split('\n');
    let url = lines.next().unwrap_or("");
    let (mut form, mut cookie, mut method) = (None, None, None);
    let mut headers: Vec<(&str, &str)> = Vec::new();
    for line in lines {
        // (A form's answer is URL-encoded, so it can't look like these.)
        if let Some(value) = line.strip_prefix("Cookie: ") {
            cookie = Some(value);
        } else if let Some(value) = line.strip_prefix("Method: ") {
            method = Some(value);
        } else if let Some(header) = line.strip_prefix("Header: ") {
            let (name, value) = header.split_once(':').ok_or("a header has no value")?;
            headers.push((name.trim(), value.trim()));
        } else {
            form = Some(line);
        }
    }
    // Nothing that could start another header line.
    if let Some(value) = cookie
        && (value.len() > MAX_COOKIE || value.chars().any(|c| c.is_control()))
    {
        return Err(String::from("its cookies are too long, or have characters a header can't"));
    }
    if let Some(method) = method
        && !METHODS.contains(&method)
    {
        return Err(String::from("that isn't a method Genesis sends"));
    }
    if headers.len() > MAX_HEADERS {
        return Err(String::from("the request has too many headers"));
    }
    for (name, value) in &headers {
        if !header_name(name) || value.len() > MAX_COOKIE || value.chars().any(|c| c.is_control() && c != '\t') {
            return Err(String::from("a header has a name or value a header can't"));
        }
        if OWN_HEADERS.contains(&name.to_ascii_lowercase().as_str()) {
            return Err(format!("Genesis writes the {name} header itself"));
        }
    }
    let given = |wanted: &str| headers.iter().any(|(name, _)| name.eq_ignore_ascii_case(wanted));
    // A body of any kind, or a form's answer, and what type it is unless a
    // header says.
    let body = body.map(|b| (b, "text/plain;charset=UTF-8")).or(form.map(|f| (f, "application/x-www-form-urlencoded")));
    let method = method.unwrap_or(if body.is_some() { "POST" } else { "GET" });
    let (secure, rest) = match url.strip_prefix("https://") {
        Some(rest) => (true, rest),
        None => (false, url.strip_prefix("http://").unwrap_or(url)),
    };
    let (authority, path) = match rest.find('/') {
        Some(slash) => (&rest[..slash], &rest[slash..]),
        None => (rest, "/"),
    };
    let (host, port) = match authority.rsplit_once(':') {
        Some((host, port)) => (host, port.parse().map_err(|_| "that address's port isn't a number")?),
        None => (authority, if secure { 443 } else { 80 }),
    };
    let ip = resolve(host)?;
    let id = connect(ip, port)?;
    let mut request = String::new();
    for part in [method, " ", path, " HTTP/1.0\r\nHost: ", host, "\r\nUser-Agent: GenesisOS/0.3\r\nAccept-Encoding: gzip\r\nConnection: close\r\n"] {
        request.push_str(part);
    }
    if !given("accept") {
        request.push_str("Accept: */*\r\n");
    }
    if let Some(value) = cookie {
        request.push_str(&format!("Cookie: {value}\r\n"));
    }
    for (name, value) in &headers {
        request.push_str(&format!("{name}: {value}\r\n"));
    }
    match body {
        Some((body, kind)) => {
            if !given("content-type") {
                request.push_str(&format!("Content-Type: {kind}\r\n"));
            }
            request.push_str(&format!("Content-Length: {}\r\n\r\n{body}", body.len()));
        }
        None => request.push_str("\r\n"),
    }
    let result = if secure {
        exchange_tls(id, host, request.as_bytes()).map(|(response, security)| Fetched { response, security: Some(security) })
    } else {
        exchange(id, request.as_bytes()).map(|response| Fetched { response, security: None })
    };
    release(id);
    match result {
        Ok(fetched) if fetched.response.is_empty() => Err(String::from("the server sent nothing back")),
        Ok(fetched) => Ok(Fetched { response: unpack(fetched.response)?, security: fetched.security }),
        other => other,
    }
}

/// A response sent compressed (gzip), made plain: its body unpacked (put
/// together first if it came in chunks), and the headers that described
/// the packing replaced by its plain length.
fn unpack(response: Vec<u8>) -> Result<Vec<u8>, String> {
    let Some(end) = response.windows(4).position(|w| w == b"\r\n\r\n") else { return Ok(response) };
    let head = core::str::from_utf8(&response[..end]).unwrap_or("");
    let header = |name: &str| {
        head.split("\r\n").skip(1).filter_map(|line| line.split_once(':')).find(|(n, _)| n.trim().eq_ignore_ascii_case(name)).map(|(_, value)| value.trim())
    };
    let body = &response[end + 4..];
    if body.is_empty() || !header("content-encoding").is_some_and(|e| e.eq_ignore_ascii_case("gzip")) {
        return Ok(response);
    }
    let chunked = header("transfer-encoding").is_some_and(|t| t.eq_ignore_ascii_case("chunked"));
    let joined = if chunked { dechunk(body) } else { body.to_vec() };
    let plain = genesis_image::inflate::gzip(&joined, MAX_PLAIN).map_err(|why| alloc::format!("the page came compressed, and unpacking it failed ({why})"))?;
    let mut out = Vec::with_capacity(end + 64 + plain.len());
    for (i, line) in head.split("\r\n").enumerate() {
        let name = line.split(':').next().unwrap_or("").trim();
        if i > 0 && ["content-encoding", "transfer-encoding", "content-length"].iter().any(|n| name.eq_ignore_ascii_case(n)) {
            continue;
        }
        out.extend_from_slice(line.as_bytes());
        out.extend_from_slice(b"\r\n");
    }
    out.extend_from_slice(alloc::format!("Content-Length: {}\r\n\r\n", plain.len()).as_bytes());
    out.extend_from_slice(&plain);
    Ok(out)
}

/// Puts a "Transfer-Encoding: chunked" body back together: each chunk's
/// size in hex on a line, then the chunk, until one of size 0.
fn dechunk(body: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    let mut at = 0;
    while let Some(line_end) = body[at..].windows(2).position(|w| w == b"\r\n") {
        let line = core::str::from_utf8(&body[at..at + line_end]).unwrap_or("");
        let Ok(size) = usize::from_str_radix(line.split(';').next().unwrap_or("").trim(), 16) else { break };
        at += line_end + 2;
        if size == 0 || at + size > body.len() {
            out.extend_from_slice(&body[at..(at + size).min(body.len())]);
            break;
        }
        out.extend_from_slice(&body[at..at + size]);
        at += size + 2;
        if at > body.len() {
            break;
        }
    }
    out
}

/// Sends a request and takes the response. The server closes the
/// connection once it has answered ("Connection: close"); only then do we
/// close our side (some networks hang up at once on a client that closes
/// first).
fn exchange(id: u32, request: &[u8]) -> Result<Vec<u8>, String> {
    send(id, request)?;
    let mut response = Vec::new();
    while let Some(data) = receive(id, 15_000) {
        response.extend_from_slice(&data);
        if response.len() > MAX_RESPONSE {
            break;
        }
    }
    finish(id);
    Ok(response)
}

/// The same, through TLS (1.3, or 1.2): the handshake (which checks the
/// server's certificates), then the request and response, encrypted. Also
/// says which TLS and cipher.
fn exchange_tls(id: u32, host: &str, request: &[u8]) -> Result<(Vec<u8>, String), String> {
    let mut random = [0u8; 96];
    crate::random::secure(&mut random);
    let now = crate::rtc::now();
    let now = [now.year as u64, now.month as u64, now.day as u64, now.hour as u64, now.minute as u64, now.second as u64]
        .iter()
        .zip([10_000_000_000, 100_000_000, 1_000_000, 10_000, 100, 1])
        .map(|(value, scale)| value * scale)
        .sum();
    let mut tls = genesis_tls::Client::new(host, &random, now);
    send(id, &tls.outgoing())?;
    // The whole handshake gets half a minute: a server dripping a byte
    // at a time can't hold the fetch forever.
    let deadline = interrupts::ticks() + 30 * interrupts::TIMER_HZ;
    while !tls.connected() {
        if interrupts::ticks() > deadline {
            return Err(String::from("the TLS handshake took too long"));
        }
        let data = receive(id, 15_000).ok_or("the server stopped answering partway through the TLS handshake")?;
        tls.receive(&data).map_err(|why| format!("TLS: {why}"))?;
        let reply = tls.outgoing();
        if !reply.is_empty() {
            send(id, &reply)?;
        }
    }
    let security = format!("{}, {}", tls.version().unwrap_or("TLS"), tls.cipher().unwrap_or("?"));
    tls.send(request)?;
    send(id, &tls.outgoing())?;
    let mut response = Vec::new();
    while let Some(data) = receive(id, 15_000) {
        tls.receive(&data).map_err(|why| format!("TLS: {why}"))?;
        response.extend_from_slice(&tls.plaintext());
        let reply = tls.outgoing();
        if !reply.is_empty() {
            let _ = send(id, &reply);
        }
        if tls.closed() || response.len() > MAX_RESPONSE {
            break;
        }
    }
    tls.close();
    let _ = send(id, &tls.outgoing());
    finish(id);
    Ok((response, security))
}