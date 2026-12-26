//! Extended attributes: names and values a program keeps with a file or
//! folder, besides what's in it (`setxattr`, `getxattr`, `listxattr`,
//! `removexattr`, and the forms of each that don't follow a link or take an
//! open file). Wine keeps a Windows symbolic link's target so, and a file's
//! hidden and system marks.
//!
//! FAT has nowhere for them, so they're in a file beside the file, its
//! companion (see `fs::Kept`), which moves with it and goes with it and
//! isn't listed: a line saying what it is, then each attribute as its
//! name's length (two bytes), its value's (four), its name and its value.
//! Only programs' own ("user.") are kept, as on a Linux filesystem that has
//! no others.

use alloc::string::String;
use alloc::vec::Vec;

use super::{E2BIG, EEXIST, EINVAL, ENODATA, ENOENT, ENOSPC, EOPNOTSUPP, EPERM, ERANGE, Errno, errno, is_special, link_at, path_at, proc_node, read_cstr_up_to, special_exists};
use super::{AT_FDCWD, EFAULT, ENAMETOOLONG};
use crate::process::Process;
use crate::syscall::check_user_memory;
use crate::{files, fs, usercopy};

/// What a companion's file starts with.
const START: &[u8] = b"Genesis file attributes 1\n";
/// The longest name and value (Linux's XATTR_NAME_MAX, XATTR_SIZE_MAX).
const MAX_NAME: u64 = 255;
const MAX_VALUE: u64 = 65536;
/// The most one file's may take in all.
const MAX_ALL: usize = 256 << 10;
/// setxattr's flags: only if it isn't there, only if it is.
const XATTR_CREATE: u64 = 1;
const XATTR_REPLACE: u64 = 2;

type Attributes = Vec<(String, Vec<u8>)>;

/// The file or folder a call is about: by its path, or an open one by its
/// claim's number (see `fs::claimed_path`), wherever it's been moved.
enum Target {
    Path(String),
    Open(u64),
}

impl Target {
    fn place(&self) -> Option<String> {
        match self {
            Target::Path(path) => Some(path.clone()),
            Target::Open(claim) => fs::claimed_path(*claim),
        }
    }

    /// What's kept with it: it isn't moved or deleted meanwhile. None if
    /// nothing can be (a drive's top folder, or a very long name).
    fn kept(&self) -> Result<Option<fs::Kept>, Errno> {
        fs::kept_with(|| self.place()).map_err(errno)
    }
}

/// Answers call `number` (188, `setxattr`, to 199, `fremovexattr`): four
/// kinds, each for a path, for a path whose last link isn't followed, and
/// for an open file.
pub fn call(process: &Process, number: u64, target: u64, a2: u64, a3: u64, a4: u64, a5: u64) -> Result<u64, Errno> {
    // (Held to the end, so an open file stays open.)
    let opened;
    let target = match (number - 188) % 3 {
        0 => Target::Path(path_at(process, AT_FDCWD, target)?),
        1 => Target::Path(link_at(process, AT_FDCWD, target)?),
        _ => {
            opened = super::file(process, target)?;
            // (None: a pipe, a socket, shared memory ...)
            Target::Open(opened.lock().claim().ok_or(EOPNOTSUPP)?)
        }
    };
    let place = target.place().ok_or(ENOENT)?;
    if is_special(&place) {
        let there = special_exists(&place) || proc_node(process, &place, true).is_some();
        return Err(if there { EOPNOTSUPP } else { ENOENT });
    }
    let entry = fs::stat(&place).map_err(errno)?;
    // Links and sockets' files have none of a program's.
    let has_none = entry.marked && (fs::link_target(&place, &entry).is_some() || fs::socket_id(&place, &entry).is_some());
    match (number - 188) / 3 {
        0 => {
            let name = name(a2)?;
            if a5 & !(XATTR_CREATE | XATTR_REPLACE) != 0 {
                return Err(EINVAL);
            }
            if a4 > MAX_VALUE {
                return Err(E2BIG);
            }
            let mut value = Vec::new();
            value.resize(a4 as usize, 0);
            usercopy::read(a3, &mut value).map_err(|_| EFAULT)?;
            if has_none {
                return Err(EPERM);
            }
            set(&target, name, value, a5)?;
            fs::watch::attributes_set(&place);
            Ok(0)
        }
        1 => {
            let name = name(a2)?;
            if has_none {
                return Err(ENODATA);
            }
            let all = all(&target)?;
            let (_, value) = all.iter().find(|(n, _)| *n == name).ok_or(ENODATA)?;
            give(value, a3, a4)
        }
        2 => {
            let mut names = Vec::new();
            if !has_none {
                for (name, _) in all(&target)? {
                    names.extend_from_slice(name.as_bytes());
                    names.push(0);
                }
            }
            give(&names, a2, a3)
        }
        _ => {
            let name = name(a2)?;
            if has_none {
                return Err(EPERM);
            }
            remove(&target, &name)?;
            fs::watch::attributes_set(&place);
            Ok(0)
        }
    }
}

