//! HTTP/1.1 for downloads that are read as they arrive, the half that
//! doesn't touch the network:
//!
//! - [`Request`]: a program's request, in the text form programs hand the
//!   kernel (the address, then optional `Method:`, `Header:`, `Cookie:`
//!   and `Body:` lines), checked so nothing in it can smuggle in headers,
//!   and written out as HTTP/1.1 that keeps the connection open for the
//!   next request.
//! - [`Reader`]: a response taken in as the bytes come: its head (status
//!   and headers), then its body however it's framed (a length, chunks,
//!   or until the connection closes), a piece at a time; and whether the
//!   connection may carry another request after it.
//! - Upgrades to a WebSocket: a request with an `Upgrade: websocket` line
//!   asks for one (Genesis writes the `Upgrade` and `Connection` headers
//!   itself; the program adds the `Sec-WebSocket-*` ones), and if the
//!   server agrees (101 Switching Protocols), everything after the head
//!   is the new protocol's bytes, passed on as they come.

#![cfg_attr(not(test), no_std)]

extern crate alloc;

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

/// The longest Cookie header, or other header value, a program may send,
/// and the most headers.
const MAX_VALUE: usize = 8192;
const MAX_HEADERS: usize = 40;
/// The most a response's head (status line and headers) may take.
const MAX_HEAD: usize = 64 * 1024;
/// The longest line giving a chunk's size, and the most trailers.
const MAX_CHUNK_LINE: usize = 4096;
const MAX_TRAILERS: usize = 16 * 1024;

/// The methods a request may use.
const METHODS: &[&str] = &["GET", "HEAD", "POST", "PUT", "PATCH", "DELETE", "OPTIONS"];

/// Headers Genesis writes itself, which a program can't add.
const OWN_HEADERS: &[&str] = &[
    "host",
    "content-length",
    "connection",
    "transfer-encoding",
    "accept-encoding",
    "cookie",
    "keep-alive",
    "te",
    "trailer",
    "upgrade",
    "expect",
    "proxy-connection",
];

/// Whether `name` can be a header's name (a token).
fn header_name(name: &str) -> bool {
    !name.is_empty() && name.len() <= 100 && name.bytes().all(|b| b.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&b))
}

/// A request, as a program asked for it.
#[derive(Debug, PartialEq, Eq)]
pub struct Request<'a> {
    pub method: &'a str,
    /// https:// (TLS) or http://.
    pub secure: bool,
    pub host: &'a str,
    pub port: u16,
    /// The path and query, from the `/` on.
    pub path: &'a str,
    pub headers: Vec<(&'a str, &'a str)>,
    pub cookie: Option<&'a str>,
    /// What's sent, and its type unless a header says.
    pub body: Option<(&'a str, &'a str)>,
    /// The protocol to switch to ("websocket"), if one is asked for.
    pub upgrade: Option<&'a str>,
    /// Ask for the body compressed with gzip (the program unpacks it).
    pub gzip: bool,
}

