//! What a `data:` URL holds (base64 or percent-encoded), for pictures
//! embedded in SVG files.

use alloc::vec::Vec;

fn base64_value(c: u8) -> Option<u32> {
    Some(match c {
        b'A'..=b'Z' => c - b'A',
        b'a'..=b'z' => c - b'a' + 26,
        b'0'..=b'9' => c - b'0' + 52,
        b'+' | b'-' => 62,
        b'/' | b'_' => 63,
        _ => return None,
    } as u32)
}

fn base64(text: &[u8]) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(text.len() * 3 / 4);
    let (mut bits, mut count) = (0u32, 0);
    for &c in text {
        if c.is_ascii_whitespace() {
            continue;
        }
        if c == b'=' {
            break;
        }
        bits = bits << 6 | base64_value(c)?;
        count += 6;
        if count >= 8 {
            count -= 8;
            out.push((bits >> count) as u8);
        }
    }
    Some(out)
}

fn percent_decode(text: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(text.len());
    let mut i = 0;
    while i < text.len() {
        let hex = |c: u8| (c as char).to_digit(16);
        if text[i] == b'%' && i + 2 < text.len() {
            if let (Some(h), Some(l)) = (hex(text[i + 1]), hex(text[i + 2])) {
                out.push((h * 16 + l) as u8);
                i += 3;
                continue;
            }
        }
        out.push(text[i]);
        i += 1;
    }
    out
}

/// The bytes in a `data:` URL; `None` for other URLs.
pub fn data(url: &str) -> Option<Vec<u8>> {
    let url = url.trim();
    if url.len() < 5 || !url[..5].eq_ignore_ascii_case("data:") {
        return None;
    }
    let rest = &url[5..];
    let comma = rest.find(',')?;
    let (meta, payload) = (&rest[..comma], &rest[comma + 1..]);
    if meta.to_ascii_lowercase().trim_end().ends_with(";base64") {
        // Base64 may itself be percent-encoded.
        base64(&percent_decode(payload.as_bytes()))
    } else {
        Some(percent_decode(payload.as_bytes()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_data_urls() {
        assert_eq!(data("data:image/png;base64,iVBORw0KGgo=").unwrap(), [0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]);
        assert_eq!(data("data:;base64,aGVs\n bG8=").unwrap(), b"hello");
        assert_eq!(data("DATA:image/svg+xml,%3Csvg%2F%3E").unwrap(), b"<svg/>");
        assert_eq!(data("data:text/plain,50%").unwrap(), b"50%");
        assert!(data("http://example.com/a.png").is_none());
        assert!(data("data:image/png;base64,!!").is_none());
    }
}