/// The attribute's name at `address`.
fn name(address: u64) -> Result<String, Errno> {
    let name = read_cstr_up_to(address, MAX_NAME + 1).map_err(|why| if why == ENAMETOOLONG { ERANGE } else { why })?;
    if name.is_empty() || name.len() as u64 > MAX_NAME {
        return Err(ERANGE);
    }
    match name.strip_prefix("user.") {
        Some("") => Err(EINVAL),
        Some(_) => Ok(name),
        None => Err(EOPNOTSUPP),
    }
}

/// Gives the program `bytes`, in the `size` bytes it has at `address`: how
/// many (asked with none, only that).
fn give(bytes: &[u8], address: u64, size: u64) -> Result<u64, Errno> {
    if size != 0 {
        if (size as usize) < bytes.len() {
            return Err(ERANGE);
        }
        check_user_memory(address, bytes.len() as u64, true).map_err(errno)?;
        usercopy::write(address, bytes).map_err(|_| EFAULT)?;
    }
    Ok(bytes.len() as u64)
}

/// The attributes of the file.
fn all(target: &Target) -> Result<Attributes, Errno> {
    target.kept()?.map_or(Ok(Vec::new()), |kept| read(&kept))
}

fn read(kept: &fs::Kept) -> Result<Attributes, Errno> {
    let Some(contents) = kept.read().map_err(errno)? else { return Ok(Vec::new()) };
    // (Something else by that name, or cut short: what can be read of it.)
    let mut rest = contents.strip_prefix(START).unwrap_or(&[]);
    let mut found = Vec::new();
    while let Some((lengths, after)) = rest.split_first_chunk::<6>() {
        let name_len = u16::from_le_bytes([lengths[0], lengths[1]]) as usize;
        let value_len = u32::from_le_bytes([lengths[2], lengths[3], lengths[4], lengths[5]]) as usize;
        let Some((name, after)) = after.split_at_checked(name_len) else { break };
        let Some((value, after)) = after.split_at_checked(value_len) else { break };
        let Ok(name) = core::str::from_utf8(name) else { break };
        found.push((String::from(name), Vec::from(value)));
        rest = after;
    }
    Ok(found)
}

/// Keeps `attributes` as the companion's (no companion, if there are none).
fn write(kept: &fs::Kept, attributes: &Attributes) -> Result<(), Errno> {
    if attributes.is_empty() {
        return kept.remove().map_err(errno);
    }
    let mut contents = Vec::from(START);
    for (name, value) in attributes {
        contents.extend_from_slice(&(name.len() as u16).to_le_bytes());
        contents.extend_from_slice(&(value.len() as u32).to_le_bytes());
        contents.extend_from_slice(name.as_bytes());
        contents.extend_from_slice(value);
    }
    if contents.len() > START.len() + MAX_ALL {
        return Err(ENOSPC);
    }
    kept.write(&contents).map_err(errno)
}

fn set(target: &Target, name: String, value: Vec<u8>, flags: u64) -> Result<u64, Errno> {
    // (It may make a file, the companion.)
    let _naming = files::names();
    let kept = target.kept()?.ok_or(ENOSPC)?;
    let mut attributes = read(&kept)?;
    match attributes.iter_mut().find(|(n, _)| *n == name) {
        Some(_) if flags & XATTR_CREATE != 0 => return Err(EEXIST),
        None if flags & XATTR_REPLACE != 0 => return Err(ENODATA),
        Some((_, old)) if *old == value => return Ok(0),
        Some((_, old)) => *old = value,
        None => attributes.push((name, value)),
    }
    write(&kept, &attributes).map(|()| 0)
}

fn remove(target: &Target, name: &str) -> Result<u64, Errno> {
    // (It may delete one.)
    let _naming = files::names();
    let kept = target.kept()?.ok_or(ENODATA)?;
    let mut attributes = read(&kept)?;
    let at = attributes.iter().position(|(n, _)| n == name).ok_or(ENODATA)?;
    attributes.remove(at);
    write(&kept, &attributes).map(|()| 0)
}
