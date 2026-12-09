//! Web addresses: http:// and https:// ones, and resolving a link on a page
//! into the address it leads to (RFC 3986, in the parts pages use).

use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

/// An address taken apart.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Url {
    /// "http" or "https".
    pub scheme: String,
    /// The host, and a port if one was given ("example.com:8080").
    pub authority: String,
    /// The path and query, starting with "/".
    pub path: String,
}

impl Url {
    pub fn parse(text: &str) -> Option<Url> {
        let text = text.trim();
        let (scheme, rest) = text.split_once("://")?;
        let scheme = scheme.to_ascii_lowercase();
        if scheme != "http" && scheme != "https" {
            return None;
        }
        let rest = rest.split('#').next().unwrap_or("");
        let end = rest.find(['/', '?']).unwrap_or(rest.len());
        let (authority, path) = rest.split_at(end);
        if authority.is_empty() || authority.contains(char::is_whitespace) {
            return None;
        }
        let path = match path {
            "" => String::from("/"),
            p if p.starts_with('?') => format!("/{p}"),
            p => p.to_string(),
        };
        Some(Url { scheme, authority: authority.to_ascii_lowercase(), path })
    }

    /// The host, without any port.
    pub fn host(&self) -> &str {
        self.authority.split(':').next().unwrap_or(&self.authority)
    }

    /// Where `link` (as written on this page) leads, if it's somewhere a
    /// browser can go (not mailto:, javascript: and so on).
    pub fn join(&self, link: &str) -> Option<Url> {
        let link = link.trim();
        let lower = link.to_ascii_lowercase();
        if lower.starts_with("http://") || lower.starts_with("https://") {
            return Url::parse(link);
        }
        // Another scheme ("mailto:", "javascript:") before any slash.
        if let Some(colon) = link.find(':')
            && !link[..colon].contains(['/', '?', '#'])
        {
            return None;
        }
        let link = link.split('#').next().unwrap_or("");
        let mut url = self.clone();
        if let Some(rest) = link.strip_prefix("//") {
            return Url::parse(&format!("{}://{rest}", self.scheme));
        }
        if link.is_empty() {
            return Some(url);
        }
        if link.starts_with('?') {
            url.path = format!("{}{link}", self.path.split('?').next().unwrap_or("/"));
            return Some(url);
        }
        let path = if link.starts_with('/') {
            link.to_string()
        } else {
            // Relative to this page's folder.
            let current = self.path.split('?').next().unwrap_or("/");
            let folder = &current[..current.rfind('/').map_or(0, |i| i + 1)];
            format!("{folder}{link}")
        };
        url.path = normalize(&path);
        Some(url)
    }
}

impl core::fmt::Display for Url {
    fn fmt(&self, f: &mut core::fmt::Formatter) -> core::fmt::Result {
        write!(f, "{}://{}{}", self.scheme, self.authority, self.path)
    }
}

/// Removes "." and ".." segments from a path (keeping its query).
fn normalize(path: &str) -> String {
    let (path, query) = match path.split_once('?') {
        Some((path, query)) => (path, Some(query)),
        None => (path, None),
    };
    let mut segments: Vec<&str> = Vec::new();
    let parts: Vec<&str> = path.split('/').skip(1).collect();
    for (i, part) in parts.iter().enumerate() {
        let last = i + 1 == parts.len();
        match *part {
            "." => {
                if last {
                    segments.push("");
                }
            }
            ".." => {
                segments.pop();
                if last {
                    segments.push("");
                }
            }
            other => segments.push(other),
        }
    }
    let mut out = format!("/{}", segments.join("/"));
    if let Some(query) = query {
        out.push('?');
        out.push_str(query);
    }
    out
}

/// Encodes `text` for a query string ("a b&c" is "a+b%26c").
pub fn encode_query(text: &str) -> String {
    let mut out = String::new();
    for byte in text.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => out.push(byte as char),
            b' ' => out.push('+'),
            _ => out.push_str(&format!("%{byte:02X}")),
        }
    }
    out
}

/// Decodes %-escapes (and + as a space).
pub fn decode_query(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'+' => out.push(b' '),
            b'%' if i + 2 < bytes.len() => {
                match core::str::from_utf8(&bytes[i + 1..i + 3]).ok().and_then(|h| u8::from_str_radix(h, 16).ok()) {
                    Some(value) => {
                        out.push(value);
                        i += 2;
                    }
                    None => out.push(b'%'),
                }
            }
            other => out.push(other),
        }
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// The bytes a `data:` address holds (base64, or %-encoded), if it is one.
pub fn data(text: &str) -> Option<Vec<u8>> {
    let (meta, payload) = text.trim().strip_prefix("data:")?.split_once(',')?;
    if !meta.ends_with(";base64") {
        return Some(decode_query(payload).into_bytes());
    }
    let mut out = Vec::with_capacity(payload.len() * 3 / 4);
    let (mut buffer, mut bits) = (0u32, 0);
    for byte in payload.bytes() {
        let value = match byte {
            b'A'..=b'Z' => byte - b'A',
            b'a'..=b'z' => byte - b'a' + 26,
            b'0'..=b'9' => byte - b'0' + 52,
            b'+' | b'-' => 62,
            b'/' | b'_' => 63,
            b'=' => break,
            _ if byte.is_ascii_whitespace() || byte == b'%' => continue,
            _ => return None,
        };
        buffer = buffer << 6 | value as u32;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((buffer >> bits) as u8);
        }
    }
    Some(out)
}

