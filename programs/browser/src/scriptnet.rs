//! How a page's scripts reach the network: the driver behind
//! `genesis_web::network` for one tab. Their requests go to the loader's
//! workers (never waiting for them); redirects are followed here, on the
//! window's thread, which keeps the cookies (only those the rules allow go
//! with each request, and those the answers set are kept). WebSockets are
//! opened by a worker, then read here a little at a time whenever the page
//! is asked (their frames are `genesis_web::websocket`'s).

use alloc::format;
use alloc::rc::Rc;
use alloc::string::{String, ToString};
use alloc::sync::Arc;
use alloc::vec;
use alloc::vec::Vec;
use core::cell::RefCell;

use genesis::net::Stream;
use genesis_web::cache::Mode;
use genesis_web::cookies::{self, Context, Jar};
use genesis_web::fetch::Request;
use genesis_web::network::{Arrival, Outgoing};
use genesis_web::script;
use genesis_web::url::Url;
use genesis_web::websocket::{self, Incoming, Message};

use crate::loader::{Event, Inbox, Job, JobId, Kind, Loader};
use crate::{random, saved};

/// The most redirects a script's request follows.
const MAX_REDIRECTS: usize = 20;
/// How long (in uptime ms) a closing WebSocket waits for the server's
/// close frame before it's dropped.
const CLOSE_WAIT_MS: u64 = 5_000;

/// A script's request in flight.
struct Flight {
    /// The script's number for it, and the loader's.
    id: u64,
    job: JobId,
    what: What,
}

enum What {
    /// A request: what it is now (after any redirects), and how many.
    Fetch { request: Request, redirects: usize },
    /// A `<script src>` the page's scripts added.
    Script,
}

enum SocketState {
    Opening(JobId),
    Open { stream: Stream, reader: websocket::Reader, closing: Option<(u16, String, u64)> },
}

struct Socket {
    id: u64,
    url: String,
    key: String,
    protocols: Vec<String>,
    state: SocketState,
}

pub struct ScriptNet {
    loader: Loader,
    inbox: Arc<Inbox>,
    jar: Rc<RefCell<Jar>>,
    /// The page's address (for which cookies go where).
    page: Url,
    flights: Vec<Flight>,
    sockets: Vec<Socket>,
}

impl ScriptNet {
    pub fn new(loader: Loader, jar: Rc<RefCell<Jar>>, page: Url) -> ScriptNet {
        ScriptNet { loader, inbox: Inbox::new(), jar, page, flights: Vec::new(), sockets: Vec::new() }
    }

    /// The cookies for a request to `url` from the page (none if
    /// `credentials` is off).
    fn cookie(&self, url: &Url, credentials: bool) -> Option<String> {
        if !credentials {
            return None;
        }
        let cross_site = cookies::site(self.page.host()) != cookies::site(url.host());
        self.jar.borrow().header(url, genesis::clock(), Context { cross_site, post: cross_site })
    }

    /// Keeps the cookies an answer from `url` sets.
    fn take_cookies(&self, url: &str, headers: &[(String, String)]) {
        let Some(url) = Url::parse(url) else { return };
        let now = genesis::clock();
        let date = headers.iter().find(|(n, _)| n == "date").and_then(|(_, v)| cookies::parse_date(v));
        let mut lasting = false;
        for (name, value) in headers {
            if name == "set-cookie" {
                lasting |= self.jar.borrow_mut().store(&url, value, now, date);
            }
        }
        if lasting {
            saved::save_jar(&self.jar.borrow());
        }
    }

    fn submit_fetch(&mut self, id: u64, request: Request, redirects: usize) -> Option<String> {
        let Some(url) = Url::parse(&request.url) else { return Some(format!("{} isn't a web address", request.url)) };
        let cookie = self.cookie(&url, request.credentials);
        let job = Job {
            url: request.url.clone(),
            method: request.method.clone(),
            headers: request.headers.clone(),
            body: request.body.clone(),
            cookie,
            kind: Kind::Stream,
            // Followed here, to keep the cookies.
            follow: false,
            cache: Mode::Normal,
            priority: 1,
        };
        let job = self.loader.submit(job, &self.inbox);
        self.flights.push(Flight { id, job, what: What::Fetch { request, redirects } });
        None
    }

