//! Streams: HTTP(S) requests whose answers a program reads as they arrive,
//! a piece at a time (`tcp::fetch` instead brings a whole response back at
//! once, up to 8 MB). For video: long files, and ranges of them.
//!
//! Opening a stream sends the request and waits for the answer's head
//! (status and headers); the program then reads the body when it wants.
//! Nothing more is taken from the connection than the program asks for:
//! the kernel keeps at most `RECEIVE_LIMIT` of it, and TCP's window tells
//! the server to wait while that's full.
//!
//! Connections are kept open after an answer that leaves them usable
//! (HTTP/1.1, framed by a length or chunks), and the program's next
//! request to the same place (scheme, host and port) goes over the same
//! one: no new TCP or TLS handshake for each range of a file. If a kept
//! connection turns out to have been closed by the server meanwhile, a
//! request that may be sent twice goes again on a fresh one.
//!
//! A request may also ask to switch to a WebSocket (an `Upgrade:
//! websocket` line): if the server agrees, the stream becomes a raw
//! two-way one. Reading it gives the server's bytes as they come, and
//! `write` sends the program's; the program does the WebSocket framing.
//! Such a connection is never kept for another request.
//!
//! Each program's streams and kept connections live in its `Process`
//! (`Streams`), and close when it ends.

use alloc::boxed::Box;
use alloc::collections::VecDeque;
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use genesis_http::{Reader, Request};

use crate::sync::Mutex;
use super::{resolve, tcp};
use crate::interrupts;

/// Streams a program may have open at once, and connections kept for it
/// (in all, and to one server: a browser opens up to 6 at a time to each).
const MAX_STREAMS: usize = 64;
const MAX_KEPT: usize = 24;
const MAX_KEPT_PER_SERVER: usize = 6;
/// The most a program may send on an upgraded stream in one call.
pub const MAX_WRITE: usize = 1 << 20;
/// How long a kept connection waits for the next request.
const KEEP_SECONDS: u64 = 30;
/// How much of a stream's connection the kernel holds before the program
/// reads it.
const RECEIVE_LIMIT: usize = 1 << 20;
/// The most taken from the connection in one go.
const PULL: usize = 64 * 1024;
/// How long to wait for the answer's head, and how long a read waits with
/// nothing at all arriving before it gives up.
const HEAD_MS: u64 = 30_000;
const STALL_MS: u64 = 60_000;

/// A connection to a server: TCP, with TLS on it for https://.
struct Link {
    tcp: u32,
    tls: Option<Box<genesis_tls::Client>>,
    secure: bool,
    host: String,
    port: u16,
    /// When it was put aside to wait for the next request.
    kept_since: u64,
}

/// What a `Link::receive` brought.
enum Received {
    Data(Vec<u8>),
    /// Nothing in time.
    Nothing,
    /// The server has closed the connection (or it broke).
    Ended,
}

impl Link {
    /// Connects to where `request` goes: TCP, then for https:// the TLS
    /// handshake (which checks the server's certificates).
    fn connect(request: &Request) -> Result<Link, String> {
        let ip = resolve(request.host)?;
        let id = tcp::connect(ip, request.port)?;
        tcp::set_receive_limit(id, RECEIVE_LIMIT);
        let mut link = Link { tcp: id, tls: None, secure: request.secure, host: request.host.to_ascii_lowercase(), port: request.port, kept_since: 0 };
        if request.secure {
            link.tls = Some(Box::new(new_tls(request.host)));
            link.handshake()?;
        }
        Ok(link)
    }

    fn handshake(&mut self) -> Result<(), String> {
        let Some(tls) = &mut self.tls else { return Ok(()) };
        tcp::send(self.tcp, &tls.outgoing())?;
        // The whole handshake gets half a minute: a server dripping a byte
        // at a time can't hold the stream forever.
        let deadline = interrupts::ticks() + 30 * interrupts::TIMER_HZ;
        while !tls.connected() {
            if interrupts::ticks() > deadline || crate::scheduler::should_stop() {
                return Err(String::from("the TLS handshake took too long"));
            }
            let data = tcp::receive_up_to(self.tcp, PULL, 1000).map_err(|()| "the server stopped answering partway through the TLS handshake")?;
            if data.is_empty() {
                continue;
            }
            tls.receive(&data).map_err(|why| format!("TLS: {why}"))?;
            let reply = tls.outgoing();
            if !reply.is_empty() {
                tcp::send(self.tcp, &reply)?;
            }
        }
        Ok(())
    }

