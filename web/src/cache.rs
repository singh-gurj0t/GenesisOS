//! The Browser's HTTP cache: the rules (RFC 9111, kept as a browser's own,
//! private cache keeps them), and where answers are kept, in memory and
//! (written out by the browser) on disk. Nothing here touches the network
//! or the disk itself.
//!
//! - What's kept: answers to GETs with a status that may be (200, 203,
//!   204, 300, 301, 308, 404, 405, 410, 414, 501), unless either side said
//!   `no-store`, the answer `Vary`s on everything (`*`), or it's a part of
//!   a file (a range). `Set-Cookie` headers aren't kept (cookies are taken
//!   when the answer first comes, never again from the cache).
//! - How long it's good for (fresh): `Cache-Control: max-age`, else
//!   `Expires` less `Date`, else a tenth of how long it had gone unchanged
//!   (`Last-Modified`), at most a day (all from the server's own times);
//!   less its `Age`, and the time it's been kept (by this computer's
//!   clock, which needn't agree with the server's). `no-cache` means it
//!   must be asked about every time.
//! - Stale answers with a validator (`ETag`, `Last-Modified`) are asked
//!   about (`If-None-Match`, `If-Modified-Since`); a 304 freshens the kept
//!   one, whose headers it updates.
//! - `Vary`: kept with the values of the request headers it names, and
//!   used only for requests with the same.
//! - Memory has a size limit, and so has the disk ([`DiskIndex`]): the
//!   answers used longest ago go first.
//!
//! Times are in seconds (the clock's: since 1970).

use alloc::collections::BTreeMap;
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

use crate::cookies::parse_date;

/// Statuses whose answers may be kept, and given a lifetime by guessing.
const CACHEABLE: &[u16] = &[200, 203, 204, 300, 301, 308, 404, 405, 410, 414, 501];
/// The longest a guessed lifetime runs.
const MAX_HEURISTIC: u64 = 24 * 60 * 60;
/// Headers that aren't kept (they're about the connection, or cookies).
const NOT_KEPT: &[&str] = &["set-cookie", "set-cookie2", "connection", "keep-alive", "transfer-encoding", "te", "trailer", "upgrade", "proxy-connection"];
/// Headers a 304 doesn't change in the kept answer.
const NOT_UPDATED: &[&str] = &["content-length", "content-encoding", "content-range", "transfer-encoding"];

/// How a request uses the cache (as `fetch`'s `cache` option says).
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum Mode {
    /// Fresh answers from the cache, stale ones asked about.
    #[default]
    Normal,
    /// Ask about it even if it's fresh (reloading a page; `no-cache`).
    Revalidate,
    /// Don't look in the cache, but keep the answer (`reload`).
    Reload,
    /// Don't use the cache at all (`no-store`).
    Bypass,
}

/// An answer kept.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Stored {
    pub url: String,
    pub status: u16,
    /// Names in lowercase.
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
    /// When it was asked for, and when its head came.
    pub request_time: u64,
    pub response_time: u64,
    /// The request headers its `Vary` names, and what they were (none if
    /// not sent).
    pub vary: Vec<(String, Option<String>)>,
}

impl Stored {
    pub fn header(&self, name: &str) -> Option<&str> {
        header(&self.headers, name)
    }

    /// How long it's good for, from when it came.
    pub fn lifetime(&self) -> u64 {
        lifetime(self.status, &self.headers, self.response_time)
    }

    /// How old it is now: as old as the server said it was (`Age`), plus
    /// the time the answer took to come, plus the time it's been kept.
    /// (Not worked out from its `Date`: that would trust this computer's
    /// clock to agree with the server's, and Genesis reads the PC's clock,
    /// which Windows keeps in local time, as UTC.)
    pub fn age(&self, now: u64) -> u64 {
        let age = self.header("age").and_then(|a| a.trim().parse::<u64>().ok()).unwrap_or(0);
        let corrected = age + self.response_time.saturating_sub(self.request_time);
        corrected + now.saturating_sub(self.response_time)
    }

    /// Whether it may be used now without asking.
    pub fn fresh(&self, now: u64) -> bool {
        !directive(&self.headers, "no-cache") && self.age(now) < self.lifetime()
    }