    /// Sends what the page's scripts asked for, and returns what has come.
    pub fn drive(&mut self, outgoing: Vec<Outgoing>) -> Vec<Arrival> {
        let mut arrivals = Vec::new();
        for item in outgoing {
            match item {
                Outgoing::Fetch { id, request } => {
                    if let Some(why) = self.submit_fetch(id, request, 0) {
                        arrivals.push(Arrival::Failed { id, why });
                    }
                }
                Outgoing::Script { id, url } => {
                    let job = self.loader.submit(Job::get(&url, Kind::Whole { limit: script::MAX_SCRIPT_SIZE }, 1), &self.inbox);
                    self.flights.push(Flight { id, job, what: What::Script });
                }
                Outgoing::Cancel { id } => {
                    if let Some(at) = self.flights.iter().position(|f| f.id == id) {
                        let flight = self.flights.remove(at);
                        self.loader.cancel(flight.job);
                    }
                }
                Outgoing::SocketOpen { id, url, protocols, origin } => self.open_socket(id, url, protocols, origin, &mut arrivals),
                Outgoing::SocketSend { id, message } => self.send(id, &message, &mut arrivals),
                Outgoing::SocketClose { id, code, reason } => self.close(id, code, reason, &mut arrivals),
            }
        }
        for (job, event) in self.inbox.take() {
            self.arrived(job, event, &mut arrivals);
        }
        self.poll_sockets(&mut arrivals);
        arrivals
    }

    fn arrived(&mut self, job: JobId, event: Event, arrivals: &mut Vec<Arrival>) {
        if let Some(at) = self.sockets.iter().position(|s| matches!(s.state, SocketState::Opening(j) if j == job)) {
            self.socket_answered(at, event, arrivals);
            return;
        }
        let Some(at) = self.flights.iter().position(|f| f.job == job) else { return };
        let id = self.flights[at].id;
        match (&self.flights[at].what, event) {
            (What::Script, Event::Done(body)) => {
                self.flights.remove(at);
                let text = body.map(|b| String::from_utf8_lossy(&b).into_owned());
                arrivals.push(Arrival::Script { id, text });
            }
            (What::Script, Event::Head { status, .. }) => {
                if status != 200 {
                    let flight = self.flights.remove(at);
                    self.loader.cancel(flight.job);
                    arrivals.push(Arrival::Script { id, text: None });
                }
            }
            (What::Script, Event::Failed(_)) => {
                self.flights.remove(at);
                arrivals.push(Arrival::Script { id, text: None });
            }
            (What::Fetch { request, redirects }, Event::Head { status, headers, url, .. }) => {
                let (request, redirects) = (request.clone(), *redirects);
                if request.credentials {
                    self.take_cookies(&url, &headers);
                }
                let location = matches!(status, 301 | 302 | 303 | 307 | 308)
                    .then(|| headers.iter().find(|(n, _)| n == "location").map(|(_, v)| v.clone()))
                    .flatten()
                    .and_then(|location| Url::parse(&url).and_then(|u| u.join(&location)));
                match location {
                    Some(next) => {
                        let flight = self.flights.remove(at);
                        self.loader.cancel(flight.job);
                        if redirects >= MAX_REDIRECTS {
                            arrivals.push(Arrival::Failed { id, why: format!("{} sent Browser round too many redirects", request.url) });
                            return;
                        }
                        let mut next_request = request;
                        // After a POST, 301, 302 and 303 go on with a GET.
                        if matches!(status, 301..=303) && !matches!(next_request.method.as_str(), "GET" | "HEAD") {
                            next_request.method = String::from("GET");
                            next_request.body = None;
                            next_request.headers.retain(|(name, _)| !name.eq_ignore_ascii_case("content-type"));
                        }
                        next_request.url = next.to_string();
                        if let Some(why) = self.submit_fetch(id, next_request, redirects + 1) {
                            arrivals.push(Arrival::Failed { id, why });
                        }
                    }
                    None => arrivals.push(Arrival::Head { id, status, status_text: status_text(status), headers, url }),
                }
            }
            (What::Fetch { .. }, Event::Data(bytes)) => arrivals.push(Arrival::Data { id, bytes }),
            (What::Fetch { .. }, Event::Done(_)) => {
                self.flights.remove(at);
                arrivals.push(Arrival::Done { id });
            }
            (What::Fetch { .. }, Event::Failed(why)) => {
                self.flights.remove(at);
                arrivals.push(Arrival::Failed { id, why });
            }
            _ => {}
        }
    }

