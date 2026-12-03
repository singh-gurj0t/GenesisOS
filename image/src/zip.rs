//! Zip archives (PKWARE's APPNOTE): what's in one, from its central
//! directory, and each file's contents, stored or DEFLATE-compressed
//! (DEFLATE is [`crate::inflate`]'s), checked against its CRC-32. Not read:
//! encrypted entries, ZIP64 (archives over 4 GiB), and other compression
//! methods (bzip2, LZMA...).

use alloc::string::String;
use alloc::vec::Vec;

use crate::Result;

/// A file or folder in an archive.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    /// Its path in the archive, `/` between folders (as stored: check it
    /// with [`safe_path`] before using it).
    pub name: String,
    pub is_dir: bool,
    pub size: u64,
    pub compressed: u64,
    method: u16,
    flags: u16,
    crc: u32,
    /// Where its local header is.
    offset: u64,
}

const END_OF_DIRECTORY: u32 = 0x0605_4B50;
const DIRECTORY_ENTRY: u32 = 0x0201_4B50;
const LOCAL_HEADER: u32 = 0x0403_4B50;
const STORED: u16 = 0;
const DEFLATED: u16 = 8;
const ENCRYPTED: u16 = 1 << 0;
/// (Set by the tests' archives; names are read as UTF-8 either way.)
#[cfg_attr(not(test), allow(dead_code))]
const UTF8_NAME: u16 = 1 << 11;

fn u16_at(data: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_le_bytes(data.get(at..at + 2)?.try_into().ok()?))
}

fn u32_at(data: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes(data.get(at..at + 4)?.try_into().ok()?))
}

/// Whether `data` looks like a zip archive.
pub fn is_zip(data: &[u8]) -> bool {
    u32_at(data, 0) == Some(LOCAL_HEADER) || u32_at(data, 0) == Some(END_OF_DIRECTORY)
}

/// What's in an archive, from its central directory (at most `most`
/// entries).
pub fn entries(data: &[u8], most: usize) -> Result<Vec<Entry>> {
    const DAMAGED: &str = "the archive is damaged";
    // The end-of-directory record: the last 22 bytes, or before a comment
    // of up to 64 KiB.
    let from = data.len().saturating_sub(22 + 0xFFFF);
    let end = (from..=data.len().saturating_sub(22)).rev().find(|&at| u32_at(data, at) == Some(END_OF_DIRECTORY)).ok_or("it isn't a zip archive")?;
    let count = u16_at(data, end + 10).ok_or(DAMAGED)? as usize;
    let mut at = u32_at(data, end + 16).ok_or(DAMAGED)? as usize;
    if count == 0xFFFF || at == 0xFFFF_FFFF {
        return Err("archives over 4 GiB (ZIP64) aren't supported");
    }
    if count > most {
        return Err("the archive holds too many files");
    }
    let mut list = Vec::with_capacity(count);
    for _ in 0..count {
        if u32_at(data, at) != Some(DIRECTORY_ENTRY) {
            return Err(DAMAGED);
        }
        let flags = u16_at(data, at + 8).ok_or(DAMAGED)?;
        let method = u16_at(data, at + 10).ok_or(DAMAGED)?;
        let crc = u32_at(data, at + 16).ok_or(DAMAGED)?;
        let compressed = u32_at(data, at + 20).ok_or(DAMAGED)? as u64;
        let size = u32_at(data, at + 24).ok_or(DAMAGED)? as u64;
        let name_len = u16_at(data, at + 28).ok_or(DAMAGED)? as usize;
        let extra_len = u16_at(data, at + 30).ok_or(DAMAGED)? as usize;
        let comment_len = u16_at(data, at + 32).ok_or(DAMAGED)? as usize;
        let offset = u32_at(data, at + 42).ok_or(DAMAGED)? as u64;
        let raw = data.get(at + 46..at + 46 + name_len).ok_or(DAMAGED)?;
        // UTF-8 (flagged, and in practice often when not); else IBM code
        // page 437, whose ASCII half is all that's kept.
        let name: String = match core::str::from_utf8(raw) {
            Ok(text) => String::from(text),
            Err(_) => raw.iter().map(|&b| if b.is_ascii() { b as char } else { '_' }).collect(),
        };
        // Windows' own zipping (Compress-Archive) writes `\` between
        // folders: read as `/`, as other tools do.
        let name = name.replace('\\', "/");
        let is_dir = name.ends_with('/');
        list.push(Entry { name, is_dir, size, compressed, method, flags, crc, offset });
        at += 46 + name_len + extra_len + comment_len;
    }
    Ok(list)
}

/// An entry's path as folders and a name, if it's safe to make inside a
/// folder: no `..`, no absolute paths or drive letters, no backslashes,
/// nothing empty but a trailing `/`, and names a file can have.
pub fn safe_path(name: &str) -> Option<Vec<&str>> {
    if name.starts_with('/') || name.contains('\\') || name.contains(':') {
        return None;
    }
    let parts: Vec<&str> = name.trim_end_matches('/').split('/').collect();
    let fine = |part: &&str| !part.is_empty() && *part != "." && *part != ".." && !part.chars().any(|c| c.is_control() || "*?\"<>|".contains(c));
    (!parts.is_empty() && parts.iter().all(fine)).then_some(parts)
}

