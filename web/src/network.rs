//! A page's network, as its scripts see it: their requests in flight,
//! answered later through the event loop, the way browsers answer them.
//!
//! Scripts start requests (`fetch`, `XMLHttpRequest`, `<script>`s they
//! add, `WebSocket`s); this decides what may be sent (see
//! [`crate::fetch`] for the rules), queues what's to go on the wire as
//! [`Outgoing`], and the browser's [`Driver`] sends it, handing back what
//! has come ([`Arrival`]s) whenever it's asked. Nothing here waits: the
//! browser asks often (`Scripts::pump_network`), and while anything is in
//! flight a hidden timer asks too. A script that `await`s an answer is
//! suspended, as in browsers, and goes on when the answer settles it.
//!
//! A `fetch` settles once the answer's head is in (its status and
//! headers); reading the body (`text()`, `json()`, `arrayBuffer()`,
//! `blob()`) settles once all of it is. An `XMLHttpRequest` fires its
//! events as the head and the body arrive. `AbortController` and
//! `xhr.abort()` stop them.

use alloc::boxed::Box;
use alloc::collections::BTreeSet;
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec;
use alloc::vec::Vec;

use genesis_js::interp::{Interp, Thrown};
use genesis_js::promise::{Job, Timer};
use genesis_js::value::{Obj, Value};

use crate::dom::{DOCUMENT, NodeId};
use crate::fetch::{self, Credentials, Reply, Request};
use crate::script::{Shared, resolve, shared};
use crate::url::Url;
use crate::websocket::Message;

/// How often (in the page's milliseconds) the hidden timer asks the
/// browser for what's come, while something is in flight.
const POLL_MS: f64 = 15.0;
/// The most requests a page's scripts may have in flight at once.
const MAX_IN_FLIGHT: usize = 64;
/// The most WebSockets a page may have open.
const MAX_SOCKETS: usize = 16;

/// Something for the browser to do on the network.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Outgoing {
    /// Send a request (what may be sent was decided already): follow its
    /// redirects, send the site's cookies with it if `credentials`, and
    /// keep those the answer sets. Answered by `Head`, `Data`s, then
    /// `Done` (or `Failed`).
    Fetch { id: u64, request: Request },
    /// A script the page's scripts added (`<script src>`), fetched as the
    /// page's own scripts are. Answered by `Script`.
    Script { id: u64, url: String },
    /// Stop a request (or a script's fetch) and forget it.
    Cancel { id: u64 },
    /// Open a WebSocket: `url` is http:// or https:// (for ws:// and
    /// wss://), with the subprotocols asked for, and the page's origin.
    SocketOpen { id: u64, url: String, protocols: Vec<String>, origin: String },
    SocketSend { id: u64, message: Message },
    /// Start the closing handshake (a code and reason the script gave, or
    /// none).
    SocketClose { id: u64, code: Option<u16>, reason: String },
}

/// Something that came from the network.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Arrival {
    /// The answer's head, after any redirects (`url` is where it came from
    /// in the end).
    Head { id: u64, status: u16, status_text: String, headers: Vec<(String, String)>, url: String },
    Data { id: u64, bytes: Vec<u8> },
    Done { id: u64 },
    Failed { id: u64, why: String },
    /// A script's text (`None` if it couldn't be fetched).
    Script { id: u64, text: Option<String> },
    SocketOpened { id: u64, protocol: String, extensions: String },
    SocketMessage { id: u64, message: Message },
    /// The connection closed: cleanly (after the closing handshake), or
    /// not (code 1006).
    SocketClosed { id: u64, code: u16, reason: String, clean: bool },
    /// It failed (the handshake, or the connection): `error`, then a close
    /// with code 1006.
    SocketFailed { id: u64, why: String },
}

/// How the browser does what's asked: given what's to go out, sends it
/// (without waiting), and returns what has come since it was last asked.
pub type Driver = Box<dyn FnMut(Vec<Outgoing>) -> Vec<Arrival>>;

