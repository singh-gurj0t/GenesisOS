//! What page scripts use to reach the network, and the rules browsers keep
//! for it: `fetch` (with `Request`, `Response`, `Headers` and `Blob`),
//! `XMLHttpRequest`, `WebSocket`, `URL`, `URLSearchParams`, `FormData`,
//! `AbortController`, and `document.cookie`.
//!
//! The browser sends the requests (see [`crate::network`], which keeps
//! them in flight and delivers their answers later, through the event
//! loop); this decides what may be sent and what the script may read, as
//! browsers do:
//!
//! - only http and https (ws and wss for WebSockets), and from an https
//!   page only https and wss (no mixed content);
//! - a site on the internet can't reach the local network (a router's
//!   settings page, say);
//! - another site's answer only if it says this one may read it (CORS:
//!   `Access-Control-Allow-Origin`), asking it first (a preflight) for
//!   anything beyond a simple request; cookies go to it only if the script
//!   asks (`credentials: 'include'`, `withCredentials`) and the site allows
//!   that too;
//! - scripts can't set the headers the browser writes itself, never see
//!   `Set-Cookie`, and see another site's other headers only if it lets
//!   them;
//! - `document.cookie` leaves out HttpOnly cookies, and can't set them.
//!
//! Bodies can be read as text, JSON, an `ArrayBuffer` or a `Blob` (bytes
//! go through the engine's `Uint8Array`, where it has one).

use alloc::format;
use alloc::rc::Rc;
use alloc::string::{String, ToString};
use alloc::vec;
use alloc::vec::Vec;
use core::cell::RefCell;

use genesis_js::interp::{Interp, Thrown, truthy};
use genesis_js::promise::Timer;
use genesis_js::value::{Captured, Kind, Native, Obj, Slot, Value};

use crate::cookies::Jar;
use crate::dom::{DOCUMENT, NodeId};
use crate::network::{self, BodyAs, Purpose, binary_bytes, binary_string, decode_text, dom_exception};
use crate::script::{Page, Shared, arg, constructor, method, new_event, node_of, property, resolve, shared, text_arg};
use crate::url::{Url, decode_query, encode_query};
use crate::websocket::{self, Message};

/// A request from a page's script.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Request {
    pub method: String,
    pub url: String,
    pub headers: Vec<(String, String)>,
    pub body: Option<String>,
    /// Send the site's cookies, and keep those it sets.
    pub credentials: bool,
}

/// What came back.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Reply {
    pub status: u16,
    pub status_text: String,
    /// Names in lowercase.
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
    /// Where it came from in the end (after any redirects).
    pub url: String,
}

impl Reply {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers.iter().find(|(n, _)| n.eq_ignore_ascii_case(name)).map(|(_, v)| v.as_str())
    }

    /// The body as text, in the character set its type says.
    pub fn text(&self) -> String {
        decode_text(&self.body, self.header("content-type").unwrap_or(""))
    }
}

/// A way to send a request and wait for the whole answer (for tests, and
/// hosts without a network of their own: see `network::waiting_driver`).
pub type Fetcher = alloc::boxed::Box<dyn FnMut(&Request) -> Result<Reply, String>>;

/// When cookies go with a request (`fetch`'s `credentials`).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Credentials {
    Omit,
    SameOrigin,
    Include,
}

/// Headers the browser writes itself, which scripts can't set (others
/// starting `proxy-` or `sec-` too).
const FORBIDDEN: &[&str] = &[
    "accept-charset", "accept-encoding", "access-control-request-headers", "access-control-request-method", "connection", "content-length",
    "cookie", "cookie2", "date", "dnt", "expect", "host", "keep-alive", "origin", "referer", "te", "trailer", "transfer-encoding", "upgrade",
    "user-agent", "via",
];

/// Headers any site's answer lets scripts read.
const SAFE_RESPONSE: &[&str] = &["cache-control", "content-language", "content-length", "content-type", "expires", "last-modified", "pragma"];

/// The longest a synchronous XMLHttpRequest waits, in 5 ms steps.
const SYNC_TRIES: u32 = 12_000;

/// "https://example.com" for a page there; "null" for one that isn't on
/// the web.
pub fn origin(url: &str) -> String {
    match Url::parse(url) {
        Some(url) => format!("{}://{}", url.scheme, url.authority),
        None => String::from("null"),
    }
}

/// Whether `host` is on this computer or the local network (by its
/// address: names are looked up later, by the network).
pub fn private(host: &str) -> bool {
    let host = host.to_ascii_lowercase();
    if host == "localhost" || host.ends_with(".localhost") || host.ends_with(".local") || host == "[::1]" {
        return true;
    }
    let parts: Vec<u8> = host.split('.').filter_map(|p| p.parse().ok()).collect();
    match parts.as_slice() {
        [a, b, _, _] if host.split('.').count() == 4 => {
            *a == 10 || *a == 127 || (*a == 192 && *b == 168) || (*a == 172 && (16..32).contains(b)) || (*a == 169 && *b == 254) || *a == 0
        }
        _ => false,
    }
}

/// Whether a request header is one CORS lets a simple request carry.
fn simple_header(name: &str, value: &str) -> bool {
    match name.to_ascii_lowercase().as_str() {
        "accept" | "accept-language" | "content-language" => true,
        "content-type" => {
            let kind = value.split(';').next().unwrap_or("").trim().to_ascii_lowercase();
            matches!(kind.as_str(), "application/x-www-form-urlencoded" | "multipart/form-data" | "text/plain")
        }
        _ => false,
    }
}

/// Whether `reply` lets a page from `origin` read it.
fn allows(reply: &Reply, origin: &str, credentials: bool) -> bool {
    match reply.header("access-control-allow-origin").map(str::trim) {
        Some("*") => !credentials,
        Some(allowed) if allowed == origin => !credentials || reply.header("access-control-allow-credentials").is_some_and(|v| v.trim() == "true"),
        _ => false,
    }
}

/// Whether a comma-separated list (from a preflight's answer) has `item`.
fn listed(list: Option<&str>, item: &str, credentials: bool) -> bool {
    list.is_some_and(|list| list.split(',').map(str::trim).any(|entry| (entry == "*" && !credentials) || entry.eq_ignore_ascii_case(item)))
}

/// A request that may be sent: what goes on the wire (with whether
/// cookies go, and `Origin` if it needs one), the preflight to send first
/// if it needs one, and the page's origin.
pub(crate) struct Checked {
    pub request: Request,
    pub preflight: Option<Request>,
    pub origin: String,
}

fn cors_blocked(api: &str, url: &str, origin: &str, why: &str) -> String {
    format!("Access to {api} at '{url}' from origin '{origin}' has been blocked by CORS policy: {why}")
}

/// Decides whether a script on the page at `page_url` may send `request`
/// (and how): the rules above. `Err` says why not, in a console's words.
pub(crate) fn check(page_url: &str, mut request: Request, mode: Credentials, api: &str) -> Result<Checked, String> {
    let Some(target) = Url::parse(&request.url).filter(|u| matches!(u.scheme.as_str(), "http" | "https")) else {
        return Err(format!("{api} cannot load {}. URL scheme must be \"http\" or \"https\".", request.url));
    };
    let from = Url::parse(page_url);
    if from.as_ref().is_some_and(|f| f.scheme == "https") && target.scheme == "http" {
        return Err(format!(
            "Mixed Content: The page at '{page_url}' was loaded over HTTPS, but requested an insecure resource '{}'. This request has been blocked.",
            request.url
        ));
    }
    if from.as_ref().is_none_or(|f| !private(f.host())) && private(target.host()) {
        return Err(format!("Access to '{}' was blocked: a site on the internet can't reach the local network.", request.url));
    }
    request.headers.retain(|(name, _)| {
        let name = name.to_ascii_lowercase();
        !FORBIDDEN.contains(&name.as_str()) && !name.starts_with("proxy-") && !name.starts_with("sec-")
    });
    let page_origin = origin(page_url);
    let same = origin(&request.url) == page_origin;
    request.credentials = match mode {
        Credentials::Omit => false,
        Credentials::SameOrigin => same,
        Credentials::Include => true,
    };
    let mut preflight = None;
    if !same {
        let simple = matches!(request.method.as_str(), "GET" | "HEAD" | "POST") && request.headers.iter().all(|(n, v)| simple_header(n, v));
        if !simple {
            let mut names: Vec<String> = request.headers.iter().filter(|(n, v)| !simple_header(n, v)).map(|(n, _)| n.to_ascii_lowercase()).collect();
            names.sort();
            names.dedup();
            let mut headers = vec![(String::from("Origin"), page_origin.clone()), (String::from("Access-Control-Request-Method"), request.method.clone())];
            if !names.is_empty() {
                headers.push((String::from("Access-Control-Request-Headers"), names.join(",")));
            }
            preflight = Some(Request { method: String::from("OPTIONS"), url: request.url.clone(), headers, body: None, credentials: false });
        }
    }
    if !same || !matches!(request.method.as_str(), "GET" | "HEAD") {
        request.headers.push((String::from("Origin"), page_origin.clone()));
    }
    Ok(Checked { request, preflight, origin: page_origin })
}

/// Whether a preflight's answer lets `request` go.
pub(crate) fn preflight_allows(answer: &Reply, request: &Request, origin: &str, credentials: bool, api: &str) -> Result<(), String> {
    if !(200..300).contains(&answer.status) || !allows(answer, origin, credentials) {
        return Err(cors_blocked(api, &request.url, origin, "Response to preflight request doesn't pass access control check."));
    }
    let method_ok = matches!(request.method.as_str(), "GET" | "HEAD" | "POST") || listed(answer.header("access-control-allow-methods"), &request.method, credentials);
    if !method_ok {
        return Err(cors_blocked(api, &request.url, origin, &format!("Method {} is not allowed by Access-Control-Allow-Methods in preflight response.", request.method)));
    }
    let names: Vec<String> = request.headers.iter().filter(|(n, v)| !simple_header(n, v) && !n.eq_ignore_ascii_case("origin")).map(|(n, _)| n.to_ascii_lowercase()).collect();
    if let Some(name) = names.iter().find(|n| !listed(answer.header("access-control-allow-headers"), n, credentials)) {
        return Err(cors_blocked(api, &request.url, origin, &format!("Request header field {name} is not allowed by Access-Control-Allow-Headers in preflight response.")));
    }
    Ok(())
}

/// Whether the page may read `reply` (to a request for `asked`): leaves
/// it only the headers the script may see.
pub(crate) fn readable(reply: &mut Reply, page_origin: &str, credentials: bool, api: &str, asked: &str) -> Result<(), String> {
    let readable = origin(&reply.url) == page_origin || allows(reply, page_origin, credentials);
    if !readable {
        return Err(cors_blocked(api, asked, page_origin, "No 'Access-Control-Allow-Origin' header is present on the requested resource."));
    }
    reply.headers.retain(|(name, _)| !name.eq_ignore_ascii_case("set-cookie") && !name.eq_ignore_ascii_case("set-cookie2"));
    if origin(&reply.url) != page_origin {
        let exposed = reply.header("access-control-expose-headers").map(ToString::to_string);
        reply.headers.retain(|(name, _)| SAFE_RESPONSE.contains(&name.to_ascii_lowercase().as_str()) || listed(exposed.as_deref(), name, credentials));
    }
    Ok(())
}

// Values kept on objects out of scripts' sight.

pub(crate) fn hidden(object: &Obj, key: &str) -> Value {
    match object.borrow().own(key) {
        Some(Slot::Data { value, .. }) => value.clone(),
        _ => Value::Undefined,
    }
}

pub(crate) fn this_object(i: &Interp, this: &Value) -> Thrown<Obj> {
    match this {
        Value::Object(object) => Ok(object.clone()),
        _ => Err(i.error("TypeError", "Illegal invocation")),
    }
}

/// Name and value pairs kept on an object (Headers, URLSearchParams,
/// FormData).
fn pairs(i: &mut Interp, object: &Obj) -> Thrown<Vec<(String, String)>> {
    let list = hidden(object, "@@list");
    if list.is_nullish() {
        return Ok(Vec::new());
    }
    let mut out = Vec::new();
    for pair in i.iterate(&list)? {
        let name = i.get(&pair, "0")?;
        let value = i.get(&pair, "1")?;
        out.push((i.to_string(&name)?.to_string(), i.to_string(&value)?.to_string()));
    }
    Ok(out)
}

fn set_pairs(i: &Interp, object: &Obj, list: &[(String, String)]) {
    let items = list.iter().map(|(n, v)| i.array(vec![Value::string(n.clone()), Value::string(v.clone())])).collect();
    object.define("@@list", i.array(items), false);
}