    /// The request headers that ask whether it's still good.
    pub fn validators(&self) -> Vec<(String, String)> {
        let mut out = Vec::new();
        if let Some(tag) = self.header("etag") {
            out.push((String::from("If-None-Match"), tag.to_string()));
        }
        if let Some(modified) = self.header("last-modified") {
            out.push((String::from("If-Modified-Since"), modified.to_string()));
        }
        out
    }

    /// Whether it's kept for requests with `request` headers (the `Vary`
    /// rule).
    fn matches(&self, request: &[(String, String)]) -> bool {
        self.vary.iter().all(|(name, value)| request_value(request, name).as_deref() == value.as_deref())
    }

    /// How much room it takes.
    pub fn size(&self) -> usize {
        self.body.len() + self.url.len() + self.headers.iter().map(|(n, v)| n.len() + v.len() + 4).sum::<usize>() + 64
    }

    /// As bytes, for a file on disk: a header line, the address, the
    /// headers, the Vary values, then the body.
    pub fn to_bytes(&self) -> Vec<u8> {
        let mut text = format!("GENESIS-CACHE 1\n{}\n{} {} {}\n", self.url, self.status, self.request_time, self.response_time);
        for (name, value) in &self.headers {
            text.push_str(&format!("H {name}: {value}\n"));
        }
        for (name, value) in &self.vary {
            match value {
                Some(value) => text.push_str(&format!("V {name}: {value}\n")),
                None => text.push_str(&format!("N {name}\n")),
            }
        }
        text.push_str(&format!("B {}\n", self.body.len()));
        let mut out = text.into_bytes();
        out.extend_from_slice(&self.body);
        out
    }

    /// Reads what `to_bytes` wrote (`None` if it isn't that, or was cut
    /// short).
    pub fn from_bytes(bytes: &[u8]) -> Option<Stored> {
        let mut at = 0;
        let mut line = || {
            let end = bytes[at..].iter().position(|&b| b == b'\n')? + at;
            let text = core::str::from_utf8(&bytes[at..end]).ok()?;
            at = end + 1;
            Some(text)
        };
        if line()? != "GENESIS-CACHE 1" {
            return None;
        }
        let url = line()?.to_string();
        let mut numbers = line()?.split(' ').map(|n| n.parse::<u64>().ok());
        let (status, request_time, response_time) = (numbers.next()?? as u16, numbers.next()??, numbers.next()??);
        let (mut headers, mut vary) = (Vec::new(), Vec::new());
        let length = loop {
            let text = line()?;
            if let Some(header) = text.strip_prefix("H ") {
                let (name, value) = header.split_once(": ")?;
                headers.push((name.to_string(), value.to_string()));
            } else if let Some(header) = text.strip_prefix("V ") {
                let (name, value) = header.split_once(": ")?;
                vary.push((name.to_string(), Some(value.to_string())));
            } else if let Some(name) = text.strip_prefix("N ") {
                vary.push((name.to_string(), None));
            } else {
                break text.strip_prefix("B ")?.parse::<usize>().ok()?;
            }
        };
        let body = bytes.get(at..)?;
        (body.len() == length).then(|| Stored { url, status, headers, body: body.to_vec(), request_time, response_time, vary })
    }
}

fn header<'a>(headers: &'a [(String, String)], name: &str) -> Option<&'a str> {
    headers.iter().find(|(n, _)| n.eq_ignore_ascii_case(name)).map(|(_, v)| v.as_str())
}

/// A request header's value (all of them, joined, if it's there more than
/// once).
fn request_value(request: &[(String, String)], name: &str) -> Option<String> {
    let values: Vec<&str> = request.iter().filter(|(n, _)| n.eq_ignore_ascii_case(name)).map(|(_, v)| v.trim()).collect();
    (!values.is_empty()).then(|| values.join(", "))
}

/// Whether `Cache-Control` has `name` (`no-store`, say).
fn directive(headers: &[(String, String)], name: &str) -> bool {
    directive_value(headers, name).is_some()
}