    fn goes_to(&self, request: &Request) -> bool {
        self.secure == request.secure && self.port == request.port && self.host.eq_ignore_ascii_case(request.host)
    }

    fn send(&mut self, data: &[u8]) -> Result<(), String> {
        match &mut self.tls {
            Some(tls) => {
                tls.send(data)?;
                tcp::send(self.tcp, &tls.outgoing()).map_err(String::from)
            }
            None => tcp::send(self.tcp, data).map_err(String::from),
        }
    }

    /// What the server has sent (decrypted), waiting up to `ms` for some.
    fn receive(&mut self, ms: u64) -> Result<Received, String> {
        let deadline = interrupts::ticks() + ms * interrupts::TIMER_HZ / 1000;
        loop {
            let left = deadline.saturating_sub(interrupts::ticks()) * 1000 / interrupts::TIMER_HZ;
            let raw = match tcp::receive_up_to(self.tcp, PULL, left) {
                Ok(raw) if raw.is_empty() => return Ok(Received::Nothing),
                Ok(raw) => raw,
                Err(()) => return Ok(Received::Ended),
            };
            let Some(tls) = &mut self.tls else { return Ok(Received::Data(raw)) };
            tls.receive(&raw).map_err(|why| format!("TLS: {why}"))?;
            let reply = tls.outgoing();
            if !reply.is_empty() {
                let _ = tcp::send(self.tcp, &reply);
            }
            let plain = tls.plaintext();
            if !plain.is_empty() {
                return Ok(Received::Data(plain));
            }
            if tls.closed() {
                return Ok(Received::Ended);
            }
            // Only part of a record so far (or a message that isn't data).
            if interrupts::ticks() >= deadline {
                return Ok(Received::Nothing);
            }
        }
    }

    /// Whether it can carry another request now.
    fn usable(&self) -> bool {
        tcp::reusable(self.tcp) && self.tls.as_ref().is_none_or(|tls| tls.connected() && !tls.closed())
    }
}

impl Drop for Link {
    /// Closes the connection: TLS's close_notify, then TCP's FIN.
    fn drop(&mut self) {
        if let Some(tls) = &mut self.tls {
            tls.close();
            let _ = tcp::send(self.tcp, &tls.outgoing());
        }
        tcp::finish(self.tcp);
        tcp::release(self.tcp);
    }
}

fn new_tls(host: &str) -> genesis_tls::Client {
    let mut random = [0u8; 96];
    crate::random::secure(&mut random);
    let now = crate::rtc::now();
    let now = [now.year as u64, now.month as u64, now.day as u64, now.hour as u64, now.minute as u64, now.second as u64]
        .iter()
        .zip([10_000_000_000, 100_000_000, 1_000_000, 10_000, 100, 1])
        .map(|(value, scale)| value * scale)
        .sum();
    genesis_tls::Client::new(host, &random, now)
}

/// One request's answer, being read.
struct HttpStream {
    /// The connection, until the answer is all read (then it's kept for
    /// the next request, or closed).
    link: Option<Link>,
    reader: Reader,
    /// Body bytes that arrived but the program hasn't read yet.
    pending: VecDeque<u8>,
    /// What went wrong, once something did: every read after says so.
    failed: Option<String>,
    /// Switched to a WebSocket: a two-way stream of raw bytes.
    upgraded: bool,
}

/// What a read found.
pub enum Read {
    Data(Vec<u8>),
    /// The body is all read.
    End,
    /// Nothing arrived in the time the program allowed.
    Waiting,
}

impl HttpStream {
    /// Reads up to `max` body bytes, waiting `timeout` milliseconds for
    /// some (`None`: as long as data keeps coming).
    fn read(&mut self, max: usize, timeout: Option<u64>) -> Result<Read, String> {
        if let Some(why) = &self.failed {
            return Err(why.clone());
        }
        let started = interrupts::ticks();
        while self.pending.is_empty() && !self.reader.done() {
            let Some(link) = &mut self.link else { break };
            let wait = timeout.unwrap_or(STALL_MS).min(STALL_MS);
            let waited = (interrupts::ticks() - started) * 1000 / interrupts::TIMER_HZ;
            let received = link.receive(wait.saturating_sub(waited));
            let mut body = Vec::new();
            let step = match received {
                Ok(Received::Data(data)) => self.reader.feed(&data, &mut body).map_err(String::from),
                Ok(Received::Nothing) if timeout.is_some() || crate::scheduler::should_stop() => return Ok(Read::Waiting),
                Ok(Received::Nothing) => Err(String::from("the server stopped sending")),
                Ok(Received::Ended) => {
                    self.link = None;
                    self.reader.end_of_input().map_err(String::from)
                }
                Err(why) => Err(why),
            };
            if let Err(why) = step {
                self.link = None;
                self.failed = Some(why.clone());
                return Err(why);
            }
            self.pending.extend(body);
        }
        if !self.pending.is_empty() {
            let count = self.pending.len().min(max);
            return Ok(Read::Data(self.pending.drain(..count).collect()));
        }
        Ok(Read::End)
    }