/// Pairs from what a script gives (an object, an array of pairs, or one of
/// ours).
fn pairs_from(i: &mut Interp, value: &Value) -> Thrown<Vec<(String, String)>> {
    let Value::Object(object) = value else { return Ok(Vec::new()) };
    if !hidden(object, "@@list").is_nullish() {
        return pairs(i, object);
    }
    if matches!(object.borrow().kind, Kind::Array(_)) || i.get(value, "@@iterator")?.is_callable() {
        let mut out = Vec::new();
        for pair in i.iterate(value)? {
            let name = i.get(&pair, "0")?;
            let item = i.get(&pair, "1")?;
            out.push((i.to_string(&name)?.to_string(), i.to_string(&item)?.to_string()));
        }
        return Ok(out);
    }
    let mut out = Vec::new();
    for key in i.keys(value, false) {
        let item = i.get(value, &key)?;
        out.push((key.to_string(), i.to_string(&item)?.to_string()));
    }
    Ok(out)
}

/// An iterator over `items`, for `for...of`.
fn iterator(i: &Interp, items: Vec<Value>) -> Value {
    let iterator = i.object();
    iterator.define("@@items", i.array(items), false);
    iterator.define("@@at", Value::Number(0.0), false);
    // (An iterator is iterable: it gives itself.)
    method(i, &iterator, "@@iterator", 0, |_, this, _| Ok(this.clone()));
    method(i, &iterator, "next", 0, |i, this, _| {
        let it = this_object(i, this)?;
        let items = hidden(&it, "@@items");
        let at = match hidden(&it, "@@at") {
            Value::Number(n) => n as usize,
            _ => 0,
        };
        let length = i.get(&items, "length")?;
        let length = i.to_number(&length)? as usize;
        let step = i.object();
        if at < length {
            step.define("value", i.get(&items, &at.to_string())?, true);
            step.define("done", Value::Bool(false), true);
            it.define("@@at", Value::Number((at + 1) as f64), false);
        } else {
            step.define("value", Value::Undefined, true);
            step.define("done", Value::Bool(true), true);
        }
        Ok(Value::Object(step))
    });
    Value::Object(iterator)
}

fn pair_values(i: &Interp, list: &[(String, String)]) -> Vec<Value> {
    list.iter().map(|(n, v)| i.array(vec![Value::string(n.clone()), Value::string(v.clone())])).collect()
}

/// `name=value&...`, as forms send.
fn encode_pairs(list: &[(String, String)]) -> String {
    list.iter().map(|(n, v)| format!("{}={}", encode_query(n), encode_query(v))).collect::<Vec<_>>().join("&")
}

fn decode_pairs(text: &str) -> Vec<(String, String)> {
    text.trim_start_matches('?')
        .split('&')
        .filter(|part| !part.is_empty())
        .map(|part| {
            let (n, v) = part.split_once('=').unwrap_or((part, ""));
            (decode_query(n), decode_query(v))
        })
        .collect()
}

fn new_with(i: &mut Interp, name: &str, args: Vec<Value>) -> Thrown<Value> {
    let constructor = i.get(&Value::Object(i.global.clone()), name)?;
    i.construct(&constructor, args)
}

/// The methods Headers, URLSearchParams and FormData share: a list of
/// pairs (for headers, with names in lowercase).
fn install_pairs(i: &mut Interp, proto: &Obj, headers: bool) {
    let get: Native = if headers {
        |i, this, a| {
            let o = this_object(i, this)?;
            let name = text_arg(i, a, 0)?.to_ascii_lowercase();
            let values: Vec<String> = pairs(i, &o)?.into_iter().filter(|(n, _)| *n == name).map(|(_, v)| v).collect();
            Ok(if values.is_empty() { Value::Null } else { Value::string(values.join(", ")) })
        }
    } else {
        |i, this, a| {
            let o = this_object(i, this)?;
            let name = text_arg(i, a, 0)?;
            Ok(pairs(i, &o)?.into_iter().find(|(n, _)| *n == name).map_or(Value::Null, |(_, v)| Value::string(v)))
        }
    };
    method(i, proto, "get", 1, get);
    method(i, proto, "getAll", 1, |i, this, a| {
        let o = this_object(i, this)?;
        let name = text_arg(i, a, 0)?;
        let values = pairs(i, &o)?.into_iter().filter(|(n, _)| *n == name).map(|(_, v)| Value::string(v)).collect();
        Ok(i.array(values))
    });
    let (set, append, delete, has): (Native, Native, Native, Native) = if headers {
        (
            |i, this, a| {
                let o = this_object(i, this)?;
                let (name, value) = (text_arg(i, a, 0)?.to_ascii_lowercase(), text_arg(i, a, 1)?.trim().to_string());
                let mut list = pairs(i, &o)?;
                match list.iter().position(|(n, _)| *n == name) {
                    Some(at) => {
                        list[at].1 = value;
                        let mut seen = false;
                        list.retain(|(n, _)| *n != name || !core::mem::replace(&mut seen, true));
                    }
                    None => list.push((name, value)),
                }
                set_pairs(i, &o, &list);
                Ok(Value::Undefined)
            },
            |i, this, a| {
                let o = this_object(i, this)?;
                let (name, value) = (text_arg(i, a, 0)?.to_ascii_lowercase(), text_arg(i, a, 1)?.trim().to_string());
                let mut list = pairs(i, &o)?;
                list.push((name, value));
                set_pairs(i, &o, &list);
                Ok(Value::Undefined)
            },
            |i, this, a| {
                let o = this_object(i, this)?;
                let name = text_arg(i, a, 0)?.to_ascii_lowercase();
                let mut list = pairs(i, &o)?;
                list.retain(|(n, _)| *n != name);
                set_pairs(i, &o, &list);
                Ok(Value::Undefined)
            },
            |i, this, a| {
                let o = this_object(i, this)?;
                let name = text_arg(i, a, 0)?.to_ascii_lowercase();
                Ok(Value::Bool(pairs(i, &o)?.iter().any(|(n, _)| *n == name)))
            },
        )
    } else {
        (
            |i, this, a| {
                let o = this_object(i, this)?;
                let (name, value) = (text_arg(i, a, 0)?, text_arg(i, a, 1)?);
                let mut list = pairs(i, &o)?;
                match list.iter().position(|(n, _)| *n == name) {
                    Some(at) => {
                        list[at].1 = value;
                        let mut seen = false;
                        list.retain(|(n, _)| *n != name || !core::mem::replace(&mut seen, true));
                    }
                    None => list.push((name, value)),
                }
                set_pairs(i, &o, &list);
                Ok(Value::Undefined)
            },
            |i, this, a| {
                let o = this_object(i, this)?;
                let (name, value) = (text_arg(i, a, 0)?, text_arg(i, a, 1)?);
                let mut list = pairs(i, &o)?;
                list.push((name, value));
                set_pairs(i, &o, &list);
                Ok(Value::Undefined)
            },
            |i, this, a| {
                let o = this_object(i, this)?;
                let name = text_arg(i, a, 0)?;
                let mut list = pairs(i, &o)?;
                list.retain(|(n, _)| *n != name);
                set_pairs(i, &o, &list);
                Ok(Value::Undefined)
            },
            |i, this, a| {
                let o = this_object(i, this)?;
                let name = text_arg(i, a, 0)?;
                Ok(Value::Bool(pairs(i, &o)?.iter().any(|(n, _)| *n == name)))
            },
        )
    };
    method(i, proto, "set", 2, set);
    method(i, proto, "append", 2, append);
    method(i, proto, "delete", 1, delete);
    method(i, proto, "has", 1, has);
    method(i, proto, "forEach", 1, |i, this, a| {
        let o = this_object(i, this)?;
        let callback = arg(a, 0);
        for (name, value) in pairs(i, &o)? {
            i.call(&callback, Value::Undefined, vec![Value::string(value), Value::string(name), this.clone()])?;
        }
        Ok(Value::Undefined)
    });
    for name in ["entries", "@@iterator"] {
        method(i, proto, name, 0, |i, this, _| {
            let o = this_object(i, this)?;
            let list = pairs(i, &o)?;
            let items = pair_values(i, &list);
            Ok(iterator(i, items))
        });
    }
    method(i, proto, "keys", 0, |i, this, _| {
        let o = this_object(i, this)?;
        let items = pairs(i, &o)?.into_iter().map(|(n, _)| Value::string(n)).collect();
        Ok(iterator(i, items))
    });
    method(i, proto, "values", 0, |i, this, _| {
        let o = this_object(i, this)?;
        let items = pairs(i, &o)?.into_iter().map(|(_, v)| Value::string(v)).collect();
        Ok(iterator(i, items))
    });
}

// Events on objects that aren't nodes (XMLHttpRequest, WebSocket,
// AbortSignal): their `on...` handler and listeners, called in turn.

fn listeners(i: &mut Interp, target: &Obj) -> Thrown<Vec<(String, Value)>> {
    let list = hidden(target, "@@listeners");
    if list.is_nullish() {
        return Ok(Vec::new());
    }
    let mut out = Vec::new();
    for pair in i.iterate(&list)? {
        let kind = i.get(&pair, "0")?;
        let callback = i.get(&pair, "1")?;
        out.push((i.to_string(&kind)?.to_string(), callback));
    }
    Ok(out)
}

/// Fires event `kind` at `target`, with `extra` properties on the event.
pub(crate) fn fire_on(i: &mut Interp, target: &Obj, kind: &str, extra: Vec<(&str, Value)>) {
    let Ok(page) = shared(i) else { return };
    let this = Value::Object(target.clone());
    let event = new_event(&page, kind, false, false);
    event.define("target", this.clone(), true);
    event.define("currentTarget", this.clone(), true);
    event.define("srcElement", this.clone(), true);
    for (key, value) in extra {
        event.define(key, value, true);
    }
    let event = Value::Object(event);
    let mut handlers = Vec::new();
    if let Ok(handler) = i.get(&this, &format!("on{kind}"))
        && handler.is_callable()
    {
        handlers.push(handler);
    }
    if let Ok(list) = listeners(i, target) {
        handlers.extend(list.into_iter().filter(|(k, _)| k == kind).map(|(_, f)| f));
    }
    for handler in handlers {
        let outcome = if handler.is_callable() {
            i.call(&handler, this.clone(), vec![event.clone()])
        } else {
            // A listener object with handleEvent.
            match i.get(&handler, "handleEvent") {
                Ok(f) if f.is_callable() => i.call(&f, handler.clone(), vec![event.clone()]),
                _ => Ok(Value::Undefined),
            }
        };
        if let Err(thrown) = outcome {
            i.report(&thrown, "Uncaught");
        }
    }
}

/// `addEventListener`, `removeEventListener` and `dispatchEvent` for
/// objects that aren't nodes.
pub(crate) fn install_listeners(i: &mut Interp, proto: &Obj) {
    method(i, proto, "addEventListener", 2, |i, this, a| {
        let o = this_object(i, this)?;
        let kind = text_arg(i, a, 0)?;
        let callback = arg(a, 1);
        if callback.is_nullish() {
            return Ok(Value::Undefined);
        }
        let mut list: Vec<Value> = match hidden(&o, "@@listeners") {
            Value::Undefined => Vec::new(),
            value => i.iterate(&value)?,
        };
        let present = listeners(i, &o)?.iter().any(|(k, f)| *k == kind && genesis_js::interp::strict_equals(f, &callback));
        if !present {
            list.push(i.array(vec![Value::string(kind), callback]));
            o.define("@@listeners", i.array(list), false);
        }
        Ok(Value::Undefined)
    });
    method(i, proto, "removeEventListener", 2, |i, this, a| {
        let o = this_object(i, this)?;
        let kind = text_arg(i, a, 0)?;
        let callback = arg(a, 1);
        let kept: Vec<Value> = listeners(i, &o)?
            .into_iter()
            .filter(|(k, f)| !(*k == kind && genesis_js::interp::strict_equals(f, &callback)))
            .map(|(k, f)| i.array(vec![Value::string(k), f]))
            .collect();
        o.define("@@listeners", i.array(kept), false);
        Ok(Value::Undefined)
    });
    method(i, proto, "dispatchEvent", 1, |i, this, a| {
        let o = this_object(i, this)?;
        let event = arg(a, 0);
        let kind = i.get(&event, "type")?;
        let kind = i.to_string(&kind)?.to_string();
        let this_value = Value::Object(o.clone());
        if let Value::Object(e) = &event {
            e.define("target", this_value.clone(), true);
            e.define("currentTarget", this_value.clone(), true);
        }
        let mut handlers = Vec::new();
        let on = i.get(&this_value, &format!("on{kind}"))?;
        if on.is_callable() {
            handlers.push(on);
        }
        handlers.extend(listeners(i, &o)?.into_iter().filter(|(k, _)| *k == kind).map(|(_, f)| f));
        for handler in handlers {
            if handler.is_callable() {
                i.call(&handler, this_value.clone(), vec![event.clone()])?;
            }
        }
        Ok(Value::Bool(true))
    });
}