/// A `Cache-Control` directive's value ("" if it has none), if it's there.
fn directive_value<'a>(headers: &'a [(String, String)], name: &str) -> Option<&'a str> {
    headers
        .iter()
        .filter(|(n, _)| n.eq_ignore_ascii_case("cache-control"))
        .flat_map(|(_, v)| v.split(','))
        .map(str::trim)
        .find_map(|part| {
            let (key, value) = part.split_once('=').unwrap_or((part, ""));
            key.trim().eq_ignore_ascii_case(name).then(|| value.trim().trim_matches('"'))
        })
}

/// How long an answer is good for, from when it came: `max-age`, else
/// `Expires` less `Date`, else a guess from `Last-Modified`, else 0.
pub fn lifetime(status: u16, headers: &[(String, String)], response_time: u64) -> u64 {
    if let Some(age) = directive_value(headers, "max-age") {
        // (A max-age that isn't a number makes it stale.)
        return age.parse().unwrap_or(0);
    }
    let date = header(headers, "date").and_then(parse_date).unwrap_or(response_time);
    if let Some(expires) = header(headers, "expires") {
        // (One that can't be read, like "0", is in the past.)
        return parse_date(expires).map_or(0, |expires| expires.saturating_sub(date));
    }
    if CACHEABLE.contains(&status)
        && let Some(modified) = header(headers, "last-modified").and_then(parse_date)
    {
        return (date.saturating_sub(modified) / 10).min(MAX_HEURISTIC);
    }
    0
}

/// Whether an answer may be kept: the request's method and headers, and
/// the answer's status and headers.
pub fn storable(method: &str, request: &[(String, String)], status: u16, headers: &[(String, String)]) -> bool {
    method.eq_ignore_ascii_case("GET")
        && CACHEABLE.contains(&status)
        && !directive(request, "no-store")
        && !directive(headers, "no-store")
        && request_value(request, "range").is_none()
        && header(headers, "content-range").is_none()
        && !header(headers, "vary").is_some_and(|v| v.split(',').any(|n| n.trim() == "*"))
        // Worth keeping: it has a lifetime, or can be asked about.
        && (lifetime(status, headers, 0) > 0 || header(headers, "etag").is_some() || header(headers, "last-modified").is_some() || directive(headers, "no-cache"))
}

/// What the cache has for a request.
#[derive(Debug, PartialEq, Eq)]
pub enum Lookup {
    /// An answer to use as it is.
    Fresh(Stored),
    /// One to ask about: send these headers with the request, and if the
    /// answer is 304, use what `refresh` gives.
    Stale(Vec<(String, String)>),
    Miss,
}

/// Answers kept in memory, by address, with a size limit.
pub struct Cache {
    entries: BTreeMap<String, (Stored, u64)>,
    used: usize,
    pub limit: usize,
    /// Bumped on every use, to know which was used longest ago.
    clock: u64,
}

