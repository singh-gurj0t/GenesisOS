//! Where a Linux program's files are. It sees Genesis's drives where
//! Genesis has them ("/data", "/boot"); every other top folder ("/bin",
//! "/lib", "/usr", "/etc", "/tmp" ...) is in the Linux folder on the data
//! drive, /data/linux. A Linux system's files (Alpine's, Debian's)
//! unpacked there are where its programs look for their libraries and
//! settings. Symbolic links, kept as marked files (see `fs::make_link`),
//! are followed on the way. A name may have characters FAT's can't (Wine's
//! drives are links named "c:" and "z:"): they're kept as stand-ins from
//! Unicode's private use area, U+F000 and the character, as Windows' own
//! Linux keeps them on NTFS, and given back as they were.

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use super::{ELOOP, ENOENT, ENOTDIR, Errno, is_special};
use crate::fs;

/// The Linux folder: what a Linux program sees at the top, besides
/// Genesis's drives.
pub const LINUX_FOLDER: &str = "/data/linux";
/// How many links one path may go through (Linux's limit).
const MAX_LINKS: usize = 40;
/// Where programs are kept, in the order a shell looks.
const PROGRAM_FOLDERS: [&str; 6] = ["/usr/local/sbin", "/usr/local/bin", "/usr/sbin", "/usr/bin", "/sbin", "/bin"];

/// Whether a Linux name's character can't be in a FAT name.
fn forbidden(c: char) -> bool {
    matches!(c, '"' | '*' | ':' | '<' | '>' | '?' | '\\' | '|') || ('\u{1}'..='\u{1f}').contains(&c)
}

/// The stand-ins' first: U+F000 and the character.
const STAND_IN: u32 = 0xF000;

/// `path` with the characters FAT can't keep as their stand-ins.
fn escape(path: String) -> String {
    if !path.contains(forbidden) {
        return path;
    }
    path.chars().map(|c| if forbidden(c) { char::from_u32(STAND_IN + c as u32).unwrap_or(c) } else { c }).collect()
}

/// A name (or path) from Genesis's drives as the Linux program named it:
/// the stand-ins back as what they stand for.
pub fn unescape(name: &str) -> String {
    if name.is_ascii() {
        return String::from(name);
    }
    name.chars()
        .map(|c| match (c as u32).checked_sub(STAND_IN).and_then(char::from_u32) {
            Some(original) if forbidden(original) => original,
            _ => c,
        })
        .collect()
}

/// Where `path` (a Linux program's, absolute and tidied, as `fs::absolute`
/// gives) is on Genesis's drives.
pub fn place(path: &str) -> String {
    let top = path.trim_start_matches('/').split('/').next().unwrap_or("");
    if top.is_empty() || is_special(path) || fs::is_drive(top) {
        escape(String::from(path))
    } else {
        escape([LINUX_FOLDER, path].concat())
    }
}

/// How a place on Genesis's drives looks to a Linux program: what's in the
/// Linux folder is at the top.
pub fn seen(place: &str) -> String {
    let place = unescape(place);
    let prefix = LINUX_FOLDER.as_bytes();
    let bytes = place.as_bytes();
    if bytes.len() >= prefix.len() && bytes[..prefix.len()].eq_ignore_ascii_case(prefix) {
        match &place[prefix.len()..] {
            "" => return String::from("/"),
            rest if rest.starts_with('/') => return String::from(rest),
            _ => {}
        }
    }
    place
}

/// Follows the links on the way to what `path` (a Linux program's, absolute
/// and tidied) names: where that is on Genesis's drives, or, if only its
/// last part isn't there, where it would go. `follow_last`: whether a link
/// at the end is followed too (not for `lstat`, `readlink`, `unlink` ...).
pub fn resolve(path: &str, follow_last: bool) -> Result<String, Errno> {
    look(path, follow_last).map(|(place, _)| place)
}

/// The same, and what's there, if there's something (for what's on no
/// drive, nothing is said).
pub fn look(path: &str, follow_last: bool) -> Result<(String, Option<fs::Listed>), Errno> {
    let mut path = String::from(path);
    for _ in 0..=MAX_LINKS {
        if is_special(&path) {
            return Ok((path, None));
        }
        let place = place(&path);
        if let Ok(entry) = fs::stat(&place) {
            // (Nothing on the way is a link, or it wouldn't have been
            // found: a link is a file.)
            match follow_last.then(|| fs::link_target(&place, &entry)).flatten() {
                Some(target) => path = fs::absolute(&parent(&path), &target),
                None => return Ok((place, Some(entry))),
            }
            continue;
        }
        match link_on_the_way(&path)? {
            Some(through) => path = through,
            None => return Ok((place, None)),
        }
    }
    Err(ELOOP)
}

/// The folder `path` is in.
fn parent(path: &str) -> String {
    fs::absolute(path, "..")
}

/// Looks along `path`, which isn't there as it is, for a link on the way:
/// the path through it, if there's one. Fails if a folder on the way isn't
/// there.
fn link_on_the_way(path: &str) -> Result<Option<String>, Errno> {
    let parts: Vec<&str> = path.split('/').filter(|part| !part.is_empty()).collect();
    let mut so_far = String::new();
    for (i, part) in parts.iter().enumerate().take(parts.len().saturating_sub(1)) {
        so_far.push('/');
        so_far.push_str(part);
        let place = place(&so_far);
        let entry = fs::stat(&place).map_err(|_| ENOENT)?;
        if entry.is_dir {
            continue;
        }
        let target = fs::link_target(&place, &entry).ok_or(ENOTDIR)?;
        let through = fs::absolute(&parent(&so_far), &target);
        return Ok(Some(fs::absolute(&through, &parts[i + 1..].join("/"))));
    }
    Ok(None)
}

/// A program file the Genesis shell was given the path of ("/bin/ls",
/// "/data/linux/bin/ls"): where it is, links followed.
pub fn program_at(path: &str) -> Option<String> {
    let place = resolve(path, true).ok()?;
    let entry = fs::stat(&place).ok()?;
    (!entry.is_dir && !fs::is_private(&place)).then_some(place)
}

/// A Linux program the Genesis shell was given the name of ("apk"), from
/// the Linux folder's folders for programs.
pub fn find_program(name: &str) -> Option<String> {
    if name.is_empty() || name.contains('/') || !fs::is_dir(LINUX_FOLDER) {
        return None;
    }
    PROGRAM_FOLDERS.iter().find_map(|folder| program_at(&format!("{folder}/{name}")))
}
