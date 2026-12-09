//! Taking an HTTP/1.x response apart: its status, its headers, and its
//! body (put back together if it came in chunks), as text.

use alloc::string::{String, ToString};
use alloc::vec::Vec;

pub struct Response {
    pub status: u16,
    /// Header names in lowercase.
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

impl Response {
    pub fn parse(raw: &[u8]) -> Option<Response> {
        let end = raw.windows(4).position(|w| w == b"\r\n\r\n")?;
        let head = core::str::from_utf8(&raw[..end]).ok()?;
        let mut lines = head.split("\r\n");
        let status_line = lines.next()?;
        if !status_line.starts_with("HTTP/") {
            return None;
        }
        let status = status_line.split(' ').nth(1)?.parse().ok()?;
        let headers: Vec<(String, String)> =
            lines.filter_map(|line| line.split_once(':')).map(|(name, value)| (name.trim().to_ascii_lowercase(), value.trim().to_string())).collect();
        let mut response = Response { status, headers, body: raw[end + 4..].to_vec() };
        if response.header("transfer-encoding").is_some_and(|t| t.eq_ignore_ascii_case("chunked")) {
            response.body = dechunk(&response.body);
        }
        Some(response)
    }

    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers.iter().find(|(n, _)| n == name).map(|(_, v)| v.as_str())
    }

    /// Whether it's a redirect, and where to.
    pub fn redirect(&self) -> Option<&str> {
        matches!(self.status, 301 | 302 | 303 | 307 | 308).then(|| self.header("location")).flatten()
    }

    pub fn content_type(&self) -> String {
        self.header("content-type").unwrap_or("text/html").split(';').next().unwrap_or("").trim().to_ascii_lowercase()
    }

    /// The body as text: in the character set the headers say (UTF-8, or
    /// Latin-1 and Windows' version of it).
    pub fn text(&self) -> String {
        let charset = self.header("content-type").unwrap_or("").to_ascii_lowercase();
        if charset.contains("iso-8859-1") || charset.contains("windows-1252") || charset.contains("latin1") {
            return self.body.iter().map(|&b| b as char).collect();
        }
        String::from_utf8_lossy(&self.body).into_owned()
    }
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_responses() {
        let raw = b"HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nServer: x\r\n\r\n<p>Hi</p>";
        let response = Response::parse(raw).unwrap();
        assert_eq!(response.status, 200);
        assert_eq!(response.content_type(), "text/html");
        assert_eq!(response.text(), "<p>Hi</p>");
        assert_eq!(response.redirect(), None);

        let moved = Response::parse(b"HTTP/1.1 301 Moved\r\nLocation: https://example.com/\r\n\r\n").unwrap();
        assert_eq!(moved.redirect(), Some("https://example.com/"));

        let chunked = b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n4\r\nWiki\r\n5\r\npedia\r\nE\r\n in\r\n\r\nchunks.\r\n0\r\n\r\n";
        assert_eq!(Response::parse(chunked).unwrap().text(), "Wikipedia in\r\n\r\nchunks.");

        let latin = b"HTTP/1.0 200 OK\r\nContent-Type: text/plain; charset=ISO-8859-1\r\n\r\ncaf\xe9";
        assert_eq!(Response::parse(latin).unwrap().text(), "café");
    }
}