impl Cache {
    pub fn new(limit: usize) -> Cache {
        Cache { entries: BTreeMap::new(), used: 0, limit, clock: 0 }
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// How much room the answers take.
    pub fn used(&self) -> usize {
        self.used
    }

    /// What's kept for a GET of `url` with `request` headers.
    pub fn lookup(&mut self, url: &str, request: &[(String, String)], now: u64, mode: Mode) -> Lookup {
        if matches!(mode, Mode::Bypass | Mode::Reload) || request_value(request, "range").is_some() {
            return Lookup::Miss;
        }
        self.clock += 1;
        let clock = self.clock;
        let Some((stored, used)) = self.entries.get_mut(url) else { return Lookup::Miss };
        if !stored.matches(request) {
            return Lookup::Miss;
        }
        *used = clock;
        let revalidate = mode == Mode::Revalidate || directive(request, "no-cache") || request_value(request, "pragma").is_some_and(|p| p.contains("no-cache"));
        if !revalidate && stored.fresh(now) {
            return Lookup::Fresh(stored.clone());
        }
        let validators = stored.validators();
        if validators.is_empty() { Lookup::Miss } else { Lookup::Stale(validators) }
    }

    /// Keeps an answer (if it may be kept, and isn't too big); returns
    /// whether it did.
    pub fn store(&mut self, stored: Stored) -> bool {
        if stored.size() > self.limit / 4 {
            return false;
        }
        self.remove(&stored.url);
        self.clock += 1;
        self.used += stored.size();
        self.entries.insert(stored.url.clone(), (stored, self.clock));
        self.shrink();
        true
    }

    /// The answer to a request, made into one to keep (or `None` if it
    /// can't be kept): its address, the request's method and headers, the
    /// answer's status, headers and body, and when it was asked for and
    /// came.
    #[allow(clippy::too_many_arguments)]
    pub fn entry(url: &str, method: &str, request: &[(String, String)], status: u16, headers: &[(String, String)], body: Vec<u8>, request_time: u64, response_time: u64) -> Option<Stored> {
        if !storable(method, request, status, headers) {
            return None;
        }
        let vary = header(headers, "vary")
            .map(|v| v.split(',').map(|n| n.trim().to_ascii_lowercase()).filter(|n| !n.is_empty()).map(|n| { let value = request_value(request, &n); (n, value) }).collect())
            .unwrap_or_default();
        let headers = headers
            .iter()
            .filter(|(n, _)| !NOT_KEPT.iter().any(|k| n.eq_ignore_ascii_case(k)))
            .map(|(n, v)| (n.to_ascii_lowercase(), v.clone()))
            .collect();
        Some(Stored { url: url.to_string(), status, headers, body, request_time, response_time, vary })
    }

    /// A 304 came for `url`: freshens the kept answer with its headers,
    /// and returns it to use.
    pub fn refresh(&mut self, url: &str, headers: &[(String, String)], request_time: u64, response_time: u64) -> Option<Stored> {
        let (stored, _) = self.entries.get_mut(url)?;
        for (name, value) in headers {
            let name = name.to_ascii_lowercase();
            if NOT_KEPT.contains(&name.as_str()) || NOT_UPDATED.contains(&name.as_str()) {
                continue;
            }
            match stored.headers.iter_mut().find(|(n, _)| *n == name) {
                Some(slot) => slot.1 = value.clone(),
                None => stored.headers.push((name, value.clone())),
            }
        }
        stored.request_time = request_time;
        stored.response_time = response_time;
        Some(stored.clone())
    }

    pub fn remove(&mut self, url: &str) -> Option<Stored> {
        let (stored, _) = self.entries.remove(url)?;
        self.used -= stored.size();
        Some(stored)
    }

    /// Lets go of those used longest ago until it's within its limit.
    fn shrink(&mut self) {
        while self.used > self.limit {
            let Some(oldest) = self.entries.iter().min_by_key(|(_, (_, used))| *used).map(|(url, _)| url.clone()) else { break };
            self.remove(&oldest);
        }
    }

    pub fn clear(&mut self) {
        self.entries.clear();
        self.used = 0;
    }
}

/// What's kept on disk: each answer in a file of its own (named by
/// `file_name`), listed here with its size and when it was last used, so
/// the disk's limit can be kept without reading the files. Saved as a
/// line per answer: `name size last-used url`.
#[derive(Default, Debug, PartialEq, Eq)]
pub struct DiskIndex {
    entries: BTreeMap<String, (String, u64, u64)>,
    used: u64,
    /// Changed since it was last saved.
    pub changed: bool,
}

/// The file an address's answer is kept in: its hash (FNV-1a, 64 bits),
/// in hex.
pub fn file_name(url: &str) -> String {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in url.bytes() {
        hash = (hash ^ byte as u64).wrapping_mul(0x0100_0000_01b3);
    }
    format!("{hash:016x}")
}

impl DiskIndex {
    pub fn parse(text: &str) -> DiskIndex {
        let mut index = DiskIndex::default();
        for line in text.lines() {
            let mut parts = line.splitn(4, ' ');
            let (Some(name), Some(size), Some(used), Some(url)) = (parts.next(), parts.next(), parts.next(), parts.next()) else { continue };
            let (Ok(size), Ok(used)) = (size.parse::<u64>(), used.parse::<u64>()) else { continue };
            if name != file_name(url) {
                continue;
            }
            index.used += size;
            index.entries.insert(url.to_string(), (name.to_string(), size, used));
        }
        index
    }