// Bodies.

/// A body from what a script gives, and the type it is if no header
/// says. `Err` for bytes Genesis can't send (only text goes, for now).
fn body_of(i: &mut Interp, value: &Value) -> Thrown<Option<(String, Option<String>)>> {
    if value.is_nullish() {
        return Ok(None);
    }
    if let Value::Object(object) = value {
        if !hidden(object, "@@list").is_nullish() {
            // URLSearchParams, and FormData (sent the same way here).
            let list = pairs(i, object)?;
            return Ok(Some((encode_pairs(&list), Some(String::from("application/x-www-form-urlencoded;charset=UTF-8")))));
        }
        let blob_type = hidden(object, "@@blobtype");
        if let Some(bytes) = network::bytes_of(i, value)? {
            let kind = match blob_type {
                Value::String(kind) if !kind.is_empty() => Some(kind.to_string()),
                _ => None,
            };
            return match String::from_utf8(bytes) {
                Ok(text) => Ok(Some((text, kind))),
                Err(_) => i.throw("TypeError", "Browser can only send text in a request's body, not other bytes, yet"),
            };
        }
    }
    Ok(Some((i.to_string(value)?.to_string(), Some(String::from("text/plain;charset=UTF-8")))))
}

/// The bytes a Blob holds.
pub(crate) fn blob_bytes(object: &Obj) -> Option<Vec<u8>> {
    match hidden(object, "@@bytes") {
        Value::String(text) => Some(binary_bytes(&text)),
        _ => None,
    }
}

/// A new Blob holding `bytes`, of `kind` (a MIME type).
pub(crate) fn new_blob(i: &mut Interp, bytes: Vec<u8>, kind: &str) -> Thrown<Obj> {
    let made = new_with(i, "Blob", Vec::new())?;
    let Value::Object(blob) = made else { return Err(i.error("TypeError", "Blob")) };
    set_blob(&blob, &bytes, kind);
    Ok(blob)
}

fn set_blob(blob: &Obj, bytes: &[u8], kind: &str) {
    blob.define("@@bytes", Value::string(binary_string(bytes)), false);
    blob.define("@@blobtype", Value::str(&kind.to_ascii_lowercase()), false);
    blob.define("size", Value::Number(bytes.len() as f64), true);
    blob.define("type", Value::str(&kind.to_ascii_lowercase()), true);
}

pub(crate) fn json_parse(i: &mut Interp, text: &str) -> Thrown<Value> {
    let json = i.get(&Value::Object(i.global.clone()), "JSON")?;
    let parse = i.get(&json, "parse")?;
    i.call(&parse, json, vec![Value::str(text)])
}

/// A promise already settled.
fn settled(i: &mut Interp, outcome: Thrown<Value>) -> Value {
    let promise = i.new_promise();
    network::settle(i, &promise, outcome);
    Value::Object(promise)
}

/// A Response for `reply`: with its body if `pending` is `None`, else
/// waiting for request `pending`'s body to arrive.
pub(crate) fn response(i: &mut Interp, reply: &Reply, redirected: bool, kind: &str, pending: Option<u64>) -> Thrown<Obj> {
    let headers = new_with(i, "Headers", Vec::new())?;
    if let Value::Object(h) = &headers {
        let list: Vec<(String, String)> = reply.headers.iter().map(|(n, v)| (n.to_ascii_lowercase(), v.clone())).collect();
        set_pairs(i, h, &list);
    }
    let made = new_with(i, "Response", Vec::new())?;
    let Value::Object(object) = made else { return Err(i.error("TypeError", "Response")) };
    object.define("status", Value::Number(reply.status as f64), true);
    object.define("statusText", Value::string(reply.status_text.clone()), true);
    object.define("ok", Value::Bool((200..300).contains(&reply.status)), true);
    object.define("url", Value::string(reply.url.clone()), true);
    object.define("redirected", Value::Bool(redirected), true);
    object.define("type", Value::str(kind), true);
    object.define("headers", headers, true);
    object.define("@@ctype", Value::string(reply.header("content-type").unwrap_or("").to_string()), false);
    match pending {
        Some(wire) => {
            object.define("@@body", Value::Undefined, false);
            object.define("@@pending", Value::Number(wire as f64), false);
        }
        None => object.define("@@body", Value::string(binary_string(&reply.body)), false),
    }
    Ok(object)
}

/// A Response's body has all come.
pub(crate) fn body_complete(i: &mut Interp, response: &Obj, body: &[u8]) {
    let text = Value::string(binary_string(body));
    let mut targets = vec![response.clone()];
    if let Ok(clones) = i.iterate(&hidden(response, "@@clones")) {
        targets.extend(clones.into_iter().filter_map(|c| if let Value::Object(o) = c { Some(o) } else { None }));
    }
    for target in targets {
        target.define("@@body", text.clone(), false);
        target.define("@@pending", Value::Undefined, false);
    }
}

/// `text()`, `json()` and the like on a Response (or Request).
fn read_response(i: &mut Interp, this: &Value, kind: BodyAs) -> Thrown<Value> {
    let o = this_object(i, this)?;
    if truthy(&hidden(&o, "@@used")) {
        let problem = i.error("TypeError", "Failed to execute: body stream already read");
        return Ok(settled(i, Err(problem)));
    }
    o.define("@@used", Value::Bool(true), false);
    o.define("bodyUsed", Value::Bool(true), true);
    let content_type = match hidden(&o, "@@ctype") {
        Value::String(t) => t.to_string(),
        _ => String::new(),
    };
    if truthy(&hidden(&o, "@@error")) {
        let problem = i.error("TypeError", "network error");
        return Ok(settled(i, Err(problem)));
    }
    if let Value::String(body) = hidden(&o, "@@body") {
        let bytes = binary_bytes(&body);
        let outcome = network::read_body(i, &bytes, &content_type, kind);
        return Ok(settled(i, outcome));
    }
    if let Value::Number(wire) = hidden(&o, "@@pending") {
        let page = shared(i)?;
        let promise = i.new_promise();
        if network::wait_for_body(&page, wire as u64, promise.clone(), kind) {
            return Ok(Value::Object(promise));
        }
        let problem = i.error("TypeError", "network error");
        return Ok(settled(i, Err(problem)));
    }
    let outcome = network::read_body(i, &[], &content_type, kind);
    Ok(settled(i, outcome))
}

/// The request `fetch(input, init)` asks for, how its cookies go, and the
/// AbortSignal it listens to (if any).
fn fetch_request(i: &mut Interp, page: &Shared, a: &[Value]) -> Thrown<(Request, Credentials, Value)> {
    let input = arg(a, 0);
    let mut request = Request { method: String::from("GET"), url: String::new(), headers: Vec::new(), body: None, credentials: false };
    let mut mode = Credentials::SameOrigin;
    let mut signal = Value::Undefined;
    let address = match &input {
        Value::Object(object) if !hidden(object, "@@request").is_nullish() => {
            // A Request: what it says, unless `init` says otherwise.
            let method = i.get(&input, "method")?;
            request.method = i.to_string(&method)?.to_string();
            let headers = i.get(&input, "headers")?;
            request.headers = pairs_from(i, &headers)?;
            if let Value::String(body) = hidden(object, "@@reqbody") {
                request.body = Some(body.to_string());
            }
            let credentials = i.get(&input, "credentials")?;
            mode = credentials_mode(i, &credentials);
            signal = i.get(&input, "signal")?;
            let url = i.get(&input, "url")?;
            i.to_string(&url)?.to_string()
        }
        Value::Object(_) => {
            let url = i.get(&input, "url")?;
            if url.is_nullish() { i.to_string(&input)?.to_string() } else { i.to_string(&url)?.to_string() }
        }
        _ => i.to_string(&input)?.to_string(),
    };
    let base = page.borrow().url.clone();
    request.url = resolve(&base, &address).ok_or_else(|| i.error("TypeError", format!("Failed to execute 'fetch': Failed to parse URL from {address}")))?;
    // (Fragments aren't sent.)
    if let Some((before, _)) = request.url.split_once('#') {
        request.url = before.to_string();
    }
    let init = arg(a, 1);
    if let Value::Object(_) = init {
        let method = i.get(&init, "method")?;
        if !method.is_nullish() {
            let method = i.to_string(&method)?.to_string();
            let upper = method.to_ascii_uppercase();
            request.method = if matches!(upper.as_str(), "GET" | "HEAD" | "POST" | "PUT" | "DELETE" | "OPTIONS" | "PATCH") { upper } else { method };
        }
        let headers = i.get(&init, "headers")?;
        if !headers.is_nullish() {
            request.headers = pairs_from(i, &headers)?;
        }
        let body = i.get(&init, "body")?;
        if let Some((text, kind)) = body_of(i, &body)? {
            if let Some(kind) = kind
                && !request.headers.iter().any(|(n, _)| n.eq_ignore_ascii_case("content-type"))
            {
                request.headers.push((String::from("content-type"), kind));
            }
            request.body = Some(text);
        }
        let credentials = i.get(&init, "credentials")?;
        if !credentials.is_nullish() {
            mode = credentials_mode(i, &credentials);
        }
        let given = i.get(&init, "signal")?;
        if !given.is_nullish() {
            signal = given;
        }
    }
    if request.body.is_some() && matches!(request.method.as_str(), "GET" | "HEAD") {
        return Err(i.error("TypeError", "Failed to execute 'fetch': Request with GET/HEAD method cannot have body."));
    }
    Ok((request, mode, signal))
}

fn credentials_mode(_: &Interp, value: &Value) -> Credentials {
    match value {
        Value::String(c) if &**c == "omit" => Credentials::Omit,
        Value::String(c) if &**c == "include" => Credentials::Include,
        _ => Credentials::SameOrigin,
    }
}