/// What a request in flight was for.
pub(crate) enum Purpose {
    /// A `fetch`: its promise, and the Response once the head is in.
    Fetch { promise: Obj, response: Option<Obj> },
    Xhr { xhr: Obj },
}

/// Where a request is: asking first (a CORS preflight, with the request
/// to send if the answer allows it), or sent.
enum Stage {
    Preflight(Request),
    Sent,
}

/// How a body is to be read.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum BodyAs {
    Text,
    Json,
    ArrayBuffer,
    Blob,
    Bytes,
}

/// A request a script made, in flight.
struct Inflight {
    /// Its own number (what an abort finds it by), and that of what's on
    /// the wire for it now (a preflight, then the request).
    id: u64,
    wire: u64,
    purpose: Purpose,
    stage: Stage,
    api: &'static str,
    /// The page's origin, the address asked for, whether cookies go.
    origin: String,
    asked: String,
    credentials: bool,
    /// The answer: its content type, and the body so far.
    content_type: String,
    body: Vec<u8>,
    /// `text()` and the like, waiting for the body.
    waiters: Vec<(Obj, BodyAs)>,
}

/// A page's network state (kept in its `Page`).
#[derive(Default)]
pub struct Net {
    pub(crate) driver: Option<Driver>,
    next_id: u64,
    outgoing: Vec<Outgoing>,
    inflight: Vec<Inflight>,
    /// Scripts added by scripts, being fetched: (request, element).
    scripts: Vec<(u64, NodeId)>,
    /// `<script>` elements that have run (or were never to), and those
    /// made by `createElement` (only they run when added later: scripts
    /// put in with `innerHTML` don't, as in browsers).
    started: BTreeSet<NodeId>,
    created: BTreeSet<NodeId>,
    /// Open WebSockets, by number.
    pub(crate) sockets: Vec<(u64, Obj)>,
    /// A job to ask the browser is queued already; the hidden timer.
    pump_queued: bool,
    poll_timer: Option<u32>,
}

impl Net {
    pub(crate) fn new_id(&mut self) -> u64 {
        self.next_id += 1;
        self.next_id
    }

    /// Whether anything is in flight (so the browser keeps asking).
    pub fn busy(&self) -> bool {
        !self.inflight.is_empty() || !self.scripts.is_empty() || !self.sockets.is_empty() || !self.outgoing.is_empty()
    }

    pub(crate) fn push(&mut self, outgoing: Outgoing) {
        self.outgoing.push(outgoing);
    }

    /// A `<script>` made by `createElement`.
    pub(crate) fn created_script(&mut self, node: NodeId) {
        self.created.insert(node);
    }

    pub(crate) fn started(&mut self, node: NodeId) {
        self.started.insert(node);
    }
}

// Bodies, held in JavaScript strings a byte to a character (so any bytes
// fit, out of the script's sight).

pub(crate) fn binary_string(bytes: &[u8]) -> String {
    bytes.iter().map(|&b| b as char).collect()
}

pub(crate) fn binary_bytes(text: &str) -> Vec<u8> {
    text.chars().map(|c| c as u32 as u8).collect()
}

/// A body as text, in the character set its type says (UTF-8 unless
/// Latin-1 or Windows' version of it), without a byte order mark.
pub fn decode_text(bytes: &[u8], content_type: &str) -> String {
    let lower = content_type.to_ascii_lowercase();
    if lower.contains("iso-8859-1") || lower.contains("windows-1252") || lower.contains("latin1") {
        return bytes.iter().map(|&b| b as char).collect();
    }
    let bytes = bytes.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(bytes);
    String::from_utf8_lossy(bytes).into_owned()
}

