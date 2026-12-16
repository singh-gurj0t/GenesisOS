//! What page scripts use to reach the network, and the rules browsers keep
//! for it: `fetch` (with `Response` and `Headers`), `XMLHttpRequest`,
//! `URL`, `URLSearchParams`, `FormData`, `AbortController`, and
//! `document.cookie`.
//!
//! The browser sends the requests ([`Fetcher`]); this decides what may be
//! sent and what the script may read, as browsers do:
//!
//! - only http and https, and from an https page only https (no mixed
//!   content);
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
//! Requests are made while the script waits (Genesis's network calls
//! wait), but their answers arrive the way they do in browsers: a promise
//! that settles after the script, an `XMLHttpRequest` whose `load` comes
//! later.

use alloc::format;
use alloc::rc::Rc;
use alloc::string::{String, ToString};
use alloc::vec;
use alloc::vec::Vec;
use core::cell::RefCell;

use genesis_js::interp::{Interp, Thrown, truthy};
use genesis_js::promise::Job;
use genesis_js::value::{Kind, Native, Obj, Slot, Value};

use crate::cookies::Jar;
use crate::dom::{DOCUMENT, NodeId};
use crate::script::{Page, Shared, arg, constructor, method, new_event, node_of, property, resolve, shared, text_arg};
use crate::url::{Url, decode_query, encode_query};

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
    pub body: String,
    /// Where it came from in the end (after any redirects).
    pub url: String,
}

impl Reply {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers.iter().find(|(n, _)| n.eq_ignore_ascii_case(name)).map(|(_, v)| v.as_str())
    }
}