pub fn install(i: &mut Interp, page: &Shared) {
    let object = i.protos.object.clone();
    let global = i.global.clone();

    // Headers, URLSearchParams and FormData.
    for (name, headers) in [("Headers", true), ("URLSearchParams", false), ("FormData", false)] {
        let proto = Obj::new(Some(object.clone()), Kind::Plain);
        install_pairs(i, &proto, headers);
        let make: Native = match name {
            "Headers" => |i, this, a| {
                let o = this_object(i, this)?;
                let list: Vec<(String, String)> = pairs_from(i, &arg(a, 0))?.into_iter().map(|(n, v)| (n.to_ascii_lowercase(), v)).collect();
                set_pairs(i, &o, &list);
                Ok(this.clone())
            },
            "URLSearchParams" => |i, this, a| {
                let o = this_object(i, this)?;
                let init = arg(a, 0);
                let list = match &init {
                    Value::Object(_) => pairs_from(i, &init)?,
                    Value::Undefined | Value::Null => Vec::new(),
                    other => decode_pairs(&i.to_string(other)?),
                };
                set_pairs(i, &o, &list);
                Ok(this.clone())
            },
            _ => |i, this, a| {
                let o = this_object(i, this)?;
                // From a form: its fields' names and values.
                let list = match node_of(&arg(a, 0)) {
                    Some(form) => form_pairs(&shared(i)?, form),
                    None => Vec::new(),
                };
                set_pairs(i, &o, &list);
                Ok(this.clone())
            },
        };
        if !headers {
            method(i, &proto, "toString", 0, |i, this, _| {
                let o = this_object(i, this)?;
                Ok(Value::string(encode_pairs(&pairs(i, &o)?)))
            });
            property(
                i,
                &proto,
                "size",
                |i, this, _| {
                    let o = this_object(i, this)?;
                    Ok(Value::Number(pairs(i, &o)?.len() as f64))
                },
                None,
            );
        }
        constructor(i, name, &proto, make);
    }

    install_blob(i, &object);

    // Response.
    let response_proto = Obj::new(Some(object.clone()), Kind::Plain);
    method(i, &response_proto, "text", 0, |i, this, _| read_response(i, this, BodyAs::Text));
    method(i, &response_proto, "json", 0, |i, this, _| read_response(i, this, BodyAs::Json));
    method(i, &response_proto, "arrayBuffer", 0, |i, this, _| read_response(i, this, BodyAs::ArrayBuffer));
    method(i, &response_proto, "blob", 0, |i, this, _| read_response(i, this, BodyAs::Blob));
    method(i, &response_proto, "bytes", 0, |i, this, _| read_response(i, this, BodyAs::Bytes));
    method(i, &response_proto, "formData", 0, |i, _, _| {
        let problem = i.error("TypeError", "Browser's scripts can't read a response as FormData yet");
        Ok(settled(i, Err(problem)))
    });
    method(i, &response_proto, "clone", 0, |i, this, _| {
        let o = this_object(i, this)?;
        if truthy(&hidden(&o, "@@used")) {
            return i.throw("TypeError", "Failed to execute 'clone' on 'Response': Response body is already used");
        }
        let copy = new_with(i, "Response", Vec::new())?;
        if let Value::Object(c) = &copy {
            for key in ["status", "statusText", "ok", "url", "redirected", "type", "headers"] {
                c.define(key, i.get(this, key)?, true);
            }
            for key in ["@@body", "@@pending", "@@ctype", "@@error"] {
                c.define(key, hidden(&o, key), false);
            }
            // A body still coming reaches the copy too.
            if !hidden(&o, "@@pending").is_nullish() {
                let mut clones = match hidden(&o, "@@clones") {
                    Value::Undefined => Vec::new(),
                    value => i.iterate(&value)?,
                };
                clones.push(copy.clone());
                o.define("@@clones", i.array(clones), false);
            }
        }
        Ok(copy)
    });
    constructor(i, "Response", &response_proto, |i, this, a| {
        let o = this_object(i, this)?;
        let body = arg(a, 0);
        let (bytes, kind) = match &body {
            Value::Undefined | Value::Null => (Vec::new(), None),
            Value::Object(blob) if blob_bytes(blob).is_some() => {
                let kind = match hidden(blob, "@@blobtype") {
                    Value::String(k) if !k.is_empty() => Some(k.to_string()),
                    _ => None,
                };
                (blob_bytes(blob).unwrap_or_default(), kind)
            }
            value => match network::bytes_of(i, value)? {
                Some(bytes) => (bytes, None),
                None => match body_of(i, value)? {
                    Some((text, kind)) => (text.into_bytes(), kind),
                    None => (Vec::new(), None),
                },
            },
        };
        let init = arg(a, 1);
        let mut status = 200.0;
        let mut status_text = String::new();
        let mut headers = Vec::new();
        if let Value::Object(_) = &init {
            if let value @ Value::Number(_) = i.get(&init, "status")? {
                status = i.to_number(&value)?;
            }
            let text = i.get(&init, "statusText")?;
            if !text.is_nullish() {
                status_text = i.to_string(&text)?.to_string();
            }
            let given = i.get(&init, "headers")?;
            headers = pairs_from(i, &given)?;
        }
        if let Some(kind) = &kind
            && !headers.iter().any(|(n, _)| n.eq_ignore_ascii_case("content-type"))
        {
            headers.push((String::from("content-type"), kind.clone()));
        }
        o.define("status", Value::Number(status), true);
        o.define("ok", Value::Bool((200.0..300.0).contains(&status)), true);
        o.define("statusText", Value::string(status_text), true);
        o.define("url", Value::str(""), true);
        o.define("redirected", Value::Bool(false), true);
        o.define("type", Value::str("default"), true);
        o.define("bodyUsed", Value::Bool(false), true);
        let content_type = headers.iter().find(|(n, _)| n.eq_ignore_ascii_case("content-type")).map(|(_, v)| v.clone()).unwrap_or_default();
        o.define("@@ctype", Value::string(content_type), false);
        if !o.borrow().props.iter().any(|(k, _)| &**k == "headers") || !headers.is_empty() {
            let made = new_with(i, "Headers", Vec::new())?;
            if let Value::Object(h) = &made {
                let list: Vec<(String, String)> = headers.into_iter().map(|(n, v)| (n.to_ascii_lowercase(), v)).collect();
                set_pairs(i, h, &list);
            }
            o.define("headers", made, true);
        }
        o.define("@@body", Value::string(binary_string(&bytes)), false);
        Ok(this.clone())
    });

    // Request (what `fetch` can be given instead of an address).
    let request_proto = Obj::new(Some(object.clone()), Kind::Plain);
    method(i, &request_proto, "text", 0, |i, this, _| read_response(i, this, BodyAs::Text));
    method(i, &request_proto, "json", 0, |i, this, _| read_response(i, this, BodyAs::Json));
    method(i, &request_proto, "clone", 0, |i, this, _| new_with(i, "Request", vec![this.clone()]));
    constructor(i, "Request", &request_proto, |i, this, a| {
        let o = this_object(i, this)?;
        let page = shared(i)?;
        let (request, mode, signal) = fetch_request(i, &page, a)?;
        o.define("@@request", Value::Bool(true), false);
        o.define("url", Value::string(request.url.clone()), true);
        o.define("method", Value::string(request.method.clone()), true);
        let headers = new_with(i, "Headers", Vec::new())?;
        if let Value::Object(h) = &headers {
            let list: Vec<(String, String)> = request.headers.iter().map(|(n, v)| (n.to_ascii_lowercase(), v.clone())).collect();
            set_pairs(i, h, &list);
        }
        o.define("headers", headers, true);
        let credentials = match mode {
            Credentials::Omit => "omit",
            Credentials::SameOrigin => "same-origin",
            Credentials::Include => "include",
        };
        o.define("credentials", Value::str(credentials), true);
        o.define("signal", signal, true);
        o.define("mode", Value::str("cors"), true);
        o.define("cache", Value::str("default"), true);
        o.define("redirect", Value::str("follow"), true);
        o.define("bodyUsed", Value::Bool(false), true);
        let body = request.body.unwrap_or_default();
        o.define("@@reqbody", if body.is_empty() { Value::Undefined } else { Value::string(body.clone()) }, false);
        o.define("@@body", Value::string(binary_string(body.as_bytes())), false);
        Ok(this.clone())
    });

    // fetch: a promise, settled once the answer's head is in.
    method(i, &global, "fetch", 1, |i, _, a| {
        let page = shared(i)?;
        let promise = i.new_promise();
        let (request, mode, signal) = match fetch_request(i, &page, a) {
            Ok(found) => found,
            Err(thrown) => {
                i.settle(&promise, thrown, true);
                return Ok(Value::Object(promise));
            }
        };
        // Already aborted: never sent.
        if let Value::Object(signal) = &signal
            && truthy(&hidden(signal, "@@aborted"))
        {
            let reason = hidden(signal, "@@reason");
            i.settle(&promise, reason, true);
            return Ok(Value::Object(promise));
        }
        match network::begin(i, &page, request, mode, "fetch", Purpose::Fetch { promise: promise.clone(), response: None }) {
            Ok(id) => {
                if let Value::Object(signal) = &signal {
                    let mut ids = match hidden(signal, "@@requests") {
                        Value::Undefined => Vec::new(),
                        value => i.iterate(&value)?,
                    };
                    ids.push(Value::Number(id as f64));
                    signal.define("@@requests", i.array(ids), false);
                }
            }
            Err(problem) => {
                page.borrow_mut().log(&problem);
                let error = i.error("TypeError", "Failed to fetch");
                i.settle(&promise, error, true);
            }
        }
        Ok(Value::Object(promise))
    });

    install_abort(i, &object);
    install_url(i, &object);
    install_xhr(i, &object);
    install_websocket(i, &object);
    install_cookie(i, page);
}

/// Blob: bytes, and their type.
fn install_blob(i: &mut Interp, object: &Obj) {
    let proto = Obj::new(Some(object.clone()), Kind::Plain);
    method(i, &proto, "text", 0, |i, this, _| {
        let o = this_object(i, this)?;
        let bytes = blob_bytes(&o).unwrap_or_default();
        Ok(settled(i, Ok(Value::string(decode_text(&bytes, "")))))
    });
    method(i, &proto, "arrayBuffer", 0, |i, this, _| {
        let o = this_object(i, this)?;
        let bytes = blob_bytes(&o).unwrap_or_default();
        let outcome = network::array_buffer(i, &bytes);
        Ok(settled(i, outcome))
    });
    method(i, &proto, "slice", 3, |i, this, a| {
        let o = this_object(i, this)?;
        let bytes = blob_bytes(&o).unwrap_or_default();
        let len = bytes.len() as f64;
        let place = |i: &mut Interp, value: Value, default: f64| -> Thrown<usize> {
            if value.is_nullish() {
                return Ok(default as usize);
            }
            let n = i.to_number(&value)?;
            let n = if n < 0.0 { (len + n).max(0.0) } else { n.min(len) };
            Ok(n as usize)
        };
        let start = place(i, arg(a, 0), 0.0)?;
        let end = place(i, arg(a, 1), len)?.max(start);
        let kind = match arg(a, 2) {
            Value::Undefined => String::new(),
            value => i.to_string(&value)?.to_string(),
        };
        Ok(Value::Object(new_blob(i, bytes[start..end].to_vec(), &kind)?))
    });
    constructor(i, "Blob", &proto, |i, this, a| {
        let o = this_object(i, this)?;
        let mut bytes = Vec::new();
        let parts = arg(a, 0);
        if !parts.is_nullish() {
            for part in i.iterate(&parts)? {
                match network::bytes_of(i, &part)? {
                    Some(more) => bytes.extend(more),
                    None => bytes.extend(i.to_string(&part)?.as_bytes()),
                }
            }
        }
        let options = arg(a, 1);
        let kind = match &options {
            Value::Object(_) => match i.get(&options, "type")? {
                Value::Undefined => String::new(),
                value => i.to_string(&value)?.to_string(),
            },
            _ => String::new(),
        };
        set_blob(&o, &bytes, &kind);
        Ok(this.clone())
    });
}

/// AbortController and AbortSignal: aborting stops the `fetch`es that
/// were given the signal (their promises reject with an AbortError).
fn install_abort(i: &mut Interp, object: &Obj) {
    let signal_proto = Obj::new(Some(object.clone()), Kind::Plain);
    install_listeners(i, &signal_proto);
    method(i, &signal_proto, "throwIfAborted", 0, |i, this, _| {
        let o = this_object(i, this)?;
        if truthy(&hidden(&o, "@@aborted")) {
            return Err(hidden(&o, "@@reason"));
        }
        Ok(Value::Undefined)
    });
    constructor(i, "AbortSignal", &signal_proto, |i, this, _| {
        let o = this_object(i, this)?;
        o.define("aborted", Value::Bool(false), true);
        o.define("reason", Value::Undefined, true);
        o.define("onabort", Value::Null, true);
        Ok(this.clone())
    });
    // AbortSignal.abort(reason), AbortSignal.timeout(ms).
    if let Ok(Value::Object(signal_class)) = i.get(&Value::Object(i.global.clone()), "AbortSignal") {
        method(i, &signal_class, "abort", 1, |i, _, a| {
            let signal = new_with(i, "AbortSignal", Vec::new())?;
            if let Value::Object(s) = &signal {
                abort_signal(i, s, arg(a, 0));
            }
            Ok(signal)
        });
        method(i, &signal_class, "timeout", 1, |i, _, a| {
            let signal = new_with(i, "AbortSignal", Vec::new())?;
            let ms = i.to_number(&arg(a, 0))?.max(0.0);
            let fire: Captured = |i, d, _, _| {
                if let Some(Value::Object(s)) = d.first() {
                    let reason = dom_exception(i, "TimeoutError", "signal timed out", 23);
                    abort_signal(i, s, reason);
                }
                Ok(Value::Undefined)
            };
            let callback = i.captured("timeout", 0, fire, vec![signal.clone()]);
            let id = i.queue.next_timer;
            i.queue.next_timer += 1;
            let due = i.queue.time + ms;
            i.queue.timers.push(Timer { id, due, callback, args: Vec::new(), every: None });
            Ok(signal)
        });
    }
    let controller_proto = Obj::new(Some(object.clone()), Kind::Plain);
    method(i, &controller_proto, "abort", 1, |i, this, a| {
        let signal = i.get(this, "signal")?;
        if let Value::Object(s) = &signal {
            abort_signal(i, s, arg(a, 0));
        }
        Ok(Value::Undefined)
    });
    constructor(i, "AbortController", &controller_proto, |i, this, _| {
        let o = this_object(i, this)?;
        let signal = new_with(i, "AbortSignal", Vec::new())?;
        o.define("signal", signal, true);
        Ok(this.clone())
    });
}