/// An `ArrayBuffer` holding `bytes` (made through the engine's
/// `Uint8Array`, if it has one).
pub(crate) fn array_buffer(i: &mut Interp, bytes: &[u8]) -> Thrown<Value> {
    // The engine's own, copied at once (byte by byte through a Uint8Array
    // takes seconds for a video's segments).
    if i.get(&Value::Object(i.global.clone()), "ArrayBuffer").is_ok_and(|c| c.is_callable()) {
        return Ok(i.array_buffer(bytes.to_vec()));
    }
    let global = Value::Object(i.global.clone());
    let make = i.get(&global, "Uint8Array")?;
    if !make.is_callable() {
        return i.throw("TypeError", "Browser's JavaScript has no ArrayBuffer yet, so this body can't be read as bytes");
    }
    let array = i.construct(&make, vec![Value::Number(bytes.len() as f64)])?;
    for (at, &byte) in bytes.iter().enumerate() {
        if byte != 0 {
            i.put(&array, &at.to_string(), Value::Number(byte as f64))?;
        }
    }
    let buffer = i.get(&array, "buffer")?;
    Ok(if buffer.is_nullish() { array } else { buffer })
}

/// The bytes of an `ArrayBuffer`, a typed array or a `DataView`, if
/// `value` is one.
pub(crate) fn bytes_of(i: &mut Interp, value: &Value) -> Thrown<Option<Vec<u8>>> {
    let Value::Object(object) = value else { return Ok(None) };
    if let Some(bytes) = fetch::blob_bytes(object) {
        return Ok(Some(bytes));
    }
    if let Some(bytes) = i.bytes_of(value) {
        return Ok(Some(bytes));
    }
    let global = Value::Object(i.global.clone());
    let make = i.get(&global, "Uint8Array")?;
    if !make.is_callable() {
        return Ok(None);
    }
    let byte_length = i.get(value, "byteLength")?;
    let Value::Number(length) = byte_length else { return Ok(None) };
    // A view (typed array, DataView): its own part of its buffer.
    let buffer = i.get(value, "buffer")?;
    let view = if buffer.is_nullish() {
        i.construct(&make, vec![value.clone()])?
    } else {
        let offset = i.get(value, "byteOffset")?;
        i.construct(&make, vec![buffer, offset, Value::Number(length)])?
    };
    let mut out = Vec::with_capacity(length as usize);
    for at in 0..length as usize {
        let byte = i.get(&view, &at.to_string())?;
        out.push(i.to_number(&byte)? as u8);
    }
    Ok(Some(out))
}

/// An error like the DOMExceptions browsers throw (`AbortError`, say).
pub(crate) fn dom_exception(i: &Interp, name: &str, message: &str, code: u16) -> Value {
    let error = i.error("Error", message);
    if let Value::Object(object) = &error {
        object.define("name", Value::str(name), true);
        object.define("code", Value::Number(code as f64), true);
    }
    error
}

// Starting requests.

/// Starts a script's request under the rules (see `fetch::check`):
/// queues it (or its preflight) for the browser, and the job that hands
/// it over. Returns its number, or why it can't be sent (in a console's
/// words: the caller logs it and fails the request as browsers do).
pub(crate) fn begin(i: &mut Interp, page: &Shared, request: Request, mode: Credentials, api: &'static str, purpose: Purpose) -> Result<u64, String> {
    let page_url = page.borrow().url.clone();
    if page.borrow().net.inflight.len() >= MAX_IN_FLIGHT {
        return Err(format!("{api}: the page has too many requests in flight ({MAX_IN_FLIGHT})"));
    }
    let checked = fetch::check(&page_url, request, mode, api)?;
    let id = {
        let mut p = page.borrow_mut();
        let id = p.net.new_id();
        let (stage, wire_request) = match checked.preflight {
            Some(ask) => (Stage::Preflight(checked.request.clone()), ask),
            None => (Stage::Sent, checked.request.clone()),
        };
        p.net.inflight.push(Inflight {
            id,
            wire: id,
            purpose,
            stage,
            api,
            origin: checked.origin,
            asked: checked.request.url.clone(),
            credentials: checked.request.credentials,
            content_type: String::new(),
            body: Vec::new(),
            waiters: Vec::new(),
        });
        p.net.push(Outgoing::Fetch { id, request: wire_request });
        id
    };
    schedule(i, page);
    Ok(id)
}