impl<'a> Request<'a> {
    /// Reads a request: the address (http:// or https://), then lines of
    /// "Method: PUT" (GET, HEAD, POST, PUT, PATCH, DELETE or OPTIONS),
    /// "Cookie: ..." (the site's cookies), "Header: Name: value" (one per
    /// header), "Upgrade: websocket" (to switch to a WebSocket),
    /// "Encoding: gzip" (to take the body compressed), a form's
    /// answer (URL-encoded: sent as a POST), and last "Body: <length>", a
    /// line break and the body (any text).
    pub fn parse(text: &'a str) -> Result<Request<'a>, String> {
        // The body comes last, and may hold line breaks of its own.
        let (head, body) = match text.find("\nBody: ") {
            Some(at) => {
                let (length, body) = text[at + 7..].split_once('\n').ok_or("the request's body is missing")?;
                if length.trim().parse::<usize>().ok() != Some(body.len()) {
                    return Err(String::from("the request's body isn't as long as it says"));
                }
                (&text[..at], Some(body))
            }
            None => (text, None),
        };
        let mut lines = head.split('\n');
        let url = lines.next().unwrap_or("");
        let (mut form, mut cookie, mut method, mut upgrade) = (None, None, None, None);
        let mut gzip = false;
        let mut headers: Vec<(&str, &str)> = Vec::new();
        for line in lines {
            // (A form's answer is URL-encoded, so it can't look like these.)
            if let Some(value) = line.strip_prefix("Cookie: ") {
                cookie = Some(value);
            } else if let Some(value) = line.strip_prefix("Method: ") {
                method = Some(value);
            } else if let Some(protocol) = line.strip_prefix("Upgrade: ") {
                upgrade = Some(protocol);
            } else if let Some(encoding) = line.strip_prefix("Encoding: ") {
                if encoding != "gzip" {
                    return Err(String::from("Genesis only takes bodies compressed with gzip"));
                }
                gzip = true;
            } else if let Some(header) = line.strip_prefix("Header: ") {
                let (name, value) = header.split_once(':').ok_or("a header has no value")?;
                headers.push((name.trim(), value.trim()));
            } else {
                form = Some(line);
            }
        }
        // Nothing that could start another header line.
        let unsafe_text = |text: &str| text.chars().any(|c| c.is_control() && c != '\t');
        if let Some(value) = cookie
            && (value.len() > MAX_VALUE || unsafe_text(value))
        {
            return Err(String::from("its cookies are too long, or have characters a header can't"));
        }
        if let Some(method) = method
            && !METHODS.contains(&method)
        {
            return Err(String::from("that isn't a method Genesis sends"));
        }
        if upgrade.is_some_and(|protocol| !protocol.eq_ignore_ascii_case("websocket")) {
            return Err(String::from("Genesis only upgrades connections to WebSockets"));
        }
        if headers.len() > MAX_HEADERS {
            return Err(String::from("the request has too many headers"));
        }
        for (name, value) in &headers {
            if !header_name(name) || value.len() > MAX_VALUE || unsafe_text(value) {
                return Err(String::from("a header has a name or value a header can't"));
            }
            if OWN_HEADERS.iter().any(|own| name.eq_ignore_ascii_case(own)) {
                return Err(format!("Genesis writes the {name} header itself"));
            }
        }
        let body = body.map(|b| (b, "text/plain;charset=UTF-8")).or(form.map(|f| (f, "application/x-www-form-urlencoded")));
        let method = method.unwrap_or(if body.is_some() { "POST" } else { "GET" });
        let (secure, rest) = if let Some(rest) = url.strip_prefix("https://") {
            (true, rest)
        } else if let Some(rest) = url.strip_prefix("http://") {
            (false, rest)
        } else {
            return Err(String::from("the address must start with http:// or https://"));
        };
        let (authority, path) = match rest.find('/') {
            Some(slash) => (&rest[..slash], &rest[slash..]),
            None => (rest, "/"),
        };
        let (host, port) = match authority.rsplit_once(':') {
            Some((host, port)) => (host, port.parse().ok().filter(|&p| p != 0).ok_or("that address's port isn't a number")?),
            None => (authority, if secure { 443 } else { 80 }),
        };
        let host_ok = |b: u8| b.is_ascii_alphanumeric() || b == b'-' || b == b'.';
        if host.is_empty() || host.len() > 253 || !host.bytes().all(host_ok) {
            return Err(String::from("that address's host name isn't one Genesis can look up"));
        }
        if path.bytes().any(|b| b <= b' ' || b == 0x7F) {
            return Err(String::from("that address has spaces or control characters in it"));
        }
        if upgrade.is_some() && (method != "GET" || body.is_some()) {
            return Err(String::from("a WebSocket is asked for with a GET, without a body"));
        }
        Ok(Request { method, secure, host, port, path, headers, cookie, body, upgrade: upgrade.map(|_| "websocket"), gzip })
    }

    /// Whether sending it twice does no more than sending it once, so it
    /// may be sent again on a fresh connection if a kept-open one turns out
    /// to have closed.
    pub fn idempotent(&self) -> bool {
        matches!(self.method, "GET" | "HEAD" | "OPTIONS" | "PUT" | "DELETE")
    }

    /// The request as HTTP/1.1, asking to keep the connection open and for
    /// the body as it is (not compressed).
    pub fn to_bytes(&self) -> Vec<u8> {
        let mut out = String::new();
        let given = |wanted: &str| self.headers.iter().any(|(name, _)| name.eq_ignore_ascii_case(wanted));
        let default_port = if self.secure { 443 } else { 80 };
        out.push_str(&format!("{} {} HTTP/1.1\r\nHost: {}", self.method, self.path, self.host));
        if self.port != default_port {
            out.push_str(&format!(":{}", self.port));
        }
        match self.upgrade {
            Some(protocol) => out.push_str(&format!("\r\nUser-Agent: GenesisOS/0.3\r\nConnection: Upgrade\r\nUpgrade: {protocol}\r\n")),
            None => out.push_str(&format!("\r\nUser-Agent: GenesisOS/0.3\r\nAccept-Encoding: {}\r\nConnection: keep-alive\r\n", if self.gzip { "gzip" } else { "identity" })),
        }
        if !given("accept") {
            out.push_str("Accept: */*\r\n");
        }
        if let Some(cookie) = self.cookie {
            out.push_str(&format!("Cookie: {cookie}\r\n"));
        }
        for (name, value) in &self.headers {
            out.push_str(&format!("{name}: {value}\r\n"));
        }
        match self.body {
            Some((body, kind)) => {
                if !given("content-type") {
                    out.push_str(&format!("Content-Type: {kind}\r\n"));
                }
                out.push_str(&format!("Content-Length: {}\r\n\r\n{body}", body.len()));
            }
            None if matches!(self.method, "POST" | "PUT" | "PATCH") => out.push_str("Content-Length: 0\r\n\r\n"),
            None => out.push_str("\r\n"),
        }
        out.into_bytes()
    }
}

/// A response's head: its status and headers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Head {
    pub status: u16,
    /// HTTP/1.1 (rather than 1.0).
    pub version_11: bool,
    /// The status line and header lines, each ending "\r\n" (without the
    /// blank line after them).
    pub text: String,
}