/// What to fetch for what was typed in the address bar: an address as it
/// is (adding https:// if left off), or words to search for ("yt" or
/// "youtube" and then words search YouTube).
pub fn from_typed(text: &str) -> Url {
    let text = text.trim();
    if let Some(url) = Url::parse(text) {
        return url;
    }
    let lower = text.to_ascii_lowercase();
    for prefix in ["yt ", "youtube "] {
        if lower.starts_with(prefix) && !text[prefix.len()..].trim().is_empty() {
            return Url::parse(&crate::youtube::search(&text[prefix.len()..])).unwrap();
        }
    }
    let looks_like_address = !text.contains(' ') && text.contains('.') && !text.ends_with('.');
    if looks_like_address && let Some(url) = Url::parse(&format!("https://{text}")) {
        return url;
    }
    Url::parse(&format!("https://lite.duckduckgo.com/lite/?q={}", encode_query(text))).unwrap()
}

/// Search engines' results link through a redirect of their own; this goes
/// straight to the result.
pub fn unwrap_redirect(url: Url) -> Url {
    if url.host().ends_with("duckduckgo.com") && url.path.starts_with("/l/") {
        let query = url.path.split_once('?').map_or("", |(_, q)| q);
        for pair in query.split('&') {
            if let Some(target) = pair.strip_prefix("uddg=")
                && let Some(target) = Url::parse(&decode_query(target))
            {
                return target;
            }
        }
    }
    url
}

#[cfg(test)]
mod tests {
    use super::*;

    fn join(base: &str, link: &str) -> Option<String> {
        Url::parse(base).unwrap().join(link).map(|u| u.to_string())
    }

    #[test]
    fn parses() {
        let url = Url::parse("HTTPS://Example.com:8443/a/b?c=d#top").unwrap();
        assert_eq!((url.scheme.as_str(), url.authority.as_str(), url.path.as_str()), ("https", "example.com:8443", "/a/b?c=d"));
        assert_eq!(url.host(), "example.com");
        assert_eq!(Url::parse("https://example.com").unwrap().path, "/");
        assert_eq!(Url::parse("https://example.com?q=1").unwrap().path, "/?q=1");
        assert_eq!(Url::parse("ftp://example.com/"), None);
        assert_eq!(Url::parse("example.com"), None);
    }

    #[test]
    fn follows_links() {
        let base = "https://example.com/docs/guide/page.html?x=1";
        assert_eq!(join(base, "other.html").as_deref(), Some("https://example.com/docs/guide/other.html"));
        assert_eq!(join(base, "../index.html").as_deref(), Some("https://example.com/docs/index.html"));
        assert_eq!(join(base, "./").as_deref(), Some("https://example.com/docs/guide/"));
        assert_eq!(join(base, "/top").as_deref(), Some("https://example.com/top"));
        assert_eq!(join(base, "//cdn.example.org/x").as_deref(), Some("https://cdn.example.org/x"));
        assert_eq!(join(base, "?y=2").as_deref(), Some("https://example.com/docs/guide/page.html?y=2"));
        assert_eq!(join(base, "#section").as_deref(), Some("https://example.com/docs/guide/page.html?x=1"));
        assert_eq!(join(base, "http://elsewhere.net/a b").as_deref(), Some("http://elsewhere.net/a b"));
        assert_eq!(join(base, "mailto:someone@example.com"), None);
        assert_eq!(join(base, "javascript:void(0)"), None);
        assert_eq!(join("https://example.com", "a/../../b").as_deref(), Some("https://example.com/b"));
    }

    #[test]
    fn data_addresses() {
        assert_eq!(data("data:image/png;base64,iVBORw0KGgo=").unwrap(), [0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]);
        assert_eq!(data("data:text/plain,a%20b").unwrap(), b"a b");
        assert_eq!(data("https://example.com/"), None);
    }

    #[test]
    fn typed_addresses_and_searches() {
        assert_eq!(from_typed("example.com").to_string(), "https://example.com/");
        assert_eq!(from_typed("http://example.com/x").to_string(), "http://example.com/x");
        assert_eq!(from_typed("rust language").to_string(), "https://lite.duckduckgo.com/lite/?q=rust+language");
        assert_eq!(from_typed("what is 2+2?").to_string(), "https://lite.duckduckgo.com/lite/?q=what+is+2%2B2%3F");
        assert_eq!(from_typed("yt lofi music").to_string(), "https://www.youtube.com/results?search_query=lofi+music");
        assert_eq!(from_typed("YouTube  cats").to_string(), "https://www.youtube.com/results?search_query=cats");
        assert_eq!(from_typed("youtube").to_string(), "https://lite.duckduckgo.com/lite/?q=youtube");
        let wrapped = Url::parse("https://duckduckgo.com/l/?uddg=https%3A%2F%2Fwww.rust-lang.org%2F&rut=abc").unwrap();
        assert_eq!(unwrap_redirect(wrapped).to_string(), "https://www.rust-lang.org/");
    }
}