/// Makes sure the browser is asked soon: a job after the running script,
/// and the hidden timer while anything is in flight.
pub(crate) fn schedule(i: &mut Interp, page: &Shared) {
    let (queue_job, start_timer) = {
        let mut p = page.borrow_mut();
        let queue_job = !core::mem::replace(&mut p.net.pump_queued, true);
        (queue_job, p.net.poll_timer.is_none())
    };
    if queue_job {
        let function = i.captured("pump", 0, pump_job, Vec::new());
        i.queue.jobs.push_back(Job::Call { function, this: Value::Undefined, args: Vec::new() });
    }
    if start_timer {
        let function = i.captured("poll", 0, pump_job, Vec::new());
        let id = i.queue.next_timer;
        i.queue.next_timer += 1;
        let due = i.queue.time + POLL_MS;
        i.queue.timers.push(Timer { id, due, callback: function, args: Vec::new(), every: Some(POLL_MS) });
        page.borrow_mut().net.poll_timer = Some(id);
    }
}

fn pump_job(i: &mut Interp, _: &[Value], _: &Value, _: &[Value]) -> Thrown<Value> {
    let page = shared(i)?;
    page.borrow_mut().net.pump_queued = false;
    pump(i, &page);
    Ok(Value::Undefined)
}

/// Hands the browser what's to go out, and delivers what has come.
/// Returns whether anything came.
pub fn pump(i: &mut Interp, page: &Shared) -> bool {
    find_new_scripts(i, page);
    let (outgoing, driver) = {
        let mut p = page.borrow_mut();
        (core::mem::take(&mut p.net.outgoing), p.net.driver.take())
    };
    let Some(mut driver) = driver else {
        // No network: everything fails, as offline.
        let failed: Vec<Arrival> = outgoing.iter().filter_map(offline).collect();
        let any = !failed.is_empty();
        for arrival in failed {
            deliver(i, page, arrival);
        }
        stop_timer_if_idle(i, page);
        return any;
    };
    let arrivals = driver(outgoing);
    page.borrow_mut().net.driver = Some(driver);
    let any = !arrivals.is_empty();
    for arrival in arrivals {
        deliver(i, page, arrival);
    }
    find_new_scripts(i, page);
    // What the deliveries started goes out at once.
    if !page.borrow().net.outgoing.is_empty() {
        schedule(i, page);
    }
    stop_timer_if_idle(i, page);
    any
}

/// What a request gets with no network at all.
fn offline(outgoing: &Outgoing) -> Option<Arrival> {
    let why = String::from("Browser can't reach the network for this page");
    match outgoing {
        Outgoing::Fetch { id, .. } => Some(Arrival::Failed { id: *id, why }),
        Outgoing::Script { id, .. } => Some(Arrival::Script { id: *id, text: None }),
        Outgoing::SocketOpen { id, .. } => Some(Arrival::SocketFailed { id: *id, why }),
        _ => None,
    }
}

fn stop_timer_if_idle(i: &mut Interp, page: &Shared) {
    let mut p = page.borrow_mut();
    if !p.net.busy()
        && let Some(id) = p.net.poll_timer.take()
    {
        i.queue.timers.retain(|timer| timer.id != id);
    }
}

/// Stops a request: tells the browser, and forgets it. Returns what it
/// was for (to fail its promise or fire its events).
pub(crate) fn cancel(page: &Shared, id: u64) -> Option<Purpose> {
    let mut p = page.borrow_mut();
    let at = p.net.inflight.iter().position(|f| f.id == id)?;
    let flight = p.net.inflight.remove(at);
    p.net.push(Outgoing::Cancel { id: flight.wire });
    Some(flight.purpose)
}

// Delivering what came.

