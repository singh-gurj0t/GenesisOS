//! Content types (`video/webm; codecs="vp9, opus"`) and what Genesis can
//! play: `MediaSource.isTypeSupported` and `canPlayType` answer from here,
//! honestly, so a site picks formats Genesis decodes.
//!
//! The codec strings are the web's: WebM takes `vp9` or `vp09.PP.LL.DD...`,
//! `av01.P.LLT.DD...` and `opus`; MP4 takes `vp09...`, `av01...` and `opus`
//! (or `Opus`). VP9 is profile 0 at 8 bits (4:2:0); AV1 only once its
//! decoder is there ([`Support::av1`]).

use alloc::string::{String, ToString};
use alloc::vec::Vec;

/// The byte stream (container) a type names.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Container {
    WebM,
    Mp4,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Codec {
    Vp9,
    Av1,
    Opus,
    /// Known to the web but not decoded here (VP8, Vorbis, H.264, AAC...).
    Unsupported,
}

impl Codec {
    pub fn is_video(self) -> bool {
        matches!(self, Codec::Vp9 | Codec::Av1)
    }

    pub fn is_audio(self) -> bool {
        matches!(self, Codec::Opus)
    }
}

/// What the decoders behind the media element can do. The host fills this
/// in; the defaults are what Genesis has today.
#[derive(Clone, Debug)]
pub struct Support {
    pub vp9: bool,
    pub opus: bool,
    pub av1: bool,
    /// AV1 at 10 bits (YouTube's HDR and some 4K streams).
    pub av1_10bit: bool,
    /// Largest picture and frame rate offered: a site may ask about them
    /// (`width=3840; height=2160; framerate=60`) to pick a stream.
    pub max_width: u32,
    pub max_height: u32,
    pub max_framerate: u32,
}

impl Default for Support {
    fn default() -> Support {
        Support {
            vp9: true,
            opus: true,
            av1: false,
            av1_10bit: false,
            max_width: 3840,
            max_height: 2160,
            max_framerate: 60,
        }
    }
}

/// A parsed content type.
#[derive(Clone, Debug, PartialEq)]
pub struct ContentType {
    pub container: Container,
    /// `audio/...` (as opposed to `video/...`).
    pub audio_only: bool,
    /// The `codecs` parameter's entries, lower-cased and trimmed, in order.
    pub codecs: Vec<String>,
    pub width: Option<u32>,
    pub height: Option<u32>,
    pub framerate: Option<f64>,
}

/// Reads `type/subtype; param=value; ...` (values may be quoted). None if it
/// isn't a media type this crate knows the container of.
pub fn parse(content_type: &str) -> Option<ContentType> {
    let mut parts = split_params(content_type);
    let essence = parts.next()?.trim().to_ascii_lowercase();
    let (container, audio_only) = match essence.as_str() {
        "video/webm" => (Container::WebM, false),
        "audio/webm" => (Container::WebM, true),
        "video/mp4" => (Container::Mp4, false),
        "audio/mp4" => (Container::Mp4, true),
        _ => return None,
    };
    let mut t = ContentType { container, audio_only, codecs: Vec::new(), width: None, height: None, framerate: None };
    for param in parts {
        let Some((name, value)) = param.split_once('=') else { continue };
        let name = name.trim().to_ascii_lowercase();
        let mut value = value.trim();
        if value.len() >= 2 && value.starts_with('"') && value.ends_with('"') {
            value = &value[1..value.len() - 1];
        }
        match name.as_str() {
            "codecs" => {
                t.codecs = value.split(',').map(|c| c.trim().to_ascii_lowercase()).filter(|c| !c.is_empty()).collect();
            }
            "width" => t.width = value.parse().ok(),
            "height" => t.height = value.parse().ok(),
            "framerate" => t.framerate = parse_f64(value),
            _ => {}
        }
    }
    Some(t)
}