/// Aborts `signal` (once): its requests stop, and it fires `abort`.
fn abort_signal(i: &mut Interp, signal: &Obj, reason: Value) {
    if truthy(&hidden(signal, "@@aborted")) {
        return;
    }
    let reason = if matches!(reason, Value::Undefined) { dom_exception(i, "AbortError", "signal is aborted without reason", 20) } else { reason };
    signal.define("@@aborted", Value::Bool(true), false);
    signal.define("@@reason", reason.clone(), false);
    signal.define("aborted", Value::Bool(true), true);
    signal.define("reason", reason.clone(), true);
    let ids: Vec<u64> = match i.iterate(&hidden(signal, "@@requests")) {
        Ok(values) => values.iter().filter_map(|v| if let Value::Number(n) = v { Some(*n as u64) } else { None }).collect(),
        Err(_) => Vec::new(),
    };
    if let Ok(page) = shared(i) {
        network::abort(i, &page, &ids, &reason);
    }
    fire_on(i, signal, "abort", Vec::new());
}

/// A form's fields, as it would send them: named boxes, ticked boxes,
/// chosen options.
fn form_pairs(page: &Shared, form: NodeId) -> Vec<(String, String)> {
    let p = page.borrow();
    let tree = &p.tree;
    let mut out = Vec::new();
    for node in tree.descendants(form) {
        let Some(name) = tree.attribute(node, "name").filter(|n| !n.is_empty()) else { continue };
        let kind = tree.attribute(node, "type").unwrap_or("text").to_ascii_lowercase();
        let value = match tree.name(node) {
            Some("input") if matches!(kind.as_str(), "checkbox" | "radio") => {
                if tree.attribute(node, "checked").is_none() {
                    continue;
                }
                tree.attribute(node, "value").unwrap_or("on").to_string()
            }
            Some("input") if matches!(kind.as_str(), "submit" | "button" | "reset" | "image" | "file") => continue,
            Some("input") => tree.attribute(node, "value").unwrap_or("").to_string(),
            Some("textarea") => tree.text_content(node),
            Some("select") => {
                let options = tree.by_name(node, "option");
                let chosen = options.iter().copied().find(|&o| tree.attribute(o, "selected").is_some()).or_else(|| options.first().copied());
                chosen.map(|o| tree.attribute(o, "value").map_or_else(|| tree.words(o), ToString::to_string)).unwrap_or_default()
            }
            _ => continue,
        };
        out.push((name.to_string(), value));
    }
    out
}

fn install_url(i: &mut Interp, object: &Obj) {
    let proto = Obj::new(Some(object.clone()), Kind::Plain);
    for name in ["toString", "toJSON"] {
        method(i, &proto, name, 0, |i, this, _| i.get(this, "href"));
    }
    constructor(i, "URL", &proto, |i, this, a| {
        let o = this_object(i, this)?;
        let text = text_arg(i, a, 0)?;
        let base = match arg(a, 1) {
            Value::Undefined => None,
            other => Some(i.to_string(&other)?.to_string()),
        };
        let (text, hash) = match text.split_once('#') {
            Some((t, h)) => (t.to_string(), format!("#{h}")),
            None => (text, String::new()),
        };
        let url = match &base {
            Some(base) => resolve(base, &text),
            None => Url::parse(&text).map(|u| u.to_string()),
        };
        let Some(url) = url.and_then(|u| Url::parse(&u)) else {
            return Err(i.error("TypeError", format!("Failed to construct 'URL': Invalid URL '{text}'")));
        };
        let (path, query) = url.path.split_once('?').map_or((url.path.as_str(), ""), |(p, q)| (p, q));
        let search = if query.is_empty() { String::new() } else { format!("?{query}") };
        let href = format!("{url}{hash}");
        let port = url.authority.split_once(':').map(|(_, p)| p.to_string()).unwrap_or_default();
        for (key, value) in [
            ("href", href),
            ("protocol", format!("{}:", url.scheme)),
            ("host", url.authority.clone()),
            ("hostname", url.host().to_string()),
            ("port", port),
            ("pathname", path.to_string()),
            ("search", search.clone()),
            ("hash", hash),
            ("origin", format!("{}://{}", url.scheme, url.authority)),
            ("username", String::new()),
            ("password", String::new()),
        ] {
            o.define(key, Value::string(value), true);
        }
        let params = new_with(i, "URLSearchParams", vec![Value::string(search)])?;
        o.define("searchParams", params, true);
        Ok(this.clone())
    });
    // URL.canParse
    let url = i.get(&Value::Object(i.global.clone()), "URL").unwrap_or(Value::Undefined);
    if let Value::Object(url) = url {
        method(i, &url, "canParse", 1, |i, _, a| {
            let text = text_arg(i, a, 0)?;
            Ok(Value::Bool(Url::parse(&text).is_some()))
        });
    }
}

// XMLHttpRequest.

fn set_ready(xhr: &Obj, state: u8) {
    xhr.define("readyState", Value::Number(state as f64), true);
}

fn ready_state(xhr: &Obj) -> u8 {
    match hidden(xhr, "readyState") {
        Value::Number(n) => n as u8,
        _ => 0,
    }
}

/// A ProgressEvent's numbers.
fn progress(loaded: usize, total: Option<usize>) -> Vec<(&'static str, Value)> {
    vec![
        ("loaded", Value::Number(loaded as f64)),
        ("total", Value::Number(total.unwrap_or(0) as f64)),
        ("lengthComputable", Value::Bool(total.is_some())),
    ]
}

fn total_of(xhr: &Obj) -> Option<usize> {
    match hidden(xhr, "@@total") {
        Value::Number(n) => Some(n as usize),
        _ => None,
    }
}

/// The answer's head came for an XMLHttpRequest.
pub(crate) fn xhr_head(i: &mut Interp, xhr: &Obj, reply: &Reply) {
    xhr.define("status", Value::Number(reply.status as f64), true);
    xhr.define("statusText", Value::string(reply.status_text.clone()), true);
    xhr.define("responseURL", Value::string(reply.url.clone()), true);
    let list = pair_values(i, &reply.headers);
    xhr.define("@@reply", i.array(list), false);
    xhr.define("@@ctype", Value::string(reply.header("content-type").unwrap_or("").to_string()), false);
    if let Some(total) = reply.header("content-length").and_then(|l| l.trim().parse::<usize>().ok()) {
        xhr.define("@@total", Value::Number(total as f64), false);
    }
    set_ready(xhr, 2);
    fire_on(i, xhr, "readystatechange", Vec::new());
}

/// More of an XMLHttpRequest's body came (`loaded` bytes so far; `text`,
/// all of it as text).
pub(crate) fn xhr_progress(i: &mut Interp, xhr: &Obj, loaded: usize, text: &str) {
    if ready_state(xhr) < 2 {
        return;
    }
    if is_text_type(i, xhr) {
        xhr.define("responseText", Value::str(text), true);
    }
    set_ready(xhr, 3);
    fire_on(i, xhr, "readystatechange", Vec::new());
    let total = total_of(xhr);
    fire_on(i, xhr, "progress", progress(loaded, total));
}

fn is_text_type(i: &mut Interp, xhr: &Obj) -> bool {
    let kind = i.get(&Value::Object(xhr.clone()), "responseType").unwrap_or(Value::Undefined);
    matches!(&kind, Value::String(k) if k.is_empty() || &**k == "text") || matches!(kind, Value::Undefined)
}

/// An XMLHttpRequest's body has all come.
pub(crate) fn xhr_done(i: &mut Interp, xhr: &Obj, body: &[u8], content_type: &str) {
    xhr.define("@@id", Value::Undefined, false);
    let this = Value::Object(xhr.clone());
    let text = decode_text(body, content_type);
    if ready_state(xhr) < 3 {
        if is_text_type(i, xhr) {
            xhr.define("responseText", Value::string(text.clone()), true);
        }
        set_ready(xhr, 3);
        fire_on(i, xhr, "readystatechange", Vec::new());
    }
    let kind = match i.get(&this, "responseType") {
        Ok(Value::String(k)) => k.to_string(),
        _ => String::new(),
    };
    let response = match kind.as_str() {
        "json" => json_parse(i, &text).unwrap_or(Value::Null),
        "arraybuffer" => network::array_buffer(i, body).unwrap_or(Value::Null),
        "blob" => new_blob(i, body.to_vec(), content_type.split(';').next().unwrap_or("").trim()).map(Value::Object).unwrap_or(Value::Null),
        "document" => Value::Null,
        _ => {
            xhr.define("responseText", Value::string(text.clone()), true);
            Value::string(text)
        }
    };
    xhr.define("response", response, true);
    set_ready(xhr, 4);
    fire_on(i, xhr, "readystatechange", Vec::new());
    let total = total_of(xhr).or(Some(body.len()));
    fire_on(i, xhr, "load", progress(body.len(), total));
    fire_on(i, xhr, "loadend", progress(body.len(), total));
}

/// An XMLHttpRequest failed, was aborted or timed out (`kind`: "error",
/// "abort" or "timeout").
pub(crate) fn xhr_failed(i: &mut Interp, xhr: &Obj, kind: &str) {
    xhr.define("@@id", Value::Undefined, false);
    xhr.define("status", Value::Number(0.0), true);
    xhr.define("statusText", Value::str(""), true);
    xhr.define("response", if kind == "abort" { Value::str("") } else { Value::Null }, true);
    set_ready(xhr, 4);
    fire_on(i, xhr, "readystatechange", Vec::new());
    fire_on(i, xhr, kind, progress(0, None));
    fire_on(i, xhr, "loadend", progress(0, None));
    if kind == "abort" {
        set_ready(xhr, 0);
    }
}