    /// The connection, if the answer is all here and it can carry another
    /// request.
    fn reusable_link(&mut self) -> Option<Link> {
        if self.reader.reusable() && self.link.as_ref().is_some_and(Link::usable) { self.link.take() } else { None }
    }
}

/// A program's slot for a stream: its head (status line and headers),
/// and the stream itself, unless a call of the program's has it out.
struct Entry {
    head: String,
    stream: Option<Box<HttpStream>>,
}

/// A program's streams, and the connections kept open for it.
#[derive(Default)]
pub struct Streams {
    entries: Vec<Option<Entry>>,
    kept: Vec<Link>,
}

impl Streams {
    /// Takes stream `handle` out to work on it (so no lock is held while
    /// waiting for the network).
    fn take(&mut self, handle: u64) -> Result<Box<HttpStream>, &'static str> {
        let entry = self.entries.get_mut(handle as usize).and_then(Option::as_mut).ok_or("there's no such stream")?;
        entry.stream.take().ok_or("another thread is using that stream")
    }

    fn put_back(&mut self, handle: u64, stream: Box<HttpStream>) {
        if let Some(Some(entry)) = self.entries.get_mut(handle as usize) {
            entry.stream = Some(stream);
        }
    }

    /// A connection kept open to where `request` goes, if there's one;
    /// also hands back those that waited too long, to be closed.
    fn take_kept(&mut self, request: &Request) -> (Option<Link>, Vec<Link>) {
        let now = interrupts::ticks();
        let (stale, fresh): (Vec<Link>, Vec<Link>) = self.kept.drain(..).partition(|link| now - link.kept_since > KEEP_SECONDS * interrupts::TIMER_HZ);
        self.kept = fresh;
        let found = self.kept.iter().position(|link| link.goes_to(request)).map(|at| self.kept.remove(at));
        (found, stale)
    }

    /// Keeps `link` open for the next request; returns one to close if
    /// that's too many (the one kept longest, to that server if it has too
    /// many, else to any).
    fn keep(&mut self, mut link: Link) -> Option<Link> {
        link.kept_since = interrupts::ticks();
        let same = |other: &Link| other.secure == link.secure && other.port == link.port && other.host == link.host;
        let to_server = self.kept.iter().filter(|other| same(other)).count();
        let surplus = if to_server >= MAX_KEPT_PER_SERVER {
            self.kept.iter().position(|other| same(other)).map(|at| self.kept.remove(at))
        } else {
            None
        };
        self.kept.push(link);
        surplus.or_else(|| (self.kept.len() > MAX_KEPT).then(|| self.kept.remove(0)))
    }
}

/// Why the first try at a request failed: whether it may go again on a
/// fresh connection.
enum Failure {
    /// A kept connection closed before any answer: send it again.
    Again(String),
    Final(String),
}

/// Sends the request on `link` and reads until the answer's head is in.
fn begin(link: &mut Link, request: &[u8], head_request: bool, upgrade: bool, kept: bool) -> Result<(Reader, Vec<u8>), Failure> {
    let again = |why: String| if kept { Failure::Again(why) } else { Failure::Final(why) };
    link.send(request).map_err(again)?;
    let mut reader = if upgrade { Reader::upgrading() } else { Reader::new(head_request) };
    let mut body = Vec::new();
    let mut anything = false;
    let deadline = interrupts::ticks() + HEAD_MS * interrupts::TIMER_HZ / 1000;
    while reader.head().is_none() {
        let left = deadline.saturating_sub(interrupts::ticks()) * 1000 / interrupts::TIMER_HZ;
        match link.receive(left).map_err(Failure::Final)? {
            Received::Data(data) => {
                anything = true;
                reader.feed(&data, &mut body).map_err(|why| Failure::Final(String::from(why)))?;
            }
            Received::Nothing => return Err(Failure::Final(String::from("the server didn't answer in time"))),
            Received::Ended if !anything => return Err(again(String::from("the server closed the connection without answering"))),
            Received::Ended => {
                reader.end_of_input().map_err(|why| Failure::Final(String::from(why)))?;
            }
        }
    }
    Ok((reader, body))
}