    pub fn to_text(&self) -> String {
        let mut text = String::new();
        for (url, (name, size, used)) in &self.entries {
            text.push_str(&format!("{name} {size} {used} {url}\n"));
        }
        text
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn used(&self) -> u64 {
        self.used
    }

    /// The file `url`'s answer is in, if it's on disk; marks it used.
    pub fn find(&mut self, url: &str, now: u64) -> Option<String> {
        let (name, _, used) = self.entries.get_mut(url)?;
        *used = now;
        self.changed = true;
        Some(name.clone())
    }

    /// Notes an answer written to disk (`size` bytes); returns the files
    /// to delete to stay within `limit` (never the new one, unless it's
    /// bigger than the limit by itself).
    pub fn add(&mut self, url: &str, size: u64, now: u64, limit: u64) -> Vec<String> {
        let mut gone = self.remove(url).into_iter().collect::<Vec<_>>();
        // (`remove` gave back the file this one replaces: same name, so
        // it isn't to be deleted.)
        gone.clear();
        let name = file_name(url);
        self.entries.insert(url.to_string(), (name, size, now));
        self.used += size;
        self.changed = true;
        while self.used > limit {
            let oldest = self.entries.iter().filter(|(u, _)| self.entries.len() == 1 || *u != url).min_by_key(|(_, (_, _, used))| *used).map(|(u, _)| u.clone());
            let Some(oldest) = oldest else { break };
            if let Some(file) = self.remove(&oldest) {
                gone.push(file);
            }
        }
        gone
    }

    /// Forgets an answer; returns its file, to delete.
    pub fn remove(&mut self, url: &str) -> Option<String> {
        let (name, size, _) = self.entries.remove(url)?;
        self.used -= size;
        self.changed = true;
        Some(name)
    }

    /// Forgets them all; returns their files.
    pub fn clear(&mut self) -> Vec<String> {
        self.used = 0;
        self.changed = true;
        core::mem::take(&mut self.entries).into_values().map(|(name, _, _)| name).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::vec;

    fn h(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
        pairs.iter().map(|(n, v)| (n.to_string(), v.to_string())).collect()
    }

    /// 1 Dec 2026, 00:00:00 UTC.
    const NOW: u64 = 1_796_083_200;
    const DATE: &str = "Tue, 01 Dec 2026 00:00:00 GMT";

    fn kept(headers: &[(&str, &str)]) -> Stored {
        Cache::entry("https://example.com/a", "GET", &[], 200, &h(headers), b"body".to_vec(), NOW, NOW).expect("storable")
    }

    #[test]
    fn how_long_answers_are_good_for() {
        assert_eq!(parse_date(DATE), Some(NOW));
        // max-age wins over Expires.
        assert_eq!(lifetime(200, &h(&[("Cache-Control", "public, max-age=600"), ("Expires", "Tue, 01 Dec 2026 01:00:00 GMT"), ("Date", DATE)]), NOW), 600);
        assert_eq!(lifetime(200, &h(&[("Expires", "Tue, 01 Dec 2026 01:00:00 GMT"), ("Date", DATE)]), NOW), 3600);
        assert_eq!(lifetime(200, &h(&[("Expires", "0"), ("Date", DATE)]), NOW), 0, "an unreadable Expires is in the past");
        // A tenth of its time unchanged (ten days: one day), at most a day.
        assert_eq!(lifetime(200, &h(&[("Last-Modified", "Sat, 21 Nov 2026 00:00:00 GMT"), ("Date", DATE)]), NOW), 86_400);
        assert_eq!(lifetime(200, &h(&[("Last-Modified", "Mon, 30 Nov 2026 14:00:00 GMT"), ("Date", DATE)]), NOW), 3_600);
        assert_eq!(lifetime(206, &h(&[("Last-Modified", "Mon, 30 Nov 2026 14:00:00 GMT")]), NOW), 0, "no guessing for a 206");
        assert_eq!(lifetime(200, &[], NOW), 0);
        // Age counts: from the header, and the time kept since.
        let mut stored = kept(&[("Cache-Control", "max-age=100"), ("Age", "30"), ("Date", DATE)]);
        assert_eq!(stored.age(NOW), 30);
        assert!(stored.fresh(NOW + 69));
        assert!(!stored.fresh(NOW + 70));
        // A Date far from this computer's clock (one of them is wrong:
        // here, five and a half hours, as a clock kept in Indian time and
        // read as UTC) doesn't make it old.
        stored.headers = h(&[("cache-control", "max-age=100"), ("date", "Mon, 30 Nov 2026 18:30:00 GMT")]);
        assert_eq!(stored.age(NOW), 0);
        assert!(stored.fresh(NOW + 99));
        // no-cache: kept, but always asked about.
        assert!(!kept(&[("Cache-Control", "no-cache, max-age=1000"), ("ETag", "\"x\"")]).fresh(NOW));
    }

    #[test]
    fn what_may_be_kept() {
        let ok = h(&[("Cache-Control", "max-age=60")]);
        assert!(storable("GET", &[], 200, &ok));
        assert!(!storable("POST", &[], 200, &ok));
        assert!(!storable("GET", &[], 500, &ok));
        assert!(!storable("GET", &[], 206, &h(&[("Cache-Control", "max-age=60"), ("Content-Range", "bytes 0-1/2")])));
        assert!(!storable("GET", &h(&[("Range", "bytes=0-")]), 200, &ok));
        assert!(!storable("GET", &[], 200, &h(&[("Cache-Control", "max-age=60, no-store")])));
        assert!(!storable("GET", &h(&[("Cache-Control", "no-store")]), 200, &ok));
        assert!(!storable("GET", &[], 200, &h(&[("Cache-Control", "max-age=60"), ("Vary", "*")])));
        assert!(!storable("GET", &[], 200, &[]), "nothing to say how long, and no validator");
        assert!(storable("GET", &[], 200, &h(&[("ETag", "\"1\"")])), "no lifetime, but it can be asked about");
        assert!(storable("GET", &[], 404, &h(&[("Cache-Control", "max-age=60")])));
        // Cookies aren't kept with it.
        let stored = Cache::entry("https://x/", "GET", &[], 200, &h(&[("Cache-Control", "max-age=9"), ("Set-Cookie", "a=b"), ("Content-Type", "text/css")]), Vec::new(), NOW, NOW).unwrap();
        assert_eq!(stored.headers, h(&[("cache-control", "max-age=9"), ("content-type", "text/css")]));
    }

    #[test]
    fn fresh_stale_and_asking_again() {
        let mut cache = Cache::new(1 << 20);
        let url = "https://example.com/a";
        assert_eq!(cache.lookup(url, &[], NOW, Mode::Normal), Lookup::Miss);
        assert!(cache.store(kept(&[("Cache-Control", "max-age=60"), ("ETag", "\"v1\""), ("Last-Modified", "Mon, 30 Nov 2026 00:00:00 GMT"), ("Date", DATE)])));
        let Lookup::Fresh(stored) = cache.lookup(url, &[], NOW + 10, Mode::Normal) else { panic!("fresh") };
        assert_eq!(stored.body, b"body");
        // Reloading asks again; so does a stale one.
        let validators = h(&[("If-None-Match", "\"v1\""), ("If-Modified-Since", "Mon, 30 Nov 2026 00:00:00 GMT")]);
        assert_eq!(cache.lookup(url, &[], NOW + 10, Mode::Revalidate), Lookup::Stale(validators.clone()));
        assert_eq!(cache.lookup(url, &h(&[("Cache-Control", "no-cache")]), NOW + 10, Mode::Normal), Lookup::Stale(validators.clone()));
        assert_eq!(cache.lookup(url, &[], NOW + 61, Mode::Normal), Lookup::Stale(validators));
        assert_eq!(cache.lookup(url, &[], NOW, Mode::Bypass), Lookup::Miss);
        assert_eq!(cache.lookup(url, &[], NOW, Mode::Reload), Lookup::Miss);
        assert_eq!(cache.lookup(url, &h(&[("Range", "bytes=0-1")]), NOW, Mode::Normal), Lookup::Miss);
        // A 304: fresh again for another minute, with its new headers.
        let later = NOW + 100;
        let refreshed = cache.refresh(url, &h(&[("Date", "Tue, 01 Dec 2026 00:01:40 GMT"), ("ETag", "\"v1\""), ("X-New", "1"), ("Content-Length", "0")]), later, later).unwrap();
        assert_eq!(refreshed.header("x-new"), Some("1"));
        assert_eq!(refreshed.body, b"body", "the body is the kept one");
        assert!(matches!(cache.lookup(url, &[], later + 30, Mode::Normal), Lookup::Fresh(_)));
        // Without validators, a stale answer is no use.
        cache.store(Cache::entry("https://example.com/b", "GET", &[], 200, &h(&[("Cache-Control", "max-age=5")]), b"b".to_vec(), NOW, NOW).unwrap());
        assert_eq!(cache.lookup("https://example.com/b", &[], NOW + 6, Mode::Normal), Lookup::Miss);
    }

    #[test]
    fn vary_keeps_answers_apart() {
        let mut cache = Cache::new(1 << 20);
        let request = h(&[("Origin", "https://a.example"), ("Accept", "text/css")]);
        let stored = Cache::entry("https://cdn/x.css", "GET", &request, 200, &h(&[("Cache-Control", "max-age=60"), ("Vary", "Origin, Cookie")]), b"x".to_vec(), NOW, NOW).unwrap();
        assert_eq!(stored.vary, vec![(String::from("origin"), Some(String::from("https://a.example"))), (String::from("cookie"), None)]);
        cache.store(stored);
        assert!(matches!(cache.lookup("https://cdn/x.css", &h(&[("origin", "https://a.example")]), NOW, Mode::Normal), Lookup::Fresh(_)));
        assert_eq!(cache.lookup("https://cdn/x.css", &h(&[("Origin", "https://b.example")]), NOW, Mode::Normal), Lookup::Miss);
        assert_eq!(cache.lookup("https://cdn/x.css", &h(&[("Origin", "https://a.example"), ("Cookie", "s=1")]), NOW, Mode::Normal), Lookup::Miss);
    }

    #[test]
    fn memory_has_a_limit() {
        let mut cache = Cache::new(4000);
        let make = |name: &str, size: usize| Cache::entry(&format!("https://x/{name}"), "GET", &[], 200, &h(&[("Cache-Control", "max-age=60")]), vec![0; size], NOW, NOW).unwrap();
        assert!(!cache.store(make("huge", 2000)), "more than a quarter of the limit");
        for name in ["a", "b", "c", "d"] {
            assert!(cache.store(make(name, 800)));
        }
        // "a" used again, so "b" is the one used longest ago when "e" comes.
        assert!(matches!(cache.lookup("https://x/a", &[], NOW, Mode::Normal), Lookup::Fresh(_)));
        cache.store(make("e", 800));
        assert!(cache.used() <= 4000);
        assert_eq!(cache.lookup("https://x/b", &[], NOW, Mode::Normal), Lookup::Miss);
        assert!(matches!(cache.lookup("https://x/a", &[], NOW, Mode::Normal), Lookup::Fresh(_)));
        assert!(matches!(cache.lookup("https://x/e", &[], NOW, Mode::Normal), Lookup::Fresh(_)));
    }

    #[test]
    fn kept_on_disk() {
        let mut stored = kept(&[("Cache-Control", "max-age=60"), ("Content-Type", "image/png")]);
        stored.vary = vec![(String::from("origin"), Some(String::from("https://a"))), (String::from("cookie"), None)];
        stored.body = vec![0, 10, 13, 255, b'\n'];
        let bytes = stored.to_bytes();
        assert_eq!(Stored::from_bytes(&bytes), Some(stored));
        assert_eq!(Stored::from_bytes(&bytes[..bytes.len() - 1]), None, "cut short");
        assert_eq!(Stored::from_bytes(b"something else"), None);

        let mut index = DiskIndex::default();
        assert!(index.add("https://x/1", 400, 1, 1000).is_empty());
        assert!(index.add("https://x/2", 400, 2, 1000).is_empty());
        assert_eq!(index.find("https://x/1", 3), Some(file_name("https://x/1")));
        // Over the limit: the one used longest ago ("2") goes.
        assert_eq!(index.add("https://x/3", 400, 4, 1000), vec![file_name("https://x/2")]);
        assert_eq!(index.used(), 800);
        // Replacing one doesn't delete its file.
        assert!(index.add("https://x/3", 500, 5, 1000).is_empty());
        let text = index.to_text();
        let again = DiskIndex::parse(&text);
        assert_eq!((again.len(), again.used()), (2, 900));
        assert_eq!(DiskIndex::parse("nonsense\n0123 5 5 https://wrong-name/\n").len(), 0);
        assert_ne!(file_name("https://x/1"), file_name("https://x/2"));
    }
}