fn install_xhr(i: &mut Interp, object: &Obj) {
    let proto = Obj::new(Some(object.clone()), Kind::Plain);
    for (name, value) in [("UNSENT", 0.0), ("OPENED", 1.0), ("HEADERS_RECEIVED", 2.0), ("LOADING", 3.0), ("DONE", 4.0)] {
        proto.define(name, Value::Number(value), false);
    }
    install_listeners(i, &proto);
    method(i, &proto, "open", 2, |i, this, a| {
        let o = this_object(i, this)?;
        let page = shared(i)?;
        // Opening again stops what was sent.
        if let Value::Number(id) = hidden(&o, "@@id") {
            network::cancel(&page, id as u64);
            o.define("@@id", Value::Undefined, false);
        }
        let method = text_arg(i, a, 0)?;
        let upper = method.to_ascii_uppercase();
        let method = if matches!(upper.as_str(), "GET" | "HEAD" | "POST" | "PUT" | "DELETE" | "OPTIONS" | "PATCH") { upper } else { method };
        let address = text_arg(i, a, 1)?;
        let base = page.borrow().url.clone();
        let url = resolve(&base, &address).unwrap_or(address);
        let url = url.split('#').next().unwrap_or("").to_string();
        let asynchronous = a.len() < 3 || truthy(&a[2]);
        o.define("@@method", Value::string(method), false);
        o.define("@@url", Value::string(url), false);
        o.define("@@async", Value::Bool(asynchronous), false);
        o.define("@@total", Value::Undefined, false);
        set_pairs(i, &o, &[]);
        o.define("@@reply", i.array(Vec::new()), false);
        o.define("status", Value::Number(0.0), true);
        o.define("statusText", Value::str(""), true);
        o.define("responseText", Value::str(""), true);
        o.define("response", Value::str(""), true);
        o.define("responseURL", Value::str(""), true);
        set_ready(&o, 1);
        fire_on(i, &o, "readystatechange", Vec::new());
        Ok(Value::Undefined)
    });
    method(i, &proto, "setRequestHeader", 2, |i, this, a| {
        let o = this_object(i, this)?;
        if ready_state(&o) != 1 {
            return i.throw("Error", "Failed to execute 'setRequestHeader' on 'XMLHttpRequest': The object's state must be OPENED.");
        }
        let (name, value) = (text_arg(i, a, 0)?, text_arg(i, a, 1)?);
        let mut list = pairs(i, &o)?;
        match list.iter_mut().find(|(n, _)| n.eq_ignore_ascii_case(&name)) {
            Some((_, existing)) => *existing = format!("{existing}, {value}"),
            None => list.push((name, value)),
        }
        set_pairs(i, &o, &list);
        Ok(Value::Undefined)
    });
    method(i, &proto, "send", 1, |i, this, a| {
        let o = this_object(i, this)?;
        let page = shared(i)?;
        if ready_state(&o) != 1 || !hidden(&o, "@@id").is_nullish() {
            return i.throw("Error", "Failed to execute 'send' on 'XMLHttpRequest': The object's state must be OPENED.");
        }
        let method = i.to_string(&hidden(&o, "@@method"))?.to_string();
        let url = i.to_string(&hidden(&o, "@@url"))?.to_string();
        let mut headers = pairs(i, &o)?;
        let mut body = None;
        if !matches!(method.as_str(), "GET" | "HEAD")
            && let Some((text, kind)) = body_of(i, &arg(a, 0))?
        {
            if let Some(kind) = kind
                && !headers.iter().any(|(n, _)| n.eq_ignore_ascii_case("content-type"))
            {
                headers.push((String::from("content-type"), kind));
            }
            body = Some(text);
        }
        let mode = if truthy(&i.get(this, "withCredentials")?) { Credentials::Include } else { Credentials::SameOrigin };
        let request = Request { method, url, headers, body, credentials: false };
        let asynchronous = truthy(&hidden(&o, "@@async"));
        match network::begin(i, &page, request, mode, "XMLHttpRequest", Purpose::Xhr { xhr: o.clone() }) {
            Ok(id) => {
                o.define("@@id", Value::Number(id as f64), false);
                fire_on(i, &o, "loadstart", progress(0, None));
                if asynchronous {
                    // A timeout, if the script set one.
                    let timeout = i.get(this, "timeout")?;
                    let ms = i.to_number(&timeout).unwrap_or(0.0);
                    if ms > 0.0 {
                        let expire: Captured = |i, d, _, _| {
                            let (Some(Value::Object(xhr)), Some(Value::Number(id))) = (d.first(), d.get(1)) else { return Ok(Value::Undefined) };
                            if matches!(hidden(xhr, "@@id"), Value::Number(n) if n == *id) {
                                let page = shared(i)?;
                                network::cancel(&page, *id as u64);
                                xhr_failed(i, xhr, "timeout");
                            }
                            Ok(Value::Undefined)
                        };
                        let callback = i.captured("timeout", 0, expire, vec![this.clone(), Value::Number(id as f64)]);
                        let timer = i.queue.next_timer;
                        i.queue.next_timer += 1;
                        let due = i.queue.time + ms;
                        i.queue.timers.push(Timer { id: timer, due, callback, args: Vec::new(), every: None });
                    }
                } else {
                    // Waiting for it: the network is asked until it's here.
                    if !network::wait_until_done(i, &page, id, SYNC_TRIES) {
                        network::cancel(&page, id);
                        xhr_failed(i, &o, "timeout");
                    }
                }
            }
            Err(problem) => {
                page.borrow_mut().log(&problem);
                if asynchronous {
                    // (Its error comes after the script, as in browsers.)
                    let fail: Captured = |i, d, _, _| {
                        if let Some(Value::Object(xhr)) = d.first() {
                            xhr_failed(i, xhr, "error");
                        }
                        Ok(Value::Undefined)
                    };
                    let function = i.captured("fail", 0, fail, vec![this.clone()]);
                    i.queue.jobs.push_back(genesis_js::promise::Job::Call { function, this: Value::Undefined, args: Vec::new() });
                } else {
                    xhr_failed(i, &o, "error");
                    let url = i.to_string(&hidden(&o, "@@url"))?.to_string();
                    return Err(dom_exception(i, "NetworkError", &format!("Failed to execute 'send' on 'XMLHttpRequest': Failed to load '{url}'."), 19));
                }
            }
        }
        Ok(Value::Undefined)
    });
    method(i, &proto, "getResponseHeader", 1, |i, this, a| {
        let o = this_object(i, this)?;
        let name = text_arg(i, a, 0)?.to_ascii_lowercase();
        let list = hidden(&o, "@@reply");
        let mut values = Vec::new();
        if !list.is_nullish() {
            for pair in i.iterate(&list)? {
                let n = i.get(&pair, "0")?;
                if i.to_string(&n)?.to_ascii_lowercase() == name {
                    let v = i.get(&pair, "1")?;
                    values.push(i.to_string(&v)?.to_string());
                }
            }
        }
        Ok(if values.is_empty() { Value::Null } else { Value::string(values.join(", ")) })
    });
    method(i, &proto, "getAllResponseHeaders", 0, |i, this, _| {
        let o = this_object(i, this)?;
        let list = hidden(&o, "@@reply");
        let mut text = String::new();
        if !list.is_nullish() {
            for pair in i.iterate(&list)? {
                let n = i.get(&pair, "0")?;
                let v = i.get(&pair, "1")?;
                text.push_str(&format!("{}: {}\r\n", i.to_string(&n)?.to_ascii_lowercase(), i.to_string(&v)?));
            }
        }
        Ok(Value::string(text))
    });
    method(i, &proto, "abort", 0, |i, this, _| {
        let o = this_object(i, this)?;
        if let Value::Number(id) = hidden(&o, "@@id") {
            let page = shared(i)?;
            network::cancel(&page, id as u64);
            xhr_failed(i, &o, "abort");
        } else {
            set_ready(&o, 0);
        }
        Ok(Value::Undefined)
    });
    method(i, &proto, "overrideMimeType", 1, |_, _, _| Ok(Value::Undefined));
    constructor(i, "XMLHttpRequest", &proto, |i, this, _| {
        let o = this_object(i, this)?;
        for (key, value) in [
            ("readyState", Value::Number(0.0)),
            ("status", Value::Number(0.0)),
            ("statusText", Value::str("")),
            ("responseText", Value::str("")),
            ("response", Value::str("")),
            ("responseType", Value::str("")),
            ("responseURL", Value::str("")),
            ("responseXML", Value::Null),
            ("withCredentials", Value::Bool(false)),
            ("timeout", Value::Number(0.0)),
        ] {
            o.define(key, value, true);
        }
        // Uploads' progress isn't told, but scripts may listen for it.
        let upload = i.object();
        for name in ["addEventListener", "removeEventListener"] {
            method(i, &upload, name, 2, |_, _, _| Ok(Value::Undefined));
        }
        o.define("upload", Value::Object(upload), true);
        Ok(this.clone())
    });
}

// WebSocket.

fn socket_state(socket: &Obj) -> u8 {
    match hidden(socket, "readyState") {
        Value::Number(n) => n as u8,
        _ => 3,
    }
}

fn socket_id(socket: &Obj) -> Option<u64> {
    match hidden(socket, "@@id") {
        Value::Number(n) => Some(n as u64),
        _ => None,
    }
}

/// A WebSocket's address: ws:// and wss:// (or http:// and https://, which
/// mean the same), with no fragment. Returns it as written (ws or wss)
/// and as the browser asks for it (http or https).
fn socket_address(i: &Interp, base: &str, text: &str) -> Thrown<(String, String)> {
    let syntax = |why: &str| dom_exception(i, "SyntaxError", &format!("Failed to construct 'WebSocket': {why}"), 12);
    if text.contains('#') {
        return Err(syntax(&format!("The URL contains a fragment identifier ('{text}'). Fragment identifiers are not allowed in WebSocket URLs.")));
    }
    let lower = text.trim().to_ascii_lowercase();
    let (secure, rest) = if let Some(rest) = lower.strip_prefix("wss://").map(|_| &text.trim()[6..]) {
        (true, rest.to_string())
    } else if let Some(rest) = lower.strip_prefix("ws://").map(|_| &text.trim()[5..]) {
        (false, rest.to_string())
    } else if lower.starts_with("https://") || lower.starts_with("http://") || !lower.contains("://") {
        // http(s), or relative to the page.
        let absolute = resolve(base, text.trim()).ok_or_else(|| syntax(&format!("The URL '{text}' is invalid.")))?;
        let secure = absolute.starts_with("https://");
        let rest = absolute.split_once("://").map(|(_, r)| r.to_string()).unwrap_or_default();
        (secure, rest)
    } else {
        return Err(syntax(&format!("The URL's scheme must be either 'http', 'https', 'ws', or 'wss'. '{}' is not allowed.", lower.split("://").next().unwrap_or(""))));
    };
    let http = format!("{}://{rest}", if secure { "https" } else { "http" });
    let Some(parsed) = Url::parse(&http) else { return Err(syntax(&format!("The URL '{text}' is invalid."))) };
    let written = format!("{}://{}{}", if secure { "wss" } else { "ws" }, parsed.authority, parsed.path);
    Ok((written, parsed.to_string()))
}

fn install_websocket(i: &mut Interp, object: &Obj) {
    let proto = Obj::new(Some(object.clone()), Kind::Plain);
    for (name, value) in [("CONNECTING", 0.0), ("OPEN", 1.0), ("CLOSING", 2.0), ("CLOSED", 3.0)] {
        proto.define(name, Value::Number(value), false);
    }
    install_listeners(i, &proto);
    method(i, &proto, "send", 1, |i, this, a| {
        let o = this_object(i, this)?;
        let state = socket_state(&o);
        if state == 0 {
            return Err(dom_exception(i, "InvalidStateError", "Failed to execute 'send' on 'WebSocket': Still in CONNECTING state.", 11));
        }
        let data = arg(a, 0);
        let message = match network::bytes_of(i, &data)? {
            Some(bytes) => Message::Binary(bytes),
            None => Message::Text(i.to_string(&data)?.to_string()),
        };
        let size = match &message {
            Message::Text(t) => t.len(),
            Message::Binary(b) => b.len(),
        };
        if state != 1 {
            // Closing or closed: counted, but not sent.
            let buffered = i.get(this, "bufferedAmount").ok().and_then(|v| if let Value::Number(n) = v { Some(n) } else { None }).unwrap_or(0.0);
            o.define("bufferedAmount", Value::Number(buffered + size as f64), true);
            return Ok(Value::Undefined);
        }
        if let Some(id) = socket_id(&o) {
            let page = shared(i)?;
            network::socket_send(i, &page, id, message);
        }
        Ok(Value::Undefined)
    });
    method(i, &proto, "close", 2, |i, this, a| {
        let o = this_object(i, this)?;
        let code = match arg(a, 0) {
            Value::Undefined => None,
            value => {
                let code = i.to_number(&value)?;
                if !(0.0..65536.0).contains(&code) || !websocket::script_close_code(code as u16) {
                    return Err(dom_exception(
                        i,
                        "InvalidAccessError",
                        &format!("Failed to execute 'close' on 'WebSocket': The close code must be either 1000, or between 3000 and 4999. {code} is neither."),
                        15,
                    ));
                }
                Some(code as u16)
            }
        };
        let reason = match arg(a, 1) {
            Value::Undefined => String::new(),
            value => i.to_string(&value)?.to_string(),
        };
        if reason.len() > 123 {
            return Err(dom_exception(i, "SyntaxError", "Failed to execute 'close' on 'WebSocket': The close reason must not be greater than 123 UTF-8 bytes.", 12));
        }
        if socket_state(&o) >= 2 {
            return Ok(Value::Undefined);
        }
        o.define("readyState", Value::Number(2.0), true);
        if let Some(id) = socket_id(&o) {
            let page = shared(i)?;
            network::socket_close(i, &page, id, code, reason);
        }
        Ok(Value::Undefined)
    });
    constructor(i, "WebSocket", &proto, |i, this, a| {
        let o = this_object(i, this)?;
        let page = shared(i)?;
        let page_url = page.borrow().url.clone();
        let text = text_arg(i, a, 0)?;
        let (written, http) = socket_address(i, &page_url, &text)?;
        // Subprotocols: one, or a list of them, each once.
        let mut protocols = Vec::new();
        match arg(a, 1) {
            Value::Undefined => {}
            Value::Object(list) if matches!(list.borrow().kind, Kind::Array(_)) => {
                for item in i.iterate(&Value::Object(list.clone()))? {
                    protocols.push(i.to_string(&item)?.to_string());
                }
            }
            value => protocols.push(i.to_string(&value)?.to_string()),
        }
        for (n, protocol) in protocols.iter().enumerate() {
            if !websocket::protocol_name(protocol) || protocols[..n].contains(protocol) {
                return Err(dom_exception(i, "SyntaxError", &format!("Failed to construct 'WebSocket': The subprotocol '{protocol}' is invalid, or given twice."), 12));
            }
        }
        let target = Url::parse(&http);
        let from = Url::parse(&page_url);
        if from.as_ref().is_some_and(|f| f.scheme == "https") && http.starts_with("http://") {
            return Err(dom_exception(
                i,
                "SecurityError",
                &format!("Failed to construct 'WebSocket': An insecure WebSocket connection may not be initiated from a page loaded over HTTPS ('{written}')."),
                18,
            ));
        }
        for (key, value) in [
            ("url", Value::string(written.clone())),
            ("readyState", Value::Number(0.0)),
            ("protocol", Value::str("")),
            ("extensions", Value::str("")),
            ("bufferedAmount", Value::Number(0.0)),
            ("binaryType", Value::str("blob")),
            ("onopen", Value::Null),
            ("onmessage", Value::Null),
            ("onerror", Value::Null),
            ("onclose", Value::Null),
        ] {
            o.define(key, value, true);
        }
        let blocked = from.as_ref().is_none_or(|f| !private(f.host())) && target.as_ref().is_some_and(|t| private(t.host()));
        let opened = if blocked {
            Err(format!("Access to '{written}' was blocked: a site on the internet can't reach the local network."))
        } else {
            network::socket_open(i, &page, &o, http, protocols)
        };
        match opened {
            Ok(id) => o.define("@@id", Value::Number(id as f64), false),
            Err(problem) => {
                // It fails after the script, as a connection that can't be
                // made does.
                page.borrow_mut().log(&format!("WebSocket connection to '{written}' failed: {problem}"));
                let fail: Captured = |i, d, _, _| {
                    if let Some(Value::Object(socket)) = d.first() {
                        socket_down(i, socket, 1006, "", false, true);
                    }
                    Ok(Value::Undefined)
                };
                let function = i.captured("fail", 0, fail, vec![this.clone()]);
                i.queue.jobs.push_back(genesis_js::promise::Job::Call { function, this: Value::Undefined, args: Vec::new() });
            }
        }
        Ok(this.clone())
    });
    if let Ok(Value::Object(class)) = i.get(&Value::Object(i.global.clone()), "WebSocket") {
        for (name, value) in [("CONNECTING", 0.0), ("OPEN", 1.0), ("CLOSING", 2.0), ("CLOSED", 3.0)] {
            class.define(name, Value::Number(value), false);
        }
    }
}