/// Splits on `;` outside double quotes.
fn split_params(s: &str) -> impl Iterator<Item = &str> {
    let mut rest = Some(s);
    core::iter::from_fn(move || {
        let s = rest?;
        let mut quoted = false;
        for (i, c) in s.char_indices() {
            match c {
                '"' => quoted = !quoted,
                ';' if !quoted => {
                    rest = Some(&s[i + 1..]);
                    return Some(&s[..i]);
                }
                _ => {}
            }
        }
        rest = None;
        Some(s)
    })
}

/// A frame rate (`29.97`, `60`); junk, negatives and infinities read as
/// not given.
fn parse_f64(s: &str) -> Option<f64> {
    s.trim().parse::<f64>().ok().filter(|v| v.is_finite() && *v >= 0.0)
}

/// Which codec a `codecs` entry names, in a container, and whether this
/// build can decode that exact variant.
pub fn codec(entry: &str, container: Container, support: &Support) -> (Codec, bool) {
    let e = entry.trim().to_ascii_lowercase();
    if e == "vp9" || e == "vp9.0" {
        // The short form is WebM's; MP4 needs the full vp09 string.
        return (Codec::Vp9, support.vp9 && container == Container::WebM);
    }
    if let Some(rest) = e.strip_prefix("vp09.") {
        return (Codec::Vp9, support.vp9 && vp09_ok(rest));
    }
    if let Some(rest) = e.strip_prefix("av01.") {
        return (Codec::Av1, support.av1 && av01_ok(rest, support));
    }
    if e == "av1" && container == Container::WebM {
        return (Codec::Av1, support.av1);
    }
    if e == "opus" {
        return (Codec::Opus, support.opus);
    }
    (Codec::Unsupported, false)
}

/// `vp09.PP.LL.DD[.CC[.cp[.tc[.mc[.FF]]]]]`: profile 0, a real level, 8
/// bits, 4:2:0 (chroma 00 or 01) if given.
fn vp09_ok(rest: &str) -> bool {
    let f: Vec<&str> = rest.split('.').collect();
    if f.len() < 3 || f.len() > 8 || f.iter().any(|x| x.len() != 2 || !x.bytes().all(|b| b.is_ascii_digit())) {
        return false;
    }
    let n = |i: usize| f.get(i).map(|x| x.parse::<u32>().unwrap_or(99));
    const LEVELS: [u32; 14] = [10, 11, 20, 21, 30, 31, 40, 41, 50, 51, 52, 60, 61, 62];
    n(0) == Some(0)
        && LEVELS.contains(&n(1).unwrap())
        && n(2) == Some(8)
        && n(3).is_none_or(|c| c <= 1)
        && n(7).is_none_or(|r| r <= 1)
}

/// `av01.P.LLT.DD[.M.CCC.cp.tc.mc.F]`: Main profile, 8 bits (10 if the
/// decoder has it), not monochrome, 4:2:0.
fn av01_ok(rest: &str, support: &Support) -> bool {
    let f: Vec<&str> = rest.split('.').collect();
    if f.len() < 3 {
        return false;
    }
    let profile_ok = f[0] == "0";
    let level = f[1];
    let level_ok = level.len() == 3
        && level[..2].bytes().all(|b| b.is_ascii_digit())
        && matches!(&level[2..], "m" | "h");
    let depth_ok = f[2] == "08" || (f[2] == "10" && support.av1_10bit);
    let mono_ok = f.get(3).is_none_or(|m| *m == "0");
    let chroma_ok = f.get(4).is_none_or(|c| *c == "110" || *c == "111");
    profile_ok && level_ok && depth_ok && mono_ok && chroma_ok
}

/// `MediaSource.isTypeSupported(type)`: true only if Genesis can parse the
/// byte stream and decode every codec named (and the picture size and frame
/// rate, if asked about). With no `codecs`, it answers for the container.
pub fn is_type_supported(content_type: &str, support: &Support) -> bool {
    let Some(t) = parse(content_type) else { return false };
    if t.width.is_some_and(|w| w > support.max_width)
        || t.height.is_some_and(|h| h > support.max_height)
        || t.framerate.is_some_and(|f| f > support.max_framerate as f64)
    {
        return false;
    }
    t.codecs.iter().all(|c| {
        let (codec, ok) = codec(c, t.container, support);
        ok && !(t.audio_only && codec.is_video())
    })
}