fn deliver(i: &mut Interp, page: &Shared, arrival: Arrival) {
    match arrival {
        Arrival::Head { id, status, status_text, headers, url } => head(i, page, id, Reply { status, status_text, headers, body: Vec::new(), url }),
        Arrival::Data { id, bytes } => data(i, page, id, bytes),
        Arrival::Done { id } => done(i, page, id),
        Arrival::Failed { id, why } => failed(i, page, id, &why),
        Arrival::Script { id, text } => script_arrived(i, page, id, text),
        Arrival::SocketOpened { id, protocol, extensions } => fetch::socket_opened(i, page, id, &protocol, &extensions),
        Arrival::SocketMessage { id, message } => fetch::socket_message(i, page, id, message),
        Arrival::SocketClosed { id, code, reason, clean } => fetch::socket_closed(i, page, id, code, &reason, clean),
        Arrival::SocketFailed { id, why } => {
            page.borrow_mut().log(&format!("WebSocket connection failed: {why}"));
            fetch::socket_failed(i, page, id);
        }
    }
}

/// The in-flight request whose wire number is `wire`: its place.
fn find(page: &Shared, wire: u64) -> Option<usize> {
    page.borrow().net.inflight.iter().position(|f| f.wire == wire)
}

fn head(i: &mut Interp, page: &Shared, wire: u64, mut reply: Reply) {
    let Some(at) = find(page, wire) else { return };
    // A preflight's answer: send the request if it allows it.
    let preflight = {
        let mut p = page.borrow_mut();
        let flight = &mut p.net.inflight[at];
        match core::mem::replace(&mut flight.stage, Stage::Sent) {
            Stage::Preflight(request) => Some((request, flight.origin.clone(), flight.credentials, flight.api)),
            Stage::Sent => None,
        }
    };
    if let Some((request, origin, credentials, api)) = preflight {
        match fetch::preflight_allows(&reply, &request, &origin, credentials, api) {
            Ok(()) => {
                let mut p = page.borrow_mut();
                let new_wire = p.net.new_id();
                p.net.push(Outgoing::Cancel { id: wire });
                p.net.inflight[at].wire = new_wire;
                p.net.push(Outgoing::Fetch { id: new_wire, request });
                drop(p);
                schedule(i, page);
            }
            Err(problem) => fail_flight(i, page, at, &problem, true),
        }
        return;
    }
    let (origin, credentials, api, asked) = {
        let p = page.borrow();
        let flight = &p.net.inflight[at];
        (flight.origin.clone(), flight.credentials, flight.api, flight.asked.clone())
    };
    if let Err(problem) = fetch::readable(&mut reply, &origin, credentials, api, &asked) {
        fail_flight(i, page, at, &problem, true);
        return;
    }
    let purpose = {
        let mut p = page.borrow_mut();
        let flight = &mut p.net.inflight[at];
        flight.content_type = reply.header("content-type").unwrap_or("").to_string();
        match &flight.purpose {
            Purpose::Fetch { promise, .. } => Purpose::Fetch { promise: promise.clone(), response: None },
            Purpose::Xhr { xhr } => Purpose::Xhr { xhr: xhr.clone() },
        }
    };
    match purpose {
        Purpose::Fetch { promise, .. } => {
            let kind = if fetch::origin(&reply.url) == origin { "basic" } else { "cors" };
            match fetch::response(i, &reply, reply.url != asked, kind, Some(wire)) {
                Ok(response) => {
                    if let Some(at) = find(page, wire)
                        && let Purpose::Fetch { response: slot, .. } = &mut page.borrow_mut().net.inflight[at].purpose
                    {
                        *slot = Some(response.clone());
                    }
                    i.resolve_promise(&promise, Value::Object(response));
                }
                Err(thrown) => i.settle(&promise, thrown, true),
            }
        }
        Purpose::Xhr { xhr } => fetch::xhr_head(i, &xhr, &reply),
    }
}