/// WebSocket `id` is open.
pub(crate) fn socket_opened(i: &mut Interp, page: &Shared, id: u64, protocol: &str, extensions: &str) {
    let Some(socket) = network::socket_object(page, id) else { return };
    if socket_state(&socket) != 0 {
        return;
    }
    socket.define("readyState", Value::Number(1.0), true);
    socket.define("protocol", Value::str(protocol), true);
    socket.define("extensions", Value::str(extensions), true);
    fire_on(i, &socket, "open", Vec::new());
}

/// A message came on WebSocket `id`.
pub(crate) fn socket_message(i: &mut Interp, page: &Shared, id: u64, message: Message) {
    let Some(socket) = network::socket_object(page, id) else { return };
    if socket_state(&socket) != 1 {
        return;
    }
    let data = match message {
        Message::Text(text) => Value::string(text),
        Message::Binary(bytes) => {
            let kind = i.get(&Value::Object(socket.clone()), "binaryType").unwrap_or(Value::Undefined);
            if matches!(&kind, Value::String(k) if &**k == "arraybuffer") {
                network::array_buffer(i, &bytes).unwrap_or(Value::Null)
            } else {
                new_blob(i, bytes, "").map(Value::Object).unwrap_or(Value::Null)
            }
        }
    };
    let origin = match hidden(&socket, "url") {
        Value::String(url) => {
            let http = url.replacen("wss://", "https://", 1).replacen("ws://", "http://", 1);
            origin(&http).replacen("https://", "wss://", 1).replacen("http://", "ws://", 1)
        }
        _ => String::new(),
    };
    fire_on(i, &socket, "message", vec![("data", data), ("origin", Value::string(origin)), ("lastEventId", Value::str("")), ("ports", i.array(Vec::new()))]);
}

/// WebSocket `id` closed.
pub(crate) fn socket_closed(i: &mut Interp, page: &Shared, id: u64, code: u16, reason: &str, clean: bool) {
    let Some(socket) = network::socket_object(page, id) else { return };
    network::socket_gone(page, id);
    socket_down(i, &socket, code, reason, clean, false);
}

/// WebSocket `id` failed: `error`, then closed.
pub(crate) fn socket_failed(i: &mut Interp, page: &Shared, id: u64) {
    let Some(socket) = network::socket_object(page, id) else { return };
    network::socket_gone(page, id);
    socket_down(i, &socket, 1006, "", false, true);
}

fn socket_down(i: &mut Interp, socket: &Obj, code: u16, reason: &str, clean: bool, error: bool) {
    if socket_state(socket) == 3 {
        return;
    }
    socket.define("readyState", Value::Number(3.0), true);
    if error {
        fire_on(i, socket, "error", Vec::new());
    }
    fire_on(i, socket, "close", vec![("code", Value::Number(code as f64)), ("reason", Value::str(reason)), ("wasClean", Value::Bool(clean))]);
}

/// `document.cookie`: the page's cookies (not HttpOnly ones), from the
/// browser's jar; setting it keeps one, as a response's Set-Cookie would.
fn install_cookie(i: &mut Interp, page: &Shared) {
    let document = match page.borrow().wrapper(DOCUMENT) {
        Some(document) => document,
        None => return,
    };
    let Some(proto) = document.proto() else { return };
    property(
        i,
        &proto,
        "cookie",
        |i, _, _| {
            let page = shared(i)?;
            let now = ((i.clock)() / 1000.0) as u64;
            let p = page.borrow();
            let (Some(jar), Some(url)) = (&p.jar, Url::parse(&p.url)) else { return Ok(Value::str("")) };
            Ok(Value::string(jar.borrow().for_script(&url, now)))
        },
        Some(|i, _, a| {
            let page = shared(i)?;
            let text = text_arg(i, a, 0)?;
            let now = ((i.clock)() / 1000.0) as u64;
            let mut p = page.borrow_mut();
            if let (Some(jar), Some(url)) = (p.jar.clone(), Url::parse(&p.url))
                && jar.borrow_mut().store_from_script(&url, &text, now)
            {
                p.cookies_changed = true;
            }
            Ok(Value::Undefined)
        }),
    );
}