impl Head {
    /// Reads a head (`text` is up to, not including, the blank line).
    fn parse(text: &str) -> Result<Head, &'static str> {
        let status_line = text.split("\r\n").next().unwrap_or("");
        let mut parts = status_line.splitn(3, ' ');
        let version = parts.next().unwrap_or("");
        let status = parts.next().and_then(|s| (s.len() == 3).then(|| s.parse().ok()).flatten()).ok_or("the server's answer isn't HTTP")?;
        if !version.starts_with("HTTP/1.") {
            return Err("the server's answer isn't HTTP/1");
        }
        Ok(Head { status, version_11: version != "HTTP/1.0", text: format!("{text}\r\n") })
    }

    /// The header lines, as (name, value).
    pub fn headers(&self) -> impl Iterator<Item = (&str, &str)> {
        self.text.split("\r\n").skip(1).filter_map(|line| line.split_once(':')).map(|(name, value)| (name.trim(), value.trim()))
    }

    /// A header's value (the first, if there are several), by name in any
    /// case.
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers().find(|(n, _)| n.eq_ignore_ascii_case(name)).map(|(_, value)| value)
    }

    /// Whether a header's comma-separated values include `token` (in any
    /// case), across every header of that name.
    fn has_token(&self, name: &str, token: &str) -> bool {
        self.headers().filter(|(n, _)| n.eq_ignore_ascii_case(name)).flat_map(|(_, value)| value.split(',')).any(|t| t.trim().eq_ignore_ascii_case(token))
    }

    /// The body's length, if the headers give one (every Content-Length
    /// the same). `Err` if they disagree or aren't numbers.
    fn content_length(&self) -> Result<Option<u64>, &'static str> {
        let mut length = None;
        for value in self.headers().filter(|(n, _)| n.eq_ignore_ascii_case("content-length")).flat_map(|(_, v)| v.split(',')) {
            let value = value.trim();
            let parsed: u64 = (!value.is_empty() && value.bytes().all(|b| b.is_ascii_digit())).then(|| value.parse().ok()).flatten().ok_or("the server gave a length that isn't a number")?;
            if length.is_some_and(|l| l != parsed) {
                return Err("the server gave two different lengths");
            }
            length = Some(parsed);
        }
        Ok(length)
    }
}