    fn open_socket(&mut self, id: u64, url: String, protocols: Vec<String>, origin: String, arrivals: &mut Vec<Arrival>) {
        let Some(target) = Url::parse(&url) else {
            arrivals.push(Arrival::SocketFailed { id, why: format!("{url} isn't a web address") });
            return;
        };
        let key = websocket::key(random::bytes::<16>());
        let mut headers = vec![(String::from("Sec-WebSocket-Key"), key.clone()), (String::from("Sec-WebSocket-Version"), String::from("13")), (String::from("Origin"), origin)];
        if !protocols.is_empty() {
            headers.push((String::from("Sec-WebSocket-Protocol"), protocols.join(", ")));
        }
        let cookie = self.cookie(&target, true);
        let job = Job { url: url.clone(), method: String::from("GET"), headers, body: None, cookie, kind: Kind::Socket, follow: false, cache: Mode::Bypass, priority: 1 };
        let job = self.loader.submit(job, &self.inbox);
        self.sockets.push(Socket { id, url, key, protocols, state: SocketState::Opening(job) });
    }

    fn socket_answered(&mut self, at: usize, event: Event, arrivals: &mut Vec<Arrival>) {
        let id = self.sockets[at].id;
        match event {
            Event::Socket(stream) => {
                let headers: Vec<(String, String)> = stream.headers().map(|(n, v)| (n.to_ascii_lowercase(), v.to_string())).collect();
                let url = self.sockets[at].url.clone();
                self.take_cookies(&url, &headers);
                let pairs: Vec<(&str, &str)> = headers.iter().map(|(n, v)| (n.as_str(), v.as_str())).collect();
                let socket = &mut self.sockets[at];
                match websocket::check_answer(stream.status(), pairs.iter().copied(), &socket.key, &socket.protocols) {
                    Ok(opened) => {
                        socket.state = SocketState::Open { stream, reader: websocket::Reader::new(), closing: None };
                        arrivals.push(Arrival::SocketOpened { id, protocol: opened.protocol, extensions: opened.extensions });
                    }
                    Err(why) => {
                        self.sockets.remove(at);
                        arrivals.push(Arrival::SocketFailed { id, why });
                    }
                }
            }
            Event::Failed(why) => {
                self.sockets.remove(at);
                arrivals.push(Arrival::SocketFailed { id, why });
            }
            _ => {}
        }
    }

    fn send(&mut self, id: u64, message: &Message, arrivals: &mut Vec<Arrival>) {
        let Some(at) = self.sockets.iter().position(|s| s.id == id) else { return };
        let SocketState::Open { stream, closing: None, .. } = &mut self.sockets[at].state else { return };
        let frame = websocket::message_frame(message, random::bytes::<4>());
        if let Err(error) = write_all(stream, &frame) {
            self.sockets.remove(at);
            arrivals.push(Arrival::SocketFailed { id, why: String::from(error.message()) });
        }
    }

    fn close(&mut self, id: u64, code: Option<u16>, reason: String, arrivals: &mut Vec<Arrival>) {
        let Some(at) = self.sockets.iter().position(|s| s.id == id) else { return };
        match &mut self.sockets[at].state {
            SocketState::Opening(job) => {
                // Closed before it opened: the connection fails.
                self.loader.cancel(*job);
                self.sockets.remove(at);
                arrivals.push(Arrival::SocketFailed { id, why: String::from("WebSocket is closed before the connection is established.") });
            }
            SocketState::Open { stream, closing, .. } => {
                if closing.is_some() {
                    return;
                }
                let frame = websocket::close_frame(code, &reason, random::bytes::<4>());
                let _ = write_all(stream, &frame);
                *closing = Some((code.unwrap_or(1005), reason, genesis::uptime_ms() + CLOSE_WAIT_MS));
            }
        }
    }