/// `canPlayType(type)` for a whole file played from a URL: "probably" when
/// every codec named is decodable, "maybe" for a container without codecs,
/// "" otherwise.
pub fn can_play_type(content_type: &str, support: &Support) -> &'static str {
    let Some(t) = parse(content_type) else { return "" };
    if t.codecs.is_empty() {
        return "maybe";
    }
    if is_type_supported(content_type, support) { "probably" } else { "" }
}

/// The codecs a SourceBuffer's type allows, for checking initialization
/// segments against: None means any decodable codec.
pub fn allowed(t: &ContentType, support: &Support) -> Option<Vec<Codec>> {
    if t.codecs.is_empty() {
        return None;
    }
    Some(t.codecs.iter().map(|c| codec(c, t.container, support).0).collect())
}

/// A short description for errors and the console.
pub fn describe(t: &ContentType) -> String {
    let mut s = match (t.container, t.audio_only) {
        (Container::WebM, false) => "video/webm",
        (Container::WebM, true) => "audio/webm",
        (Container::Mp4, false) => "video/mp4",
        (Container::Mp4, true) => "audio/mp4",
    }
    .to_string();
    if !t.codecs.is_empty() {
        s.push_str("; codecs=\"");
        s.push_str(&t.codecs.join(","));
        s.push('"');
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn types() {
        let s = Support::default();
        assert!(is_type_supported("video/webm; codecs=\"vp9\"", &s));
        assert!(is_type_supported("video/webm; codecs=\"vp09.00.51.08.01.01.01.01.00\"", &s));
        assert!(is_type_supported("audio/webm; codecs=\"opus\"", &s));
        assert!(is_type_supported("video/webm;codecs=\"vp9,opus\"", &s));
        assert!(is_type_supported("audio/mp4; codecs=\"Opus\"", &s));
        assert!(is_type_supported("video/mp4; codecs=\"vp09.00.10.08\"", &s));
        assert!(is_type_supported("video/webm", &s));
        assert!(!is_type_supported("video/mp4; codecs=\"vp9\"", &s));
        assert!(!is_type_supported("video/webm; codecs=\"vp8\"", &s));
        assert!(!is_type_supported("audio/webm; codecs=\"vp9\"", &s));
        assert!(!is_type_supported("video/mp4; codecs=\"avc1.4d401f\"", &s));
        assert!(!is_type_supported("audio/mp4; codecs=\"mp4a.40.2\"", &s));
        assert!(!is_type_supported("video/webm; codecs=\"vp09.02.51.10.01.09.16.09.00\"", &s));
        assert!(!is_type_supported("video/mp4; codecs=\"av01.0.05M.08\"", &s));
        assert!(!is_type_supported("video/x-matroska", &s));
        assert!(!is_type_supported("", &s));
        assert!(is_type_supported("video/webm; codecs=\"vp9\"; width=3840; height=2160; framerate=60", &s));
        assert!(!is_type_supported("video/webm; codecs=\"vp9\"; width=7680; height=4320", &s));
        let av1 = Support { av1: true, ..Support::default() };
        assert!(is_type_supported("video/mp4; codecs=\"av01.0.05M.08\"", &av1));
        assert!(!is_type_supported("video/mp4; codecs=\"av01.0.05M.10\"", &av1));
        assert!(!is_type_supported("video/mp4; codecs=\"av01.1.05M.08\"", &av1));
        assert_eq!(can_play_type("video/webm", &s), "maybe");
        assert_eq!(can_play_type("video/webm; codecs=\"vp9, opus\"", &s), "probably");
        assert_eq!(can_play_type("video/ogg", &s), "");
    }
}