/// Where a chunked body is.
#[derive(Debug)]
enum Chunk {
    /// Reading a chunk's size line.
    Size(Vec<u8>),
    /// In a chunk, with this much of it to come.
    Data(u64),
    /// After a chunk's data: its line break (how much of it seen).
    DataEnd(u8),
    /// After the last (empty) chunk: trailer lines, until a blank one.
    Trailers(Vec<u8>),
}

#[derive(Debug)]
enum State {
    /// Reading the head.
    Head(Vec<u8>),
    /// A body of known length: this much to come.
    Length(u64),
    Chunked(Chunk),
    /// A body that ends when the connection does.
    UntilClose,
    /// Switched to another protocol (a WebSocket): everything from here
    /// on is its bytes, until the connection ends.
    Upgraded,
    Done,
}

/// A response, read as it arrives.
#[derive(Debug)]
pub struct Reader {
    state: State,
    head: Option<Head>,
    /// The request was HEAD, so no body follows.
    head_request: bool,
    /// The request asked to switch protocols, so a 101 may answer it.
    upgrade: bool,
    reusable: bool,
    /// Body bytes so far.
    body_bytes: u64,
}

impl Reader {
    /// A reader for the answer to a request; `head_request` if it was a
    /// HEAD (which gets no body, whatever the headers say).
    pub fn new(head_request: bool) -> Reader {
        Reader { state: State::Head(Vec::new()), head: None, head_request, upgrade: false, reusable: false, body_bytes: 0 }
    }

    /// A reader for the answer to a request to switch protocols: after a
    /// 101 (`upgraded` then says so), the bytes that follow its head come
    /// through as body until the connection ends; any other answer is read
    /// as usual.
    pub fn upgrading() -> Reader {
        Reader { upgrade: true, ..Reader::new(false) }
    }

    /// Whether the server switched protocols.
    pub fn upgraded(&self) -> bool {
        matches!(self.state, State::Upgraded)
    }

    /// The head, once it's all here.
    pub fn head(&self) -> Option<&Head> {
        self.head.as_ref()
    }

    /// Whether the whole response has arrived.
    pub fn done(&self) -> bool {
        matches!(self.state, State::Done)
    }

    /// Body bytes so far.
    pub fn body_bytes(&self) -> u64 {
        self.body_bytes
    }

    /// Whether the connection may carry another request: the response is
    /// all here, was HTTP/1.1 without "Connection: close", its body had a
    /// length or came in chunks, and nothing came after it.
    pub fn reusable(&self) -> bool {
        self.done() && self.reusable
    }