    /// Reads what's come on each open WebSocket (without waiting).
    fn poll_sockets(&mut self, arrivals: &mut Vec<Arrival>) {
        let mut buffer = vec![0u8; 64 * 1024];
        let mut at = 0;
        while at < self.sockets.len() {
            let id = self.sockets[at].id;
            let SocketState::Open { stream, reader, closing } = &mut self.sockets[at].state else {
                at += 1;
                continue;
            };
            let mut gone = false;
            loop {
                match stream.read_timeout(&mut buffer, 0) {
                    Ok(None) => break,
                    Ok(Some(0)) => {
                        // The connection ended without a closing handshake
                        // (or right after ours).
                        let (code, reason) = closing.as_ref().map_or((1006, String::new()), |(code, reason, _)| (*code, reason.clone()));
                        arrivals.push(Arrival::SocketClosed { id, code, reason, clean: closing.is_some() });
                        gone = true;
                        break;
                    }
                    Ok(Some(count)) => match reader.feed(&buffer[..count]) {
                        Ok(incoming) => {
                            for item in incoming {
                                match item {
                                    Incoming::Message(message) => arrivals.push(Arrival::SocketMessage { id, message }),
                                    Incoming::Ping(payload) => {
                                        let _ = write_all(stream, &websocket::frame(websocket::PONG, &payload, random::bytes::<4>()));
                                    }
                                    Incoming::Pong(_) => {}
                                    Incoming::Close(code, reason) => {
                                        // Answered with the same code, if this side hadn't
                                        // started closing; then it's done.
                                        if closing.is_none() {
                                            let _ = write_all(stream, &websocket::close_frame(code, "", random::bytes::<4>()));
                                        }
                                        arrivals.push(Arrival::SocketClosed { id, code: code.unwrap_or(1005), reason, clean: true });
                                        gone = true;
                                    }
                                }
                            }
                            if gone {
                                break;
                            }
                        }
                        Err(failure) => {
                            let _ = write_all(stream, &websocket::close_frame(Some(failure.code), "", random::bytes::<4>()));
                            arrivals.push(Arrival::SocketFailed { id, why: String::from(failure.reason) });
                            gone = true;
                            break;
                        }
                    },
                    Err(error) => {
                        arrivals.push(Arrival::SocketFailed { id, why: String::from(error.message()) });
                        gone = true;
                        break;
                    }
                }
            }
            if !gone
                && let Some((code, reason, until)) = closing
                && genesis::uptime_ms() > *until
            {
                arrivals.push(Arrival::SocketClosed { id, code: *code, reason: reason.clone(), clean: false });
                gone = true;
            }
            if gone {
                self.sockets.remove(at);
            } else {
                at += 1;
            }
        }
    }
}

impl Drop for ScriptNet {
    /// The page is gone: its requests stop, its WebSockets close.
    fn drop(&mut self) {
        for flight in &self.flights {
            self.loader.cancel(flight.job);
        }
        for socket in &mut self.sockets {
            match &mut socket.state {
                SocketState::Opening(job) => self.loader.cancel(*job),
                SocketState::Open { stream, closing: None, .. } => {
                    let _ = write_all(stream, &websocket::close_frame(Some(1001), "", random::bytes::<4>()));
                }
                SocketState::Open { .. } => {}
            }
        }
    }
}

/// Sends `data`, a MiB at a time.
fn write_all(stream: &mut Stream, data: &[u8]) -> genesis::Result<()> {
    for piece in data.chunks(1 << 20) {
        stream.write(piece)?;
    }
    Ok(())
}

/// The usual words for a status.
fn status_text(status: u16) -> String {
    String::from(match status {
        200 => "OK",
        201 => "Created",
        204 => "No Content",
        206 => "Partial Content",
        301 => "Moved Permanently",
        302 => "Found",
        304 => "Not Modified",
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        429 => "Too Many Requests",
        500 => "Internal Server Error",
        502 => "Bad Gateway",
        503 => "Service Unavailable",
        _ => "",
    })
}