/// An entry's contents (at most `limit` bytes), checked against its
/// CRC-32.
pub fn extract(data: &[u8], entry: &Entry, limit: usize) -> Result<Vec<u8>> {
    const DAMAGED: &str = "the archive is damaged";
    if entry.flags & ENCRYPTED != 0 {
        return Err("encrypted archives aren't supported");
    }
    if entry.size > limit as u64 {
        return Err("a file in the archive is too big");
    }
    let at = entry.offset as usize;
    if u32_at(data, at) != Some(LOCAL_HEADER) {
        return Err(DAMAGED);
    }
    let name_len = u16_at(data, at + 26).ok_or(DAMAGED)? as usize;
    let extra_len = u16_at(data, at + 28).ok_or(DAMAGED)? as usize;
    let start = at + 30 + name_len + extra_len;
    let body = data.get(start..start + entry.compressed as usize).ok_or(DAMAGED)?;
    let contents = match entry.method {
        STORED => body.to_vec(),
        DEFLATED => crate::inflate::inflate(body, entry.size as usize)?,
        _ => return Err("a file in the archive is compressed in a way Genesis doesn't know"),
    };
    if contents.len() as u64 != entry.size || crc32(&contents) != entry.crc {
        return Err(DAMAGED);
    }
    Ok(contents)
}

/// CRC-32 (the zip and PNG checksum).
pub fn crc32(data: &[u8]) -> u32 {
    crate::png::crc32(&[data])
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::vec;

    /// A zip of `files` (name, contents, deflate them?), as zip tools make
    /// one.
    pub(crate) fn make(files: &[(&str, &[u8], bool)]) -> Vec<u8> {
        let mut out = Vec::new();
        let mut directory = Vec::new();
        for (name, contents, compress) in files {
            let body = if *compress { crate::deflate::deflate(contents) } else { contents.to_vec() };
            let method: u16 = if *compress { DEFLATED } else { STORED };
            let offset = out.len() as u32;
            let crc = crc32(contents);
            let mut common = Vec::new();
            common.extend_from_slice(&20u16.to_le_bytes());
            common.extend_from_slice(&UTF8_NAME.to_le_bytes());
            common.extend_from_slice(&method.to_le_bytes());
            common.extend_from_slice(&[0; 4]);
            common.extend_from_slice(&crc.to_le_bytes());
            common.extend_from_slice(&(body.len() as u32).to_le_bytes());
            common.extend_from_slice(&(contents.len() as u32).to_le_bytes());
            common.extend_from_slice(&(name.len() as u16).to_le_bytes());
            common.extend_from_slice(&0u16.to_le_bytes());
            out.extend_from_slice(&LOCAL_HEADER.to_le_bytes());
            out.extend_from_slice(&common);
            out.extend_from_slice(name.as_bytes());
            out.extend_from_slice(&body);
            directory.extend_from_slice(&DIRECTORY_ENTRY.to_le_bytes());
            directory.extend_from_slice(&20u16.to_le_bytes());
            directory.extend_from_slice(&common);
            directory.extend_from_slice(&[0; 10]); // comment length, disk, attributes
            directory.extend_from_slice(&offset.to_le_bytes());
            directory.extend_from_slice(name.as_bytes());
        }
        let directory_at = out.len() as u32;
        out.extend_from_slice(&directory);
        out.extend_from_slice(&END_OF_DIRECTORY.to_le_bytes());
        out.extend_from_slice(&[0; 4]);
        out.extend_from_slice(&(files.len() as u16).to_le_bytes());
        out.extend_from_slice(&(files.len() as u16).to_le_bytes());
        out.extend_from_slice(&(directory.len() as u32).to_le_bytes());
        out.extend_from_slice(&directory_at.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out
    }

    #[test]
    fn reads_and_checks() {
        let text = b"hello hello hello hello, zip".repeat(20);
        let zip = make(&[("docs/", b"", false), ("docs/a.txt", &text, true), ("b.bin", &[1, 2, 3], false)]);
        assert!(is_zip(&zip));
        let list = entries(&zip, 100).unwrap();
        assert_eq!(list.iter().map(|e| (e.name.as_str(), e.is_dir, e.size)).collect::<Vec<_>>(), vec![("docs/", true, 0), ("docs/a.txt", false, text.len() as u64), ("b.bin", false, 3)]);
        assert!(list[1].compressed < list[1].size);
        assert_eq!(extract(&zip, &list[1], 1 << 20).unwrap(), text);
        assert_eq!(extract(&zip, &list[2], 1 << 20).unwrap(), [1, 2, 3]);
        // Too big for the limit; too many entries; damaged contents.
        assert!(extract(&zip, &list[1], 10).is_err());
        assert!(entries(&zip, 2).is_err());
        let mut bad = zip.clone();
        let at = bad.windows(3).position(|w| w == [1, 2, 3]).unwrap();
        bad[at] = 9;
        assert_eq!(extract(&bad, &list[2], 1 << 20), Err("the archive is damaged"));
        assert!(entries(b"not a zip at all, not even close to one", 10).is_err());
        // Backslashes between folders (as Windows writes them) read as `/`,
        // and `..` stays refused either way.
        let windows = make(&[("sub\\a.txt", b"x", false), ("..\\evil.txt", b"y", false)]);
        let list = entries(&windows, 10).unwrap();
        assert_eq!((list[0].name.as_str(), safe_path(&list[0].name).is_some()), ("sub/a.txt", true));
        assert_eq!(safe_path(&list[1].name), None);
    }

    #[test]
    fn unsafe_paths_refused() {
        assert_eq!(safe_path("docs/a.txt"), Some(vec!["docs", "a.txt"]));
        assert_eq!(safe_path("docs/"), Some(vec!["docs"]));
        for bad in ["../evil.txt", "a/../../b", "/etc/passwd", "C:/x", "a\\b", "a//b", "./a", "", "a/b?c"] {
            assert_eq!(safe_path(bad), None, "{bad}");
        }
    }
}