fn data(i: &mut Interp, page: &Shared, wire: u64, bytes: Vec<u8>) {
    let Some(at) = find(page, wire) else { return };
    let xhr = {
        let mut p = page.borrow_mut();
        let flight = &mut p.net.inflight[at];
        flight.body.extend_from_slice(&bytes);
        match &flight.purpose {
            Purpose::Xhr { xhr } => Some((xhr.clone(), flight.body.len(), flight.content_type.clone())),
            Purpose::Fetch { .. } => None,
        }
    };
    if let Some((xhr, loaded, kind)) = xhr {
        let text = {
            let p = page.borrow();
            p.net.inflight.get(at).map(|f| decode_text(&f.body, &kind)).unwrap_or_default()
        };
        fetch::xhr_progress(i, &xhr, loaded, &text);
    }
}

fn done(i: &mut Interp, page: &Shared, wire: u64) {
    let Some(at) = find(page, wire) else { return };
    let flight = page.borrow_mut().net.inflight.remove(at);
    if matches!(flight.stage, Stage::Preflight(_)) {
        return;
    }
    match flight.purpose {
        Purpose::Fetch { response, .. } => {
            let Some(response) = response else { return };
            fetch::body_complete(i, &response, &flight.body);
            for (promise, kind) in flight.waiters {
                let outcome = read_body(i, &flight.body, &flight.content_type, kind);
                settle(i, &promise, outcome);
            }
        }
        Purpose::Xhr { xhr } => fetch::xhr_done(i, &xhr, &flight.body, &flight.content_type),
    }
}

fn failed(i: &mut Interp, page: &Shared, wire: u64, why: &str) {
    let Some(at) = find(page, wire) else { return };
    let api = page.borrow().net.inflight[at].api;
    fail_flight(i, page, at, &format!("{api}: {why}"), false);
}

/// Fails request `at`: logs why, rejects its promise (or the body's
/// readers, if the head had come) or fires its error.
fn fail_flight(i: &mut Interp, page: &Shared, at: usize, problem: &str, cancel_wire: bool) {
    let flight = {
        let mut p = page.borrow_mut();
        let flight = p.net.inflight.remove(at);
        if cancel_wire {
            p.net.push(Outgoing::Cancel { id: flight.wire });
        }
        p.log(problem);
        flight
    };
    match flight.purpose {
        Purpose::Fetch { promise, response } => {
            let error = i.error("TypeError", if response.is_some() { "network error" } else { "Failed to fetch" });
            if let Some(response) = &response {
                response.define("@@error", Value::Bool(true), false);
                response.define("@@pending", Value::Undefined, false);
            }
            i.settle(&promise, error.clone(), true);
            for (waiter, _) in flight.waiters {
                i.settle(&waiter, error.clone(), true);
            }
        }
        Purpose::Xhr { xhr } => fetch::xhr_failed(i, &xhr, "error"),
    }
}

/// A body read as `kind`.
pub(crate) fn read_body(i: &mut Interp, body: &[u8], content_type: &str, kind: BodyAs) -> Thrown<Value> {
    match kind {
        BodyAs::Text => Ok(Value::string(decode_text(body, content_type))),
        BodyAs::Json => {
            let text = decode_text(body, content_type);
            fetch::json_parse(i, &text)
        }
        BodyAs::ArrayBuffer => array_buffer(i, body),
        BodyAs::Blob => Ok(Value::Object(fetch::new_blob(i, body.to_vec(), content_type.split(';').next().unwrap_or("").trim())?)),
        BodyAs::Bytes => {
            let buffer = array_buffer(i, body)?;
            let global = Value::Object(i.global.clone());
            let make = i.get(&global, "Uint8Array")?;
            i.construct(&make, vec![buffer])
        }
    }
}

pub(crate) fn settle(i: &mut Interp, promise: &Obj, outcome: Thrown<Value>) {
    match outcome {
        Ok(value) => i.resolve_promise(promise, value),
        Err(thrown) => i.settle(promise, thrown, true),
    }
}

