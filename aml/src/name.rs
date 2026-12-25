//! ACPI names and the paths Genesis keeps them under.
//!
//! A path is written out from the root with every segment four characters
//! long, as the tables have them: `\_SB_.PC00.LPCB.EC0_`. The root is `\`.

use alloc::string::String;
use alloc::vec::Vec;

/// The root of the namespace.
pub const ROOT: &str = "\\";

/// A name as AML writes it: from the root, or some levels up from where it's
/// used, then its segments.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Name {
    pub root: bool,
    pub up: usize,
    pub segs: Vec<[u8; 4]>,
}

impl Name {
    /// A lone segment with nothing in front: looked for in the scope it's
    /// used in, then each scope above it.
    pub fn searched(&self) -> bool {
        !self.root && self.up == 0 && self.segs.len() == 1
    }
}

/// The path of `seg` inside `scope`.
pub fn child(scope: &str, seg: &[u8; 4]) -> String {
    let mut path = String::from(scope);
    if scope != ROOT {
        path.push('.');
    }
    path.push_str(core::str::from_utf8(seg).unwrap_or("????"));
    path
}

/// The scope `path` is in (none for the root).
pub fn parent(path: &str) -> Option<&str> {
    if path == ROOT {
        return None;
    }
    match path.rfind('.') {
        Some(at) => Some(&path[..at]),
        None => Some(ROOT),
    }
}

/// Where `name` points from `scope`, without looking up the tree.
pub fn resolve(scope: &str, name: &Name) -> Option<String> {
    let mut path = String::from(if name.root { ROOT } else { scope });
    for _ in 0..name.up {
        path = String::from(parent(&path)?);
    }
    for seg in &name.segs {
        path = child(&path, seg);
    }
    Some(path)
}

/// A path as people write it (`\_SB.PCI0.BAT0`, with or without the
/// backslash) made into ours: each segment padded with `_` to four.
pub fn normalize(text: &str) -> String {
    let text = text.trim_start_matches('\\');
    let mut path = String::from(ROOT);
    for part in text.split('.').filter(|p| !p.is_empty()) {
        let mut seg = [b'_'; 4];
        for (i, byte) in part.bytes().take(4).enumerate() {
            seg[i] = byte.to_ascii_uppercase();
        }
        path = child(&path, &seg);
    }
    path
}

/// The last segment of a path (`BAT0` of `\_SB_.BAT0`).
pub fn last(path: &str) -> &str {
    path.rsplit(['.', '\\']).next().unwrap_or(path)
}

/// Whether a byte can start a name in AML.
pub fn starts_name(byte: u8) -> bool {
    matches!(byte, b'\\' | b'^' | b'_' | b'A'..=b'Z' | 0x2E | 0x2F)
}

/// An EISA ID as tables store it (`EisaId ("PNP0C0A")` is 0x0A0CD041) made
/// into its seven characters.
pub fn eisa_id(value: u64) -> String {
    let v = (value as u32).swap_bytes();
    let letter = |shift: u32| (((v >> shift) & 0x1F) as u8 + 0x40) as char;
    let mut id = String::new();
    id.push(letter(26));
    id.push(letter(21));
    id.push(letter(16));
    for shift in [12, 8, 4, 0] {
        id.push(char::from_digit((v >> shift) & 0xF, 16).unwrap_or('0').to_ascii_uppercase());
    }
    id
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paths() {
        assert_eq!(normalize("\\_SB.PCI0.BAT0"), "\\_SB_.PCI0.BAT0");
        assert_eq!(normalize("_SB_.EC0"), "\\_SB_.EC0_");
        assert_eq!(normalize("\\"), "\\");
        assert_eq!(parent("\\_SB_.PCI0"), Some("\\_SB_"));
        assert_eq!(parent("\\_SB_"), Some("\\"));
        assert_eq!(parent("\\"), None);
        assert_eq!(last("\\_SB_.PCI0.BAT0"), "BAT0");
        assert_eq!(last("\\_SB_"), "_SB_");
        let name = Name { root: false, up: 1, segs: alloc::vec![*b"EC0_", *b"ECOK"] };
        assert_eq!(resolve("\\_SB_.PC00.LPCB.BAT0", &name).as_deref(), Some("\\_SB_.PC00.LPCB.EC0_.ECOK"));
    }

    #[test]
    fn eisa_ids() {
        assert_eq!(eisa_id(0x0A0CD041), "PNP0C0A");
        assert_eq!(eisa_id(0x090CD041), "PNP0C09");
    }
}