/// How the browser sends a script's request: following redirects, sending
/// cookies and keeping those the answer sets if `credentials` says.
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
fn private(host: &str) -> bool {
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

fn call_fetcher(page: &Shared, request: &Request) -> Result<Reply, String> {
    let taken = page.borrow_mut().fetcher.take();
    let Some(mut fetcher) = taken else { return Err(String::from("Browser can't fetch for this page")) };
    let result = fetcher(request);
    page.borrow_mut().fetcher = Some(fetcher);
    result
}

/// Sends a script's request under the rules above. Returns the answer
/// (with only the headers the script may see), or why it was refused, in
/// the words a console would use.
pub fn send(page: &Shared, mut request: Request, mode: Credentials, api: &str) -> Result<Reply, String> {
    let page_url = page.borrow().url.clone();
    let Some(target) = Url::parse(&request.url) else {
        return Err(format!("{api} cannot load {}. URL scheme must be \"http\" or \"https\".", request.url));
    };
    let from = Url::parse(&page_url);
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
    let page_origin = origin(&page_url);
    let same = origin(&request.url) == page_origin;
    let credentials = match mode {
        Credentials::Omit => false,
        Credentials::SameOrigin => same,
        Credentials::Include => true,
    };
    request.credentials = credentials;
    let blocked = |url: &str, why: &str| format!("Access to {api} at '{url}' from origin '{page_origin}' has been blocked by CORS policy: {why}");
    if !same {
        let simple = matches!(request.method.as_str(), "GET" | "HEAD" | "POST") && request.headers.iter().all(|(n, v)| simple_header(n, v));
        if !simple {
            // Asking first (a preflight).
            let mut names: Vec<String> = request.headers.iter().filter(|(n, v)| !simple_header(n, v)).map(|(n, _)| n.to_ascii_lowercase()).collect();
            names.sort();
            names.dedup();
            let mut headers = vec![(String::from("Origin"), page_origin.clone()), (String::from("Access-Control-Request-Method"), request.method.clone())];
            if !names.is_empty() {
                headers.push((String::from("Access-Control-Request-Headers"), names.join(",")));
            }
            let ask = Request { method: String::from("OPTIONS"), url: request.url.clone(), headers, body: None, credentials: false };
            let answer = call_fetcher(page, &ask)?;
            if !(200..300).contains(&answer.status) || !allows(&answer, &page_origin, credentials) {
                return Err(blocked(&request.url, "Response to preflight request doesn't pass access control check."));
            }
            let method_ok = matches!(request.method.as_str(), "GET" | "HEAD" | "POST") || listed(answer.header("access-control-allow-methods"), &request.method, credentials);
            if !method_ok {
                return Err(blocked(&request.url, &format!("Method {} is not allowed by Access-Control-Allow-Methods in preflight response.", request.method)));
            }
            if let Some(name) = names.iter().find(|n| !listed(answer.header("access-control-allow-headers"), n, credentials)) {
                return Err(blocked(&request.url, &format!("Request header field {name} is not allowed by Access-Control-Allow-Headers in preflight response.")));
            }
        }
    }
    if !same || !matches!(request.method.as_str(), "GET" | "HEAD") {
        request.headers.push((String::from("Origin"), page_origin.clone()));
    }
    let mut reply = call_fetcher(page, &request)?;
    let readable = origin(&reply.url) == page_origin || allows(&reply, &page_origin, credentials);
    if !readable {
        return Err(blocked(&request.url, "No 'Access-Control-Allow-Origin' header is present on the requested resource."));
    }
    reply.headers.retain(|(name, _)| !name.eq_ignore_ascii_case("set-cookie") && !name.eq_ignore_ascii_case("set-cookie2"));
    if origin(&reply.url) != page_origin {
        let exposed = reply.header("access-control-expose-headers").map(ToString::to_string);
        reply.headers.retain(|(name, _)| SAFE_RESPONSE.contains(&name.to_ascii_lowercase().as_str()) || listed(exposed.as_deref(), name, credentials));
    }
    Ok(reply)
}

// Values kept on objects out of scripts' sight.

fn hidden(object: &Obj, key: &str) -> Value {
    match object.borrow().own(key) {
        Some(Slot::Data { value, .. }) => value.clone(),
        _ => Value::Undefined,
    }
}

fn this_object(i: &Interp, this: &Value) -> Thrown<Obj> {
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

/// A Response for `reply`.
fn response(i: &mut Interp, reply: &Reply, redirected: bool, kind: &str) -> Thrown<Obj> {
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
    object.define("@@body", Value::string(reply.body.clone()), false);
    Ok(object)
}

/// A promise already settled.
fn settled(i: &mut Interp, outcome: Thrown<Value>) -> Value {
    let promise = i.new_promise();
    match outcome {
        Ok(value) => i.resolve_promise(&promise, value),
        Err(thrown) => i.settle(&promise, thrown, true),
    }
    Value::Object(promise)
}

fn json_parse(i: &mut Interp, text: &str) -> Thrown<Value> {
    let json = i.get(&Value::Object(i.global.clone()), "JSON")?;
    let parse = i.get(&json, "parse")?;
    i.call(&parse, json, vec![Value::str(text)])
}

/// A body from what a script gives, and the type it is if no header
/// says.
fn body_of(i: &mut Interp, value: &Value) -> Thrown<Option<(String, Option<&'static str>)>> {
    if value.is_nullish() {
        return Ok(None);
    }
    if let Value::Object(object) = value
        && !hidden(object, "@@list").is_nullish()
    {
        // URLSearchParams, and FormData (sent the same way here).
        let list = pairs(i, object)?;
        return Ok(Some((encode_pairs(&list), Some("application/x-www-form-urlencoded;charset=UTF-8"))));
    }
    Ok(Some((i.to_string(value)?.to_string(), Some("text/plain;charset=UTF-8"))))
}

/// The request `fetch(input, init)` asks for.
fn fetch_request(i: &mut Interp, page: &Shared, a: &[Value]) -> Thrown<(Request, Credentials)> {
    let input = arg(a, 0);
    let address = match &input {
        Value::Object(_) => {
            let url = i.get(&input, "url")?;
            if url.is_nullish() { i.to_string(&input)?.to_string() } else { i.to_string(&url)?.to_string() }
        }
        _ => i.to_string(&input)?.to_string(),
    };
    let base = page.borrow().url.clone();
    let url = resolve(&base, &address).ok_or_else(|| i.error("TypeError", format!("Failed to execute 'fetch': Failed to parse URL from {address}")))?;
    let init = arg(a, 1);
    let mut request = Request { method: String::from("GET"), url, headers: Vec::new(), body: None, credentials: false };
    let mut mode = Credentials::SameOrigin;
    if let Value::Object(_) = init {
        let method = i.get(&init, "method")?;
        if !method.is_nullish() {
            let method = i.to_string(&method)?.to_string();
            let upper = method.to_ascii_uppercase();
            request.method = if matches!(upper.as_str(), "GET" | "HEAD" | "POST" | "PUT" | "DELETE" | "OPTIONS" | "PATCH") { upper } else { method };
        }
        let headers = i.get(&init, "headers")?;
        request.headers = pairs_from(i, &headers)?;
        let body = i.get(&init, "body")?;
        if let Some((text, kind)) = body_of(i, &body)? {
            if matches!(request.method.as_str(), "GET" | "HEAD") {
                return Err(i.error("TypeError", "Failed to execute 'fetch': Request with GET/HEAD method cannot have body."));
            }
            if let Some(kind) = kind
                && !request.headers.iter().any(|(n, _)| n.eq_ignore_ascii_case("content-type"))
            {
                request.headers.push((String::from("content-type"), kind.to_string()));
            }
            request.body = Some(text);
        }
        let credentials = i.get(&init, "credentials")?;
        if let Value::String(c) = credentials {
            mode = match &*c {
                "omit" => Credentials::Omit,
                "include" => Credentials::Include,
                _ => Credentials::SameOrigin,
            };
        }
    }
    Ok((request, mode))
}

/// Whether a reply came from the page's own site ("basic") or another
/// ("cors").
fn kind_of(page: &Shared, reply: &Reply) -> &'static str {
    if origin(&reply.url) == origin(&page.borrow().url) { "basic" } else { "cors" }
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

    // Response.
    let response_proto = Obj::new(Some(object.clone()), Kind::Plain);
    method(i, &response_proto, "text", 0, |i, this, _| {
        let o = this_object(i, this)?;
        o.define("bodyUsed", Value::Bool(true), true);
        let body = hidden(&o, "@@body");
        Ok(settled(i, Ok(if body.is_nullish() { Value::str("") } else { body })))
    });
    method(i, &response_proto, "json", 0, |i, this, _| {
        let o = this_object(i, this)?;
        o.define("bodyUsed", Value::Bool(true), true);
        let body = hidden(&o, "@@body");
        let text = if body.is_nullish() { String::new() } else { i.to_string(&body)?.to_string() };
        let outcome = json_parse(i, &text);
        Ok(settled(i, outcome))
    });
    method(i, &response_proto, "clone", 0, |i, this, _| {
        let o = this_object(i, this)?;
        let copy = new_with(i, "Response", Vec::new())?;
        if let Value::Object(c) = &copy {
            for key in ["status", "statusText", "ok", "url", "redirected", "type", "headers"] {
                c.define(key, i.get(this, key)?, true);
            }
            c.define("@@body", hidden(&o, "@@body"), false);
        }
        Ok(copy)
    });
    for name in ["arrayBuffer", "blob", "formData"] {
        method(i, &response_proto, name, 0, |i, _, _| {
            let problem = i.error("TypeError", "Browser's scripts can only read responses as text or JSON");
            Ok(settled(i, Err(problem)))
        });
    }
    constructor(i, "Response", &response_proto, |i, this, a| {
        let o = this_object(i, this)?;
        let body = arg(a, 0);
        let text = if body.is_nullish() { String::new() } else { i.to_string(&body)?.to_string() };
        let init = arg(a, 1);
        let status = match &init {
            Value::Object(_) => match i.get(&init, "status")? {
                Value::Undefined => 200.0,
                value => i.to_number(&value)?,
            },
            _ => 200.0,
        };
        o.define("status", Value::Number(status), true);
        o.define("ok", Value::Bool((200.0..300.0).contains(&status)), true);
        o.define("statusText", Value::str(""), true);
        o.define("url", Value::str(""), true);
        o.define("redirected", Value::Bool(false), true);
        o.define("type", Value::str("default"), true);
        o.define("bodyUsed", Value::Bool(false), true);
        if !o.borrow().props.iter().any(|(k, _)| &**k == "headers") {
            let headers = new_with(i, "Headers", Vec::new())?;
            o.define("headers", headers, true);
        }
        o.define("@@body", Value::string(text), false);
        Ok(this.clone())
    });

    // fetch.
    method(i, &global, "fetch", 1, |i, _, a| {
        let page = shared(i)?;
        let outcome = match fetch_request(i, &page, a) {
            Err(thrown) => Err(thrown),
            Ok((request, mode)) => {
                let asked = request.url.clone();
                match send(&page, request, mode, "fetch") {
                    Ok(reply) => {
                        let kind = kind_of(&page, &reply);
                        response(i, &reply, reply.url != asked, kind).map(Value::Object)
                    }
                    Err(problem) => {
                        page.borrow_mut().log(&problem);
                        Err(i.error("TypeError", "Failed to fetch"))
                    }
                }
            }
        };
        Ok(settled(i, outcome))
    });

    // AbortController (requests here finish before a script could abort
    // them).
    let controller_proto = Obj::new(Some(object.clone()), Kind::Plain);
    method(i, &controller_proto, "abort", 0, |i, this, _| {
        let signal = i.get(this, "signal")?;
        i.put(&signal, "aborted", Value::Bool(true))?;
        Ok(Value::Undefined)
    });
    constructor(i, "AbortController", &controller_proto, |i, this, _| {
        let o = this_object(i, this)?;
        let signal = i.object();
        signal.define("aborted", Value::Bool(false), true);
        for name in ["addEventListener", "removeEventListener"] {
            method(i, &signal, name, 2, |_, _, _| Ok(Value::Undefined));
        }
        o.define("signal", Value::Object(signal), true);
        Ok(this.clone())
    });

    install_url(i, &object);
    install_xhr(i, &object);
    install_cookie(i, page);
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

/// An XMLHttpRequest's listeners and `on...` handler for `kind`, called.
fn xhr_fire(i: &mut Interp, xhr: &Obj, kind: &str) {
    let Ok(page) = shared(i) else { return };
    let this = Value::Object(xhr.clone());
    let event = new_event(&page, kind, false, false);
    event.define("target", this.clone(), true);
    event.define("currentTarget", this.clone(), true);
    let event = Value::Object(event);
    let mut handlers = Vec::new();
    if let Ok(handler) = i.get(&this, &format!("on{kind}"))
        && handler.is_callable()
    {
        handlers.push(handler);
    }
    if let Ok(listeners) = pairs_listeners(i, xhr) {
        handlers.extend(listeners.into_iter().filter(|(k, _)| k == kind).map(|(_, f)| f));
    }
    for handler in handlers {
        if let Err(thrown) = i.call(&handler, this.clone(), vec![event.clone()]) {
            i.report(&thrown, "Uncaught");
        }
    }
}

fn pairs_listeners(i: &mut Interp, xhr: &Obj) -> Thrown<Vec<(String, Value)>> {
    let list = hidden(xhr, "@@listeners");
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

fn set_ready(xhr: &Obj, state: u8) {
    xhr.define("readyState", Value::Number(state as f64), true);
}

/// Finishes an XMLHttpRequest with what `send` got (kept on it), firing
/// its events.
fn xhr_finish(i: &mut Interp, xhr: &Obj) -> Thrown<()> {
    let error = hidden(xhr, "@@error");
    if !error.is_nullish() {
        set_ready(xhr, 4);
        xhr.define("status", Value::Number(0.0), true);
        xhr_fire(i, xhr, "readystatechange");
        xhr_fire(i, xhr, "error");
        xhr_fire(i, xhr, "loadend");
        return Ok(());
    }
    let this = Value::Object(xhr.clone());
    let text = hidden(xhr, "@@text");
    let text = if text.is_nullish() { String::new() } else { i.to_string(&text)?.to_string() };
    set_ready(xhr, 2);
    xhr_fire(i, xhr, "readystatechange");
    set_ready(xhr, 3);
    xhr.define("responseText", Value::string(text.clone()), true);
    xhr_fire(i, xhr, "readystatechange");
    let kind = i.get(&this, "responseType")?;
    let response = match &kind {
        Value::String(k) if &**k == "json" => json_parse(i, &text).unwrap_or(Value::Null),
        _ => Value::string(text),
    };
    xhr.define("response", response, true);
    set_ready(xhr, 4);
    xhr_fire(i, xhr, "readystatechange");
    xhr_fire(i, xhr, "load");
    xhr_fire(i, xhr, "loadend");
    Ok(())
}

fn install_xhr(i: &mut Interp, object: &Obj) {
    let proto = Obj::new(Some(object.clone()), Kind::Plain);
    for (name, value) in [("UNSENT", 0.0), ("OPENED", 1.0), ("HEADERS_RECEIVED", 2.0), ("LOADING", 3.0), ("DONE", 4.0)] {
        proto.define(name, Value::Number(value), false);
    }
    method(i, &proto, "open", 2, |i, this, a| {
        let o = this_object(i, this)?;
        let page = shared(i)?;
        let method = text_arg(i, a, 0)?;
        let upper = method.to_ascii_uppercase();
        let method = if matches!(upper.as_str(), "GET" | "HEAD" | "POST" | "PUT" | "DELETE" | "OPTIONS" | "PATCH") { upper } else { method };
        let address = text_arg(i, a, 1)?;
        let base = page.borrow().url.clone();
        let url = resolve(&base, &address).unwrap_or(address);
        let asynchronous = a.len() < 3 || truthy(&a[2]);
        o.define("@@method", Value::string(method), false);
        o.define("@@url", Value::string(url), false);
        o.define("@@async", Value::Bool(asynchronous), false);
        set_pairs(i, &o, &[]);
        for key in ["@@error", "@@text"] {
            o.define(key, Value::Undefined, false);
        }
        o.define("@@reply", i.array(Vec::new()), false);
        o.define("status", Value::Number(0.0), true);
        o.define("responseText", Value::str(""), true);
        o.define("response", Value::str(""), true);
        set_ready(&o, 1);
        xhr_fire(i, &o, "readystatechange");
        Ok(Value::Undefined)
    });
    method(i, &proto, "setRequestHeader", 2, |i, this, a| {
        let o = this_object(i, this)?;
        let (name, value) = (text_arg(i, a, 0)?, text_arg(i, a, 1)?);
        let mut list = pairs(i, &o)?;
        list.push((name, value));
        set_pairs(i, &o, &list);
        Ok(Value::Undefined)
    });
    method(i, &proto, "send", 1, |i, this, a| {
        let o = this_object(i, this)?;
        let page = shared(i)?;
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
                headers.push((String::from("content-type"), kind.to_string()));
            }
            body = Some(text);
        }
        let mode = if truthy(&i.get(this, "withCredentials")?) { Credentials::Include } else { Credentials::SameOrigin };
        let request = Request { method, url, headers, body, credentials: false };
        match send(&page, request, mode, "XMLHttpRequest") {
            Ok(reply) => {
                o.define("status", Value::Number(reply.status as f64), true);
                o.define("statusText", Value::string(reply.status_text.clone()), true);
                o.define("responseURL", Value::string(reply.url.clone()), true);
                o.define("@@text", Value::string(reply.body.clone()), false);
                let list = pair_values(i, &reply.headers);
                o.define("@@reply", i.array(list), false);
            }
            Err(problem) => {
                page.borrow_mut().log(&problem);
                o.define("@@error", Value::string(problem), false);
            }
        }
        if truthy(&hidden(&o, "@@async")) {
            // Its events come once the script that sent it has finished.
            let finish: genesis_js::value::Captured = |i, d, _, _| {
                if let Some(Value::Object(xhr)) = d.first() {
                    xhr_finish(i, xhr)?;
                }
                Ok(Value::Undefined)
            };
            let function = i.captured("finish", 0, finish, vec![this.clone()]);
            i.queue.jobs.push_back(Job::Call { function, this: Value::Undefined, args: Vec::new() });
        } else {
            xhr_finish(i, &o)?;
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
        set_ready(&o, 0);
        Ok(Value::Undefined)
    });
    method(i, &proto, "overrideMimeType", 1, |_, _, _| Ok(Value::Undefined));
    method(i, &proto, "addEventListener", 2, |i, this, a| {
        let o = this_object(i, this)?;
        let kind = text_arg(i, a, 0)?;
        let mut list: Vec<Value> = match hidden(&o, "@@listeners") {
            Value::Undefined => Vec::new(),
            value => i.iterate(&value)?,
        };
        list.push(i.array(vec![Value::string(kind), arg(a, 1)]));
        o.define("@@listeners", i.array(list), false);
        Ok(Value::Undefined)
    });
    method(i, &proto, "removeEventListener", 2, |i, this, a| {
        let o = this_object(i, this)?;
        let kind = text_arg(i, a, 0)?;
        let callback = arg(a, 1);
        let kept: Vec<Value> = pairs_listeners(i, &o)?
            .into_iter()
            .filter(|(k, f)| !(*k == kind && genesis_js::interp::strict_equals(f, &callback)))
            .map(|(k, f)| i.array(vec![Value::string(k), f]))
            .collect();
        o.define("@@listeners", i.array(kept), false);
        Ok(Value::Undefined)
    });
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
            ("withCredentials", Value::Bool(false)),
            ("timeout", Value::Number(0.0)),
        ] {
            o.define(key, value, true);
        }
        Ok(this.clone())
    });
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
                    body: body.to_string(),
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
}