/// `text()` (and the like) on a Response whose body is still coming:
/// waits for request `wire`. Returns false if it's no longer in flight.
pub(crate) fn wait_for_body(page: &Shared, wire: u64, promise: Obj, kind: BodyAs) -> bool {
    let mut p = page.borrow_mut();
    match p.net.inflight.iter_mut().find(|f| f.wire == wire) {
        Some(flight) => {
            flight.waiters.push((promise, kind));
            true
        }
        None => false,
    }
}

/// Aborts every request in `ids` (an AbortSignal's): their promises
/// reject with `reason`.
pub(crate) fn abort(i: &mut Interp, page: &Shared, ids: &[u64], reason: &Value) {
    for &id in ids {
        let waiters = {
            let p = page.borrow();
            p.net.inflight.iter().find(|f| f.id == id).map(|f| f.waiters.iter().map(|(w, _)| w.clone()).collect::<Vec<_>>()).unwrap_or_default()
        };
        match cancel(page, id) {
            Some(Purpose::Fetch { promise, response }) => {
                if let Some(response) = response {
                    response.define("@@error", Value::Bool(true), false);
                    response.define("@@pending", Value::Undefined, false);
                }
                i.settle(&promise, reason.clone(), true);
                for waiter in waiters {
                    i.settle(&waiter, reason.clone(), true);
                }
            }
            Some(Purpose::Xhr { xhr }) => fetch::xhr_failed(i, &xhr, "abort"),
            None => {}
        }
    }
    schedule(i, page);
}

/// Waits (for a synchronous XMLHttpRequest) until request `id` is done,
/// asking the browser over and over, `sleep` between. Gives up after
/// `limit` tries.
pub(crate) fn wait_until_done(i: &mut Interp, page: &Shared, id: u64, limit: u32) -> bool {
    for _ in 0..limit {
        pump(i, page);
        if !page.borrow().net.inflight.iter().any(|f| f.id == id) {
            return true;
        }
        (i.wait)(5.0);
    }
    false
}

// Scripts the page's scripts add.

/// `<script>`s made with `createElement` and since put in the document,
/// that haven't run: one with a `src` is fetched (and runs when it comes),
/// one without runs now.
pub(crate) fn find_new_scripts(i: &mut Interp, page: &Shared) {
    loop {
        let found = {
            let p = page.borrow();
            p.net.created.iter().copied().find(|&node| !p.net.started.contains(&node) && p.tree.connected(node) && {
                let src = p.tree.attribute(node, "src").is_some_and(|s| !s.trim().is_empty());
                src || !p.tree.text_content(node).trim().is_empty()
            })
        };
        let Some(node) = found else { return };
        let (src, code, url) = {
            let mut p = page.borrow_mut();
            p.net.started(node);
            let src = p.tree.attribute(node, "src").map(str::to_string).filter(|s| !s.trim().is_empty());
            let runs = crate::script::script_runs(&p.tree, node);
            let url = p.url.clone();
            if !runs {
                continue;
            }
            (src, p.tree.text_content(node), url)
        };
        match src {
            Some(src) => match resolve(&url, &src).filter(|u| Url::parse(u).is_some()) {
                Some(address) => {
                    let mut p = page.borrow_mut();
                    let id = p.net.new_id();
                    p.net.scripts.push((id, node));
                    p.net.push(Outgoing::Script { id, url: address });
                    drop(p);
                    schedule(i, page);
                }
                None => crate::script::fire_node(i, page, node, "error"),
            },
            None => {
                if let Err(problem) = i.run(&code) {
                    page.borrow_mut().log(&problem);
                }
            }
        }
    }
}

fn script_arrived(i: &mut Interp, page: &Shared, id: u64, text: Option<String>) {
    let node = {
        let mut p = page.borrow_mut();
        let Some(at) = p.net.scripts.iter().position(|(n, _)| *n == id) else { return };
        p.net.scripts.remove(at).1
    };
    match text {
        Some(text) => {
            if let Err(problem) = i.run(&text) {
                page.borrow_mut().log(&problem);
            }
            crate::script::fire_node(i, page, node, "load");
        }
        None => {
            let src = page.borrow().tree.attribute(node, "src").unwrap_or("").to_string();
            page.borrow_mut().log(&format!("Couldn't load script {src}"));
            crate::script::fire_node(i, page, node, "error");
        }
    }
}