/// Gives a page the browser's cookies (for `document.cookie`).
pub fn share_jar(page: &mut Page, jar: Rc<RefCell<Jar>>) {
    page.jar = Some(jar);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cookies::Context;
    use crate::dom;
    use crate::network::{Arrival, Outgoing};
    use crate::script::Scripts;
    use alloc::boxed::Box;

    type Log = Rc<RefCell<Vec<Request>>>;

    /// A pretend network: example.com's pages, and another site's.
    fn network(log: Log) -> Fetcher {
        Box::new(move |request: &Request| {
            log.borrow_mut().push(request.clone());
            let reply = |status: u16, headers: &[(&str, &str)], body: &str| {
                Ok(Reply {
                    status,
                    status_text: String::from(if status < 300 { "OK" } else { "Not Found" }),
                    headers: headers.iter().map(|(n, v)| (n.to_string(), v.to_string())).collect(),
                    body: body.as_bytes().to_vec(),
                    url: request.url.clone(),
                })
            };
            match (request.method.as_str(), request.url.as_str()) {
                ("GET", "https://example.com/data.json") => {
                    reply(200, &[("content-type", "application/json"), ("set-cookie", "a=b"), ("x-secret", "1")], r#"{"items":[1,2,3],"name":"Genesis"}"#)
                }
                (_, "https://example.com/echo") => reply(200, &[], &format!("{} {}", request.method, request.body.clone().unwrap_or_default())),
                ("GET", "https://other.example/open") => reply(200, &[("access-control-allow-origin", "*"), ("x-hidden", "1"), ("content-type", "text/plain")], "open"),
                ("GET", "https://other.example/closed") => reply(200, &[], "secret"),
                ("OPTIONS", "https://other.example/api") => {
                    reply(204, &[("access-control-allow-origin", "https://example.com"), ("access-control-allow-methods", "PUT"), ("access-control-allow-headers", "x-token")], "")
                }
                ("PUT", "https://other.example/api") => reply(200, &[("access-control-allow-origin", "https://example.com")], "put ok"),
                ("GET", "https://example.com/added.js") => reply(200, &[("content-type", "text/javascript")], "added = 'ran';"),
                _ => Err(String::from("no such page")),
            }
        })
    }

    fn page(html: &str) -> (Scripts, Log) {
        let log: Log = Rc::new(RefCell::new(Vec::new()));
        let mut scripts = Scripts::new(dom::parse(html), "https://example.com/app/");
        scripts.set_fetcher(network(log.clone()));
        scripts.run_page(&mut |_| None);
        (scripts, log)
    }

    fn eval(scripts: &mut Scripts, code: &str) -> String {
        let value = scripts.interp.run(code).unwrap_or_else(|e| panic!("{code}: {e}"));
        scripts.interp.display(&value)
    }

    #[test]
    fn fetch_reads_the_sites_own_answers() {
        let (mut s, log) = page("");
        eval(&mut s, "var got; fetch('/data.json').then(r => { got = [r.ok, r.status, r.headers.get('content-type'), r.headers.get('set-cookie')]; return r.json(); }).then(d => got.push(d.name, d.items.length))");
        assert_eq!(eval(&mut s, "got.join()"), "true,200,application/json,,Genesis,3");
        // The site's own: with its cookies, and no Origin for a GET.
        assert!(log.borrow()[0].credentials);
        assert!(log.borrow()[0].headers.is_empty());
        eval(
            &mut s,
            "var echoed; fetch('https://example.com/echo', { method: 'post', body: JSON.stringify({a: 1}), headers: { 'Content-Type': 'application/json', 'Cookie': 'x=1' } }).then(r => r.text()).then(t => echoed = t)",
        );
        assert_eq!(eval(&mut s, "echoed"), "POST {\"a\":1}");
        let last = log.borrow().last().unwrap().clone();
        assert!(last.headers.iter().any(|(n, v)| n == "Content-Type" && v == "application/json"));
        assert!(!last.headers.iter().any(|(n, _)| n.eq_ignore_ascii_case("cookie")), "scripts can't set Cookie");
        assert!(last.headers.iter().any(|(n, v)| n == "Origin" && v == "https://example.com"));
        // A body for a GET is refused.
        eval(&mut s, "var e; fetch('/echo', { body: 'x' }).catch(x => e = x.message)");
        assert_eq!(eval(&mut s, "e"), "Failed to execute 'fetch': Request with GET/HEAD method cannot have body.");
        // Read as a Blob, and a Request given instead of an address.
        eval(&mut s, "var b; fetch(new Request('/data.json')).then(r => r.blob()).then(blob => { b = blob.type + ' ' + blob.size; return blob.text(); }).then(t => b += ' ' + t.length)");
        assert_eq!(eval(&mut s, "b"), "application/json 34 34");
        // A body can be read once.
        eval(&mut s, "var twice; fetch('/data.json').then(r => r.text().then(() => r.text())).catch(e => twice = e.message)");
        assert!(eval(&mut s, "twice").contains("already read"));
    }

    #[test]
    fn other_sites_must_allow_it() {
        let (mut s, log) = page("");
        eval(
            &mut s,
            "var r1, r2, r3; fetch('https://other.example/open').then(r => { r1 = r.type + ' ' + r.headers.get('x-hidden') + ' ' + r.headers.get('content-type'); }); \
             fetch('https://other.example/closed').then(() => r2 = 'read', e => r2 = e.message); \
             fetch('https://other.example/open', { credentials: 'include' }).catch(e => r3 = e.name)",
        );
        assert_eq!(eval(&mut s, "r1 + '|' + r2 + '|' + r3"), "cors null text/plain|Failed to fetch|TypeError");
        assert!(s.page.borrow().console.iter().any(|l| l.contains("blocked by CORS policy: No 'Access-Control-Allow-Origin'")));
        // Cookies don't go to other sites unless the script asks.
        assert!(!log.borrow()[0].credentials);
        assert!(log.borrow()[2].credentials);
        // A PUT with a header of its own asks first.
        eval(&mut s, "var r4; fetch('https://other.example/api', { method: 'PUT', headers: { 'X-Token': '7' }, body: 'hi' }).then(r => r.text()).then(t => r4 = t)");
        assert_eq!(eval(&mut s, "r4"), "put ok");
        let methods: Vec<String> = log.borrow().iter().rev().take(2).map(|r| r.method.clone()).collect();
        assert_eq!(methods, ["PUT", "OPTIONS"]);
        // Not from https to http, nor from the internet to the local network.
        let before = log.borrow().len();
        eval(&mut s, "fetch('http://example.com/x'); fetch('https://192.168.1.1/admin')");
        assert_eq!(log.borrow().len(), before, "neither was sent");
        let console = s.page.borrow().console.join("\n");
        assert!(console.contains("Mixed Content"), "{console}");
        assert!(console.contains("local network"), "{console}");
    }

    #[test]
    fn xml_http_requests() {
        let (mut s, _) = page("");
        eval(
            &mut s,
            "var log = []; const x = new XMLHttpRequest(); x.open('GET', '/data.json'); x.onreadystatechange = () => log.push(x.readyState); \
             x.addEventListener('load', () => log.push('load ' + x.status + ' ' + JSON.parse(x.responseText).name)); x.send(); log.push('sent')",
        );
        assert_eq!(eval(&mut s, "log.join()"), "sent,2,3,4,load 200 Genesis");
        assert_eq!(eval(&mut s, "x.getResponseHeader('Content-Type') + ' ' + x.getResponseHeader('set-cookie')"), "application/json null");
        // Waiting for it, rather than async; and one that fails.
        assert_eq!(eval(&mut s, "const y = new XMLHttpRequest(); y.open('POST', '/echo', false); y.send('hello'); y.status + ' ' + y.responseText"), "200 POST hello");
        assert_eq!(eval(&mut s, "var failed = 0; const z = new XMLHttpRequest(); z.open('GET', '/missing'); z.onerror = () => failed++; z.send(); failed"), "0");
        assert_eq!(eval(&mut s, "failed + ' ' + z.status"), "1 0");
        assert_eq!(eval(&mut s, "const j = new XMLHttpRequest(); j.open('GET', '/data.json', false); j.responseType = 'json'; j.send(); j.response.items[2]"), "3");
    }

    #[test]
    fn urls_forms_and_cookies() {
        let (mut s, _) = page("<form id=f><input name=q value='a b'><input type=checkbox name=c checked><input type=checkbox name=d><select name=s><option>one<option selected value=2>two</select></form>");
        assert_eq!(
            eval(&mut s, "const u = new URL('../x?y=1&z=a+b#top', 'https://example.com/app/page'); [u.href, u.hostname, u.pathname, u.search, u.hash, u.searchParams.get('z')].join(' ')"),
            "https://example.com/x?y=1&z=a+b#top example.com /x ?y=1&z=a+b #top a b"
        );
        assert_eq!(
            eval(&mut s, "const p = new URLSearchParams({a: '1', b: 'x y'}); p.append('a', '2'); [p.toString(), p.getAll('a').join('+'), [...p.keys()].join('')].join(' ')"),
            "a=1&b=x+y&a=2 1+2 aba"
        );
        assert_eq!(eval(&mut s, "new URLSearchParams(new FormData(document.getElementById('f'))).toString()"), "q=a+b&c=on&s=2");
        assert_eq!(eval(&mut s, "const h = new Headers([['X-A', '1']]); h.append('x-a', '2'); [...h].map(e => e.join('=')).join()"), "x-a=1,x-a=2");
        // Cookies, without the HttpOnly ones.
        let jar = Rc::new(RefCell::new(Jar::default()));
        let site = Url::parse("https://example.com/").unwrap();
        jar.borrow_mut().store(&site, "session=secret; HttpOnly", 0, None);
        s.share_jar(jar.clone());
        eval(&mut s, "document.cookie = 'theme=dark; path=/'; document.cookie = 'session=stolen'; document.cookie = 'last=1; Max-Age=60'");
        // (A cookie for /app goes before one for /, as its path is longer.)
        assert_eq!(eval(&mut s, "document.cookie"), "last=1; theme=dark");
        assert!(jar.borrow().header(&site, 0, Context::default()).unwrap().contains("session=secret"));
        assert!(s.take_cookies_changed(), "a lasting cookie was set");
    }

    /// A network whose answers the test hands out when it wants, as a
    /// real one's arrive later: what was asked for, and what's to come.
    type Held = Rc<RefCell<(Vec<Outgoing>, Vec<Arrival>)>>;

    fn held_page() -> (Scripts, Held) {
        let held: Held = Rc::new(RefCell::new((Vec::new(), Vec::new())));
        let mut scripts = Scripts::new(dom::parse(""), "https://example.com/app/");
        let inner = held.clone();
        scripts.set_network(Box::new(move |outgoing| {
            let mut h = inner.borrow_mut();
            h.0.extend(outgoing);
            core::mem::take(&mut h.1)
        }));
        scripts.run_page(&mut |_| None);
        (scripts, held)
    }

    fn sent_ids(held: &Held) -> Vec<u64> {
        held.borrow().0.iter().filter_map(|o| if let Outgoing::Fetch { id, .. } = o { Some(*id) } else { None }).collect()
    }

    #[test]
    fn answers_arrive_later() {
        let (mut s, held) = held_page();
        eval(&mut s, "var log = []; var p = fetch('/slow').then(r => { log.push('head ' + r.status); return r.text(); }).then(t => log.push('body ' + t)); log.push('sent')");
        s.pump_network();
        assert_eq!(eval(&mut s, "log.join()"), "sent", "nothing has come yet");
        assert!(s.network_busy());
        let id = sent_ids(&held)[0];
        let head = Arrival::Head { id, status: 200, status_text: String::from("OK"), headers: vec![(String::from("content-type"), String::from("text/plain"))], url: String::from("https://example.com/slow") };
        held.borrow_mut().1.push(head);
        s.pump_network();
        assert_eq!(eval(&mut s, "log.join()"), "sent,head 200", "settled at the head; the body is still coming");
        held.borrow_mut().1.extend([Arrival::Data { id, bytes: b"hel".to_vec() }, Arrival::Data { id, bytes: b"lo".to_vec() }, Arrival::Done { id }]);
        s.pump_network();
        assert_eq!(eval(&mut s, "log.join()"), "sent,head 200,body hello");
        assert!(!s.network_busy());
    }

    #[test]
    fn xhr_events_as_the_body_comes() {
        let (mut s, held) = held_page();
        eval(
            &mut s,
            "var log = []; const x = new XMLHttpRequest(); x.open('GET', '/big'); \
             x.onreadystatechange = () => log.push('rs' + x.readyState); \
             x.onprogress = e => log.push('progress ' + e.loaded + '/' + e.total + ' ' + x.responseText.length); \
             x.onload = () => log.push('load ' + x.responseText); x.onloadend = () => log.push('end'); x.send()",
        );
        s.pump_network();
        let id = sent_ids(&held)[0];
        held.borrow_mut().1.extend([
            Arrival::Head { id, status: 200, status_text: String::new(), headers: vec![(String::from("content-length"), String::from("6"))], url: String::from("https://example.com/big") },
            Arrival::Data { id, bytes: b"abc".to_vec() },
            Arrival::Data { id, bytes: b"def".to_vec() },
            Arrival::Done { id },
        ]);
        s.pump_network();
        assert_eq!(eval(&mut s, "log.join()"), "rs2,rs3,progress 3/6 3,rs3,progress 6/6 6,rs4,load abcdef,end");
    }

    #[test]
    fn aborting() {
        let (mut s, held) = held_page();
        eval(
            &mut s,
            "var log = []; const c = new AbortController(); c.signal.onabort = () => log.push('signal'); \
             fetch('/a', { signal: c.signal }).catch(e => log.push(e.name)); \
             const x = new XMLHttpRequest(); x.open('GET', '/b'); x.onabort = () => log.push('xhr abort ' + x.readyState); x.send()",
        );
        s.pump_network();
        let ids = sent_ids(&held);
        assert_eq!(ids.len(), 2);
        eval(&mut s, "c.abort(); x.abort(); log.push(c.signal.aborted)");
        s.pump_network();
        assert_eq!(eval(&mut s, "log.join()"), "signal,xhr abort 4,true,AbortError");
        // The browser was told to stop both.
        let cancelled: Vec<u64> = held.borrow().0.iter().filter_map(|o| if let Outgoing::Cancel { id } = o { Some(*id) } else { None }).collect();
        assert!(ids.iter().all(|id| cancelled.contains(id)), "{cancelled:?}");
        // What comes for them afterwards is ignored.
        held.borrow_mut().1.push(Arrival::Head { id: ids[0], status: 200, status_text: String::new(), headers: Vec::new(), url: String::from("https://example.com/a") });
        s.pump_network();
        assert_eq!(eval(&mut s, "log.length"), "4");
        // Already aborted: never sent.
        eval(&mut s, "fetch('/c', { signal: AbortSignal.abort() }).catch(e => log.push('pre ' + e.name))");
        s.pump_network();
        assert_eq!(eval(&mut s, "log[4]"), "pre AbortError");
        assert_eq!(sent_ids(&held).len(), 2);
    }

    #[test]
    fn awaiting_an_answer_asks_the_network_meanwhile() {
        // `await` suspends, as in browsers: the script goes on, and the
        // answer settles it once the browser hands it in (here, the third
        // time the network is asked).
        let held: Held = Rc::new(RefCell::new((Vec::new(), Vec::new())));
        let mut scripts = Scripts::new(dom::parse(""), "https://example.com/");
        let inner = held.clone();
        let mut asked = 0;
        scripts.set_network(Box::new(move |outgoing| {
            let mut h = inner.borrow_mut();
            h.0.extend(outgoing);
            asked += 1;
            // The answer comes on the third time of asking.
            match h.0.iter().find_map(|o| if let Outgoing::Fetch { id, .. } = o { Some(*id) } else { None }) {
                Some(id) if asked == 3 => vec![
                    Arrival::Head { id, status: 200, status_text: String::new(), headers: Vec::new(), url: String::from("https://example.com/x") },
                    Arrival::Data { id, bytes: b"waited".to_vec() },
                    Arrival::Done { id },
                ],
                _ => Vec::new(),
            }
        }));
        scripts.run_page(&mut |_| None);
        assert_eq!(eval(&mut scripts, "var got; (async () => { const r = await fetch('/x'); got = await r.text(); })(); 1"), "1");
        assert_eq!(eval(&mut scripts, "typeof got"), "undefined");
        for _ in 0..5 {
            scripts.pump_network();
        }
        assert_eq!(eval(&mut scripts, "got"), "waited");
    }

    #[test]
    fn scripts_the_page_adds() {
        let (mut s, _) = page("<p id=x></p>");
        eval(
            &mut s,
            "var added, loaded; const el = document.createElement('script'); el.src = '/added.js'; el.onload = () => loaded = added; document.body.appendChild(el); \
             const inline = document.createElement('script'); inline.textContent = 'var inlined = 7'; document.body.appendChild(inline); \
             document.getElementById('x').innerHTML = '<script>var fromHtml = 1</script>'",
        );
        s.pump_network();
        assert_eq!(eval(&mut s, "[added, loaded, inlined, typeof fromHtml].join()"), "ran,ran,7,undefined");
    }

    #[test]
    fn websockets() {
        let (mut s, held) = held_page();
        eval(
            &mut s,
            "var log = []; const ws = new WebSocket('wss://echo.example/chat', ['chat']); ws.binaryType = 'blob'; \
             ws.onopen = () => { log.push('open ' + ws.protocol + ' ' + ws.readyState); ws.send('hi'); }; \
             ws.onmessage = e => log.push('message ' + e.data + ' ' + e.origin); \
             ws.onclose = e => log.push('close ' + e.code + ' ' + e.reason + ' ' + e.wasClean); log.push(ws.url + ' ' + ws.readyState)",
        );
        s.pump_network();
        let (id, url, protocols, origin) = held
            .borrow()
            .0
            .iter()
            .find_map(|o| if let Outgoing::SocketOpen { id, url, protocols, origin } = o { Some((*id, url.clone(), protocols.clone(), origin.clone())) } else { None })
            .expect("opened");
        assert_eq!((url.as_str(), protocols, origin.as_str()), ("https://echo.example/chat", vec![String::from("chat")], "https://example.com"));
        held.borrow_mut().1.push(Arrival::SocketOpened { id, protocol: String::from("chat"), extensions: String::new() });
        s.pump_network();
        assert!(held.borrow().0.contains(&Outgoing::SocketSend { id, message: Message::Text(String::from("hi")) }));
        held.borrow_mut().1.push(Arrival::SocketMessage { id, message: Message::Text(String::from("hi back")) });
        s.pump_network();
        eval(&mut s, "ws.close(1000, 'done')");
        s.pump_network();
        assert!(held.borrow().0.contains(&Outgoing::SocketClose { id, code: Some(1000), reason: String::from("done") }));
        held.borrow_mut().1.push(Arrival::SocketClosed { id, code: 1000, reason: String::from("done"), clean: true });
        s.pump_network();
        assert_eq!(eval(&mut s, "log.join('|')"), "wss://echo.example/chat 0|open chat 1|message hi back wss://echo.example|close 1000 done true");
        assert!(!s.network_busy());
        // The rules: a bad close code, no ws:// from an https page, none to
        // the local network, no fragments.
        assert!(eval(&mut s, "var e1; try { new WebSocket('wss://x/').close(1001) } catch (e) { e1 = e.name } e1").contains("InvalidAccessError"));
        assert!(eval(&mut s, "var e2; try { new WebSocket('ws://example.com/') } catch (e) { e2 = e.name } e2").contains("SecurityError"));
        assert!(eval(&mut s, "var e3; try { new WebSocket('wss://x/#a') } catch (e) { e3 = e.name } e3").contains("SyntaxError"));
        eval(&mut s, "var local = []; const l = new WebSocket('wss://192.168.1.1/'); l.onerror = () => local.push('error'); l.onclose = e => local.push(e.code)");
        s.pump_network();
        assert_eq!(eval(&mut s, "local.join()"), "error,1006");
    }
}