/// Sends a request (the text NET_FETCH takes: the address, then optional
/// Method/Header/Cookie/Body lines) and waits for the answer's head.
/// Returns the stream's handle.
pub fn open(streams: &Mutex<Streams>, text: &str) -> Result<u64, String> {
    let request = Request::parse(text)?;
    let bytes = request.to_bytes();
    let handle = {
        let mut streams = streams.lock();
        let free = streams.entries.iter().position(Option::is_none);
        let handle = match free {
            Some(handle) => handle,
            None if streams.entries.len() < MAX_STREAMS => {
                streams.entries.push(None);
                streams.entries.len() - 1
            }
            None => return Err(format!("a program can have at most {MAX_STREAMS} streams open")),
        };
        // Taken, with nothing in it yet.
        streams.entries[handle] = Some(Entry { head: String::new(), stream: None });
        handle
    };
    let mut tries = 0;
    let result = loop {
        tries += 1;
        // (A WebSocket gets a connection of its own.)
        let (kept, stale) = if request.idempotent() && request.upgrade.is_none() && tries == 1 { streams.lock().take_kept(&request) } else { (None, Vec::new()) };
        drop(stale);
        let reused = kept.as_ref().is_some_and(Link::usable);
        let mut link = match kept.filter(|_| reused) {
            Some(link) => link,
            None => match Link::connect(&request) {
                Ok(link) => link,
                Err(why) => break Err(why),
            },
        };
        match begin(&mut link, &bytes, request.method == "HEAD", request.upgrade.is_some(), reused) {
            Ok((reader, body)) => break Ok((link, reader, body)),
            Err(Failure::Again(_)) if tries == 1 => continue,
            Err(Failure::Again(why) | Failure::Final(why)) => break Err(why),
        }
    };
    let mut streams_now = streams.lock();
    match result {
        Ok((link, reader, body)) => {
            let head = reader.head().map(|head| head.text.clone()).unwrap_or_default();
            let upgraded = reader.upgraded();
            let mut stream = Box::new(HttpStream { link: Some(link), reader, pending: body.into(), failed: None, upgraded });
            // A short answer may be all here already: the connection waits
            // for the next request.
            let surplus = stream.reusable_link().and_then(|link| streams_now.keep(link));
            streams_now.entries[handle] = Some(Entry { head, stream: Some(stream) });
            drop(streams_now);
            drop(surplus);
            Ok(handle as u64)
        }
        Err(why) => {
            streams_now.entries[handle] = None;
            Err(why)
        }
    }
}

/// The answer's head: its status line and header lines, each ending in a
/// line break.
pub fn head(streams: &Mutex<Streams>, handle: u64) -> Result<String, &'static str> {
    streams.lock().entries.get(handle as usize).and_then(Option::as_ref).map(|entry| entry.head.clone()).ok_or("there's no such stream")
}

/// Reads up to `max` bytes of the body (see `HttpStream::read`).
pub fn read(streams: &Mutex<Streams>, handle: u64, max: usize, timeout: Option<u64>) -> Result<Read, String> {
    let mut stream = streams.lock().take(handle)?;
    let result = stream.read(max, timeout);
    let mut streams_now = streams.lock();
    let surplus = stream.reusable_link().and_then(|link| streams_now.keep(link));
    streams_now.put_back(handle, stream);
    drop(streams_now);
    drop(surplus);
    result
}

/// Sends `data` on a stream that switched to a WebSocket.
pub fn write(streams: &Mutex<Streams>, handle: u64, data: &[u8]) -> Result<(), String> {
    let mut stream = streams.lock().take(handle)?;
    let result = if !stream.upgraded {
        Err(String::from("only a stream that switched to a WebSocket can be written to"))
    } else if let Some(why) = &stream.failed {
        Err(why.clone())
    } else {
        match &mut stream.link {
            Some(link) => link.send(data),
            None => Err(String::from("the connection has closed")),
        }
    };
    streams.lock().put_back(handle, stream);
    result
}

/// Closes a stream. If its answer was all read, the connection is kept for
/// the next request; otherwise it's closed.
pub fn close(streams: &Mutex<Streams>, handle: u64) -> Result<(), &'static str> {
    let mut stream = streams.lock().take(handle)?;
    let mut streams_now = streams.lock();
    let surplus = stream.reusable_link().and_then(|link| streams_now.keep(link));
    streams_now.entries[handle as usize] = None;
    drop(streams_now);
    drop(surplus);
    drop(stream);
    Ok(())
}