/// Notes the `<script>`s in the page as it was read: they're the page's
/// own (run by `run_page`), not ones added later.
pub(crate) fn page_scripts_started(page: &Shared) {
    let mut p = page.borrow_mut();
    let scripts = p.tree.by_name(DOCUMENT, "script");
    for script in scripts {
        p.net.started(script);
    }
}

// WebSockets.

/// Starts opening a WebSocket for `socket` (the script's object): queues
/// it for the browser. `Err` (a console's words) if the page can't have
/// another.
pub(crate) fn socket_open(i: &mut Interp, page: &Shared, socket: &Obj, url: String, protocols: Vec<String>) -> Result<u64, String> {
    let id = {
        let mut p = page.borrow_mut();
        if p.net.sockets.len() >= MAX_SOCKETS {
            return Err(format!("WebSocket: the page has too many open ({MAX_SOCKETS})"));
        }
        let origin = fetch::origin(&p.url);
        let id = p.net.new_id();
        p.net.sockets.push((id, socket.clone()));
        p.net.push(Outgoing::SocketOpen { id, url, protocols, origin });
        id
    };
    schedule(i, page);
    Ok(id)
}

pub(crate) fn socket_send(i: &mut Interp, page: &Shared, id: u64, message: Message) {
    page.borrow_mut().net.push(Outgoing::SocketSend { id, message });
    schedule(i, page);
}

pub(crate) fn socket_close(i: &mut Interp, page: &Shared, id: u64, code: Option<u16>, reason: String) {
    page.borrow_mut().net.push(Outgoing::SocketClose { id, code, reason });
    schedule(i, page);
}

/// The script's object for WebSocket `id`.
pub(crate) fn socket_object(page: &Shared, id: u64) -> Option<Obj> {
    page.borrow().net.sockets.iter().find(|(n, _)| *n == id).map(|(_, o)| o.clone())
}

/// Forgets WebSocket `id` (it's closed).
pub(crate) fn socket_gone(page: &Shared, id: u64) {
    page.borrow_mut().net.sockets.retain(|(n, _)| *n != id);
}

/// For tests and simple hosts: a driver that sends each request at once,
/// through `fetcher` (which waits for the answer), and answers it whole.
pub fn waiting_driver(mut fetcher: fetch::Fetcher) -> Driver {
    Box::new(move |outgoing| {
        let mut arrivals = Vec::new();
        for item in outgoing {
            match item {
                Outgoing::Fetch { id, request } => match fetcher(&request) {
                    Ok(reply) => {
                        arrivals.push(Arrival::Head { id, status: reply.status, status_text: reply.status_text.clone(), headers: reply.headers.clone(), url: reply.url.clone() });
                        if !reply.body.is_empty() {
                            arrivals.push(Arrival::Data { id, bytes: reply.body });
                        }
                        arrivals.push(Arrival::Done { id });
                    }
                    Err(why) => arrivals.push(Arrival::Failed { id, why }),
                },
                Outgoing::Script { id, url } => {
                    let request = Request { method: String::from("GET"), url, headers: Vec::new(), body: None, credentials: false };
                    let text = fetcher(&request).ok().filter(|r| r.status == 200).map(|r| decode_text(&r.body, r.header("content-type").unwrap_or("")));
                    arrivals.push(Arrival::Script { id, text });
                }
                Outgoing::SocketOpen { id, .. } => arrivals.push(Arrival::SocketFailed { id, why: String::from("this host has no WebSockets") }),
                Outgoing::Cancel { .. } | Outgoing::SocketSend { .. } | Outgoing::SocketClose { .. } => {}
            }
        }
        arrivals
    })
}