    /// Takes `data` from the connection, adding what's body to `body`.
    /// `Err` if the response is malformed (the connection can't be used
    /// again then).
    pub fn feed(&mut self, mut data: &[u8], body: &mut Vec<u8>) -> Result<(), &'static str> {
        while !data.is_empty() {
            match &mut self.state {
                State::Head(buffer) => {
                    // Look for the blank line from a little before the new
                    // bytes, in case it straddles the two.
                    let start = buffer.len().saturating_sub(3);
                    buffer.extend_from_slice(data);
                    data = &[];
                    let Some(end) = buffer[start..].windows(4).position(|w| w == b"\r\n\r\n").map(|at| start + at) else {
                        if buffer.len() > MAX_HEAD {
                            return Err("the server's headers are too long");
                        }
                        continue;
                    };
                    if end > MAX_HEAD {
                        return Err("the server's headers are too long");
                    }
                    let rest = buffer.split_off(end + 4);
                    let text = core::str::from_utf8(&buffer[..end]).map_err(|_| "the server's headers aren't text")?;
                    let head = Head::parse(text)?;
                    self.start_body(head)?;
                    // What came after the head goes round again.
                    self.feed(&rest, body)?;
                }
                State::Length(left) => {
                    let take = (*left).min(data.len() as u64) as usize;
                    body.extend_from_slice(&data[..take]);
                    self.body_bytes += take as u64;
                    *left -= take as u64;
                    data = &data[take..];
                    if *left == 0 {
                        self.state = State::Done;
                    }
                }
                State::UntilClose | State::Upgraded => {
                    body.extend_from_slice(data);
                    self.body_bytes += data.len() as u64;
                    data = &[];
                }
                State::Chunked(chunk) => match chunk {
                    Chunk::Size(line) => {
                        let Some(newline) = data.iter().position(|&b| b == b'\n') else {
                            line.extend_from_slice(data);
                            data = &[];
                            if line.len() > MAX_CHUNK_LINE {
                                return Err("a chunk's size line is too long");
                            }
                            continue;
                        };
                        line.extend_from_slice(&data[..newline]);
                        data = &data[newline + 1..];
                        let text = core::str::from_utf8(line).map_err(|_| "a chunk's size isn't text")?;
                        let digits = text.trim_end_matches('\r').split(';').next().unwrap_or("").trim();
                        let size = (!digits.is_empty() && digits.len() <= 15).then(|| u64::from_str_radix(digits, 16).ok()).flatten().ok_or("a chunk's size isn't a number")?;
                        *chunk = if size == 0 { Chunk::Trailers(Vec::new()) } else { Chunk::Data(size) };
                    }
                    Chunk::Data(left) => {
                        let take = (*left).min(data.len() as u64) as usize;
                        body.extend_from_slice(&data[..take]);
                        self.body_bytes += take as u64;
                        *left -= take as u64;
                        data = &data[take..];
                        if *left == 0 {
                            *chunk = Chunk::DataEnd(0);
                        }
                    }
                    Chunk::DataEnd(seen) => {
                        let expected = if *seen == 0 { b'\r' } else { b'\n' };
                        if data[0] != expected {
                            return Err("a chunk doesn't end where its size says");
                        }
                        data = &data[1..];
                        if *seen == 0 {
                            *seen = 1;
                        } else {
                            *chunk = Chunk::Size(Vec::new());
                        }
                    }
                    Chunk::Trailers(lines) => {
                        lines.push(data[0]);
                        data = &data[1..];
                        if lines.as_slice() == b"\r\n" || lines.ends_with(b"\r\n\r\n") {
                            self.state = State::Done;
                        } else if lines.len() > MAX_TRAILERS {
                            return Err("the server's trailers are too long");
                        }
                    }
                },
                State::Done => {
                    // More than was asked for: the connection is out of
                    // step, so it can't be trusted with another request.
                    self.reusable = false;
                    data = &[];
                }
            }
        }
        Ok(())
    }

    /// The head has arrived: decides how the body is framed.
    fn start_body(&mut self, head: Head) -> Result<(), &'static str> {
        let status = head.status;
        if status == 101 {
            if !self.upgrade {
                return Err("the server switched to another protocol");
            }
            self.reusable = false;
            self.state = State::Upgraded;
            self.head = Some(head);
            return Ok(());
        }
        if (100..200).contains(&status) {
            // An interim answer (Continue, Early Hints): the real one follows.
            self.state = State::Head(Vec::new());
            return Ok(());
        }
        let closes = head.has_token("connection", "close");
        let length = head.content_length()?;
        let encodings: Vec<&str> = head.headers().filter(|(n, _)| n.eq_ignore_ascii_case("transfer-encoding")).flat_map(|(_, v)| v.split(',')).map(str::trim).filter(|t| !t.is_empty()).collect();
        self.reusable = head.version_11 && !closes;
        self.state = if self.head_request || status == 204 || status == 304 {
            State::Done
        } else if let Some(last) = encodings.last() {
            // (With a length too, the length is ignored, and the connection
            // isn't trusted again.)
            self.reusable &= length.is_none();
            if last.eq_ignore_ascii_case("chunked") {
                State::Chunked(Chunk::Size(Vec::new()))
            } else {
                self.reusable = false;
                State::UntilClose
            }
        } else if let Some(length) = length {
            if length == 0 { State::Done } else { State::Length(length) }
        } else {
            self.reusable = false;
            State::UntilClose
        };
        self.head = Some(head);
        Ok(())
    }

    /// The connection has ended. That's the end of a body that runs until
    /// it does; anything else cut short is an error.
    pub fn end_of_input(&mut self) -> Result<(), &'static str> {
        self.reusable = false;
        match self.state {
            State::Done => Ok(()),
            State::UntilClose | State::Upgraded => {
                self.state = State::Done;
                Ok(())
            }
            State::Head(_) => Err("the server closed the connection without answering"),
            _ => Err("the connection closed before the whole answer arrived"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Feeds `raw` in pieces of `step` bytes; returns the body.
    fn read_in_steps(reader: &mut Reader, raw: &[u8], step: usize) -> Result<Vec<u8>, &'static str> {
        let mut body = Vec::new();
        for piece in raw.chunks(step) {
            reader.feed(piece, &mut body)?;
        }
        Ok(body)
    }

    #[test]
    fn length_framed_body_in_any_pieces() {
        let raw = b"HTTP/1.1 206 Partial Content\r\nContent-Range: bytes 0-9/100\r\nContent-Length: 10\r\n\r\n0123456789";
        for step in [1, 2, 3, 7, 64, raw.len()] {
            let mut reader = Reader::new(false);
            let body = read_in_steps(&mut reader, raw, step).unwrap();
            assert_eq!(body, b"0123456789");
            assert!(reader.done() && reader.reusable(), "step {step}");
            let head = reader.head().unwrap();
            assert_eq!(head.status, 206);
            assert_eq!(head.header("content-range"), Some("bytes 0-9/100"));
            assert_eq!(head.text, "HTTP/1.1 206 Partial Content\r\nContent-Range: bytes 0-9/100\r\nContent-Length: 10\r\n");
        }
    }

    #[test]
    fn chunked_body_with_extensions_and_trailers() {
        let raw = b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n4;ext=1\r\nWiki\r\n5\r\npedia\r\nE\r\n in\r\n\r\nchunks.\r\n0\r\nExpires: never\r\n\r\n";
        for step in [1, 3, 5, 100] {
            let mut reader = Reader::new(false);
            let body = read_in_steps(&mut reader, raw, step).unwrap();
            assert_eq!(body, b"Wikipedia in\r\n\r\nchunks.");
            assert!(reader.done() && reader.reusable(), "step {step}");
        }
    }

    #[test]
    fn chunked_without_trailers() {
        let mut reader = Reader::new(false);
        let body = read_in_steps(&mut reader, b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n3\r\nabc\r\n0\r\n\r\n", 1).unwrap();
        assert_eq!(body, b"abc");
        assert!(reader.reusable());
    }

    #[test]
    fn bad_chunks_are_errors() {
        for raw in [&b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\nzz\r\n"[..], b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n3\r\nabcX"] {
            let mut reader = Reader::new(false);
            assert!(read_in_steps(&mut reader, raw, 1).is_err());
        }
    }

    #[test]
    fn interim_answers_are_skipped() {
        let mut reader = Reader::new(false);
        let raw = b"HTTP/1.1 100 Continue\r\n\r\nHTTP/1.1 103 Early Hints\r\nLink: </a.css>\r\n\r\nHTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok";
        assert_eq!(read_in_steps(&mut reader, raw, 4).unwrap(), b"ok");
        assert_eq!(reader.head().unwrap().status, 200);
    }

    #[test]
    fn no_body_for_head_204_and_304() {
        let mut reader = Reader::new(true);
        read_in_steps(&mut reader, b"HTTP/1.1 200 OK\r\nContent-Length: 500\r\n\r\n", 7).unwrap();
        assert!(reader.done() && reader.reusable());
        for status in ["204 No Content", "304 Not Modified"] {
            let mut reader = Reader::new(false);
            read_in_steps(&mut reader, format!("HTTP/1.1 {status}\r\n\r\n").as_bytes(), 3).unwrap();
            assert!(reader.done() && reader.reusable());
        }
    }

    #[test]
    fn until_close_bodies_and_cut_off_answers() {
        let mut reader = Reader::new(false);
        let body = read_in_steps(&mut reader, b"HTTP/1.0 200 OK\r\n\r\nall of it", 2).unwrap();
        assert_eq!(body, b"all of it");
        assert!(!reader.done());
        reader.end_of_input().unwrap();
        assert!(reader.done() && !reader.reusable());

        let mut reader = Reader::new(false);
        read_in_steps(&mut reader, b"HTTP/1.1 200 OK\r\nContent-Length: 10\r\n\r\nshort", 3).unwrap();
        assert!(reader.end_of_input().is_err());
        let mut reader = Reader::new(false);
        assert!(reader.end_of_input().is_err());
    }

    #[test]
    fn when_the_connection_can_be_used_again() {
        let reusable = |raw: &[u8]| {
            let mut reader = Reader::new(false);
            let mut body = Vec::new();
            reader.feed(raw, &mut body).unwrap();
            reader.reusable()
        };
        assert!(reusable(b"HTTP/1.1 200 OK\r\nContent-Length: 1\r\n\r\nx"));
        assert!(!reusable(b"HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Length: 1\r\n\r\nx"));
        assert!(!reusable(b"HTTP/1.1 200 OK\r\nConnection: Keep-Alive, Close\r\nContent-Length: 1\r\n\r\nx"));
        assert!(!reusable(b"HTTP/1.0 200 OK\r\nContent-Length: 1\r\n\r\nx"));
        // More bytes than the answer had.
        assert!(!reusable(b"HTTP/1.1 200 OK\r\nContent-Length: 1\r\n\r\nxy"));
        // A length and chunks both.
        assert!(!reusable(b"HTTP/1.1 200 OK\r\nContent-Length: 3\r\nTransfer-Encoding: chunked\r\n\r\n1\r\nx\r\n0\r\n\r\n"));
    }

    #[test]
    fn malformed_heads_and_lengths() {
        for raw in [
            &b"SSH-2.0-OpenSSH\r\n\r\n"[..],
            b"HTTP/1.1 2000 OK\r\n\r\n",
            b"HTTP/1.1 200 OK\r\nContent-Length: 12, 13\r\n\r\n",
            b"HTTP/1.1 200 OK\r\nContent-Length: -1\r\n\r\n",
            b"HTTP/1.1 101 Switching Protocols\r\n\r\n",
        ] {
            let mut reader = Reader::new(false);
            assert!(reader.feed(raw, &mut Vec::new()).is_err(), "{}", String::from_utf8_lossy(raw));
        }
        let mut reader = Reader::new(false);
        let mut body = Vec::new();
        reader.feed(b"HTTP/1.1 200 OK\r\nContent-Length: 2, 2\r\n\r\nhi", &mut body).unwrap();
        assert_eq!(body, b"hi");
        let mut reader = Reader::new(false);
        let huge = alloc::vec![b'a'; MAX_HEAD + 10];
        assert!(reader.feed(b"HTTP/1.1 200 OK\r\nX: ", &mut body).is_ok());
        assert!(reader.feed(&huge, &mut body).is_err());
    }

    #[test]
    fn requests_are_checked_and_written() {
        let request = Request::parse("https://media.example.com/video.webm?id=7\nHeader: Range: bytes=100-199\nCookie: a=b").unwrap();
        assert_eq!((request.secure, request.host, request.port, request.path, request.method), (true, "media.example.com", 443, "/video.webm?id=7", "GET"));
        assert!(request.idempotent());
        let bytes = String::from_utf8(request.to_bytes()).unwrap();
        assert_eq!(
            bytes,
            "GET /video.webm?id=7 HTTP/1.1\r\nHost: media.example.com\r\nUser-Agent: GenesisOS/0.3\r\nAccept-Encoding: identity\r\nConnection: keep-alive\r\nAccept: */*\r\nCookie: a=b\r\nRange: bytes=100-199\r\n\r\n"
        );

        let request = Request::parse("http://10.0.2.2:8000\nMethod: POST\nBody: 5\nhello").unwrap();
        assert_eq!((request.secure, request.host, request.port, request.path), (false, "10.0.2.2", 8000, "/"));
        assert!(!request.idempotent());
        let bytes = String::from_utf8(request.to_bytes()).unwrap();
        assert!(bytes.starts_with("POST / HTTP/1.1\r\nHost: 10.0.2.2:8000\r\n"));
        assert!(bytes.ends_with("Content-Type: text/plain;charset=UTF-8\r\nContent-Length: 5\r\n\r\nhello"));
    }

    #[test]
    fn upgrading_to_a_websocket() {
        let request = Request::parse("https://echo.example/chat\nUpgrade: websocket\nHeader: Sec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\nHeader: Sec-WebSocket-Version: 13\nHeader: Origin: https://page.example").unwrap();
        assert_eq!(request.upgrade, Some("websocket"));
        let bytes = String::from_utf8(request.to_bytes()).unwrap();
        assert_eq!(
            bytes,
            "GET /chat HTTP/1.1\r\nHost: echo.example\r\nUser-Agent: GenesisOS/0.3\r\nConnection: Upgrade\r\nUpgrade: websocket\r\nAccept: */*\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\nSec-WebSocket-Version: 13\r\nOrigin: https://page.example\r\n\r\n"
        );
        // Only to WebSockets, with a GET; and never by a header of the
        // program's own.
        assert!(Request::parse("https://x/\nUpgrade: h2c").is_err());
        assert!(Request::parse("https://x/\nUpgrade: websocket\nMethod: POST").is_err());
        assert!(Request::parse("https://x/\nUpgrade: websocket\nBody: 2\nhi").is_err());
        assert!(Request::parse("https://x/\nHeader: Upgrade: websocket").is_err());
        assert!(Request::parse("https://x/\nHeader: Connection: Upgrade").is_err());
        // A body taken compressed, if the program asks.
        let packed = String::from_utf8(Request::parse("https://x/page\nEncoding: gzip").unwrap().to_bytes()).unwrap();
        assert!(packed.contains("\r\nAccept-Encoding: gzip\r\n"), "{packed}");
        assert!(Request::parse("https://x/\nEncoding: br").is_err());
        assert!(Request::parse("https://x/\nHeader: Accept-Encoding: gzip").is_err());

        // The server agrees: what comes after the head is the WebSocket's.
        let mut reader = Reader::upgrading();
        let raw = b"HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: s3pPLMBiTxaQ9kYGzzhZRbK+xOo=\r\n\r\n\x81\x02hi";
        let body = read_in_steps(&mut reader, raw, 5).unwrap();
        assert!(reader.upgraded() && !reader.done() && !reader.reusable());
        assert_eq!(reader.head().unwrap().status, 101);
        assert_eq!(body, b"\x81\x02hi");
        reader.end_of_input().unwrap();
        assert!(reader.done() && !reader.reusable());
        // It doesn't: an ordinary answer.
        let mut reader = Reader::upgrading();
        assert_eq!(read_in_steps(&mut reader, b"HTTP/1.1 403 Forbidden\r\nContent-Length: 2\r\n\r\nno", 3).unwrap(), b"no");
        assert!(reader.done() && !reader.upgraded());
        // A 101 nobody asked for is still an error.
        assert!(read_in_steps(&mut Reader::new(false), b"HTTP/1.1 101 Switching Protocols\r\n\r\n", 100).is_err());
    }

    #[test]
    fn requests_that_could_smuggle_headers_are_refused() {
        for text in [
            "http://example.com/\nHeader: X: a\rInjected: b",
            "http://example.com/\nHeader: Host: other",
            "http://example.com/\nHeader: Bad Name: x",
            "http://example.com/\nCookie: a=b\r\nX: y",
            "http://exa mple.com/",
            "http://example.com\r/",
            "http://example.com/a b",
            "http://example.com:0/",
            "http://example.com:99999/",
            "ftp://example.com/",
            "http://example.com/\nMethod: TRACE",
            "http://example.com/\nBody: 9\nshort",
        ] {
            assert!(Request::parse(text).is_err(), "{text:?}");
        }
    }
}
