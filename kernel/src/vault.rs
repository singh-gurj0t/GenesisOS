//! Encrypted files. Once turned on (in Settings), every file written to
//! the data drive is sealed with ChaCha20-Poly1305 under a random key of
//! its own, and opened again when read; a changed or damaged file is
//! noticed rather than read wrong. Genesis's own folder (the account,
//! settings, and this key) and the boot files stay as they are, so the
//! computer can start and show the lock screen.
//!
//! The file key is kept on the drive (`genesis/vault.txt`) sealed with a
//! key made from the password: PBKDF2, as for the account, then HMAC with
//! a label of its own. So only the password opens it, and the account file
//! (which keeps a different HMAC of the same PBKDF2) can't. The key is
//! opened at sign-in and kept in memory only. Forgetting the password
//! means the files can't be read: there's no way round it, by design.
//!
//! What isn't hidden: files' names, folders and sizes.

use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

use genesis_tls::aead::Aead;
use spin::Mutex;

use crate::{crypto, fs, random, scheduler};

/// Where the sealed file key is kept.
pub const FILE: &str = "/data/genesis/vault.txt";
/// What every sealed file starts with, before its nonce and contents.
const MAGIC: &[u8; 8] = b"GNSVLT01";
const NONCE: usize = 12;
/// What sealing adds to a file: the mark, the nonce and the tag.
pub const OVERHEAD: usize = MAGIC.len() + NONCE + Aead::TAG;
/// Files bigger than this are left as they are when turning encryption on
/// (each file is sealed whole, in memory).
const LARGEST: u64 = 256 << 20;

/// The file key, while signed in.
static KEY: Mutex<Option<[u8; 32]>> = Mutex::new(None);
/// Sealing what was on the drive before: files done, and how many.
static PROGRESS: Mutex<Option<(usize, usize)>> = Mutex::new(None);
/// One sealing at a time: the files already there being sealed must not
/// cross with a program saving the same file.
pub static WRITES: Mutex<()> = Mutex::new(());

/// The key that seals the file key, from the password's PBKDF2.
fn key_for(stretched: &[u8; 32]) -> [u8; 32] {
    crypto::hmac_sha256(stretched, b"Genesis files key")
}

/// What's in `vault.txt`: the salt and rounds the password was stretched
/// with, and the sealed key.
struct Stored {
    salt: [u8; 16],
    rounds: u32,
    sealed: Vec<u8>,
}

fn read_stored() -> Option<Stored> {
    let text = String::from_utf8(fs::read(FILE).ok()?).ok()?;
    let value = |name: &str| text.lines().find_map(|line| line.split_once('=').filter(|(n, _)| *n == name).map(|(_, v)| v.trim()));
    let mut salt = [0u8; 16];
    crypto::from_hex(value("salt")?, &mut salt)?;
    let rounds = value("rounds")?.parse().ok().filter(|r| (1_000..=10_000_000).contains(r))?;
    let hex = value("key")?;
    let mut sealed = alloc::vec![0u8; hex.len() / 2];
    crypto::from_hex(hex, &mut sealed)?;
    (sealed.len() == NONCE + 32 + Aead::TAG).then_some(Stored { salt, rounds, sealed })
}

/// Seals the file key `key` for the password stretched as given, and keeps it.
fn store(key: &[u8; 32], stretched: &[u8; 32], salt: &[u8; 16], rounds: u32) -> fs::Result<()> {
    let mut nonce = [0u8; NONCE];
    random::secure(&mut nonce);
    let mut sealed = nonce.to_vec();
    sealed.extend(Aead::chacha20_poly1305(&key_for(stretched)).seal(&nonce, MAGIC, key));
    let text = format!("salt={}\nrounds={rounds}\nkey={}\n", crypto::to_hex(salt), crypto::to_hex(&sealed));
    fs::write_guarded(FILE, text.as_bytes())
}

/// Whether encryption is on for the data drive.
pub fn enabled() -> bool {
    fs::exists(FILE)
}


/// Opens the file key at sign-in: `password`, and its PBKDF2 with the
/// account's `salt` and `rounds` (the key's own are usually the same, which
/// saves stretching it again).
pub fn unlock(password: &str, stretched: &[u8; 32], salt: &[u8; 16], rounds: u32) -> Result<(), &'static str> {
    let Some(stored) = read_stored() else {
        return if enabled() { Err("the key to your files is damaged") } else { Ok(()) };
    };
    let stretched = if (&stored.salt, stored.rounds) == (salt, rounds) { *stretched } else { crypto::pbkdf2(password.as_bytes(), &stored.salt, stored.rounds) };
    let (nonce, sealed) = stored.sealed.split_at(NONCE);
    let key = Aead::chacha20_poly1305(&key_for(&stretched)).open(nonce.try_into().unwrap(), MAGIC, sealed).ok_or("the key to your files didn't open")?;
    *KEY.lock() = Some(key.try_into().map_err(|_| "the key to your files is damaged")?);
    Ok(())
}

/// The password changed (to one stretched as given): the file key is
/// sealed again for it. Nothing to do if encryption is off.
pub fn rekey(stretched: &[u8; 32], salt: &[u8; 16], rounds: u32) -> Result<(), &'static str> {
    if !enabled() {
        return Ok(());
    }
    let key = (*KEY.lock()).ok_or("your files are locked")?;
    store(&key, stretched, salt, rounds)
}

/// Turns encryption on, for the password stretched as given: makes the
/// file key, keeps it sealed, and starts sealing the files already there.
pub fn enable(stretched: &[u8; 32], salt: &[u8; 16], rounds: u32) -> Result<(), &'static str> {
    if enabled() {
        return Err("your files are already encrypted");
    }
    let mut key = [0u8; 32];
    random::secure(&mut key);
    store(&key, stretched, salt, rounds)?;
    *KEY.lock() = Some(key);
    *PROGRESS.lock() = Some((0, 0));
    match scheduler::spawn("encrypting", seal_everything, 0) {
        Some(thread) => scheduler::detach(thread),
        None => *PROGRESS.lock() = None,
    }
    Ok(())
}

/// "off", "on", or "working" with how far along: for Settings.
pub fn state() -> String {
    match (*PROGRESS.lock(), enabled()) {
        (Some((done, total)), _) => format!("state=working\ndone={done}\ntotal={total}\n"),
        (None, true) => String::from("state=on\n"),
        (None, false) => String::from("state=off\n"),
    }
}

/// Whether a file on the drive mounted at `mount` ("data"), at `inner`
/// inside it, is sealed when written.
pub fn applies(mount: &str, inner: &str) -> bool {
    let inner = inner.trim_matches('/').to_ascii_lowercase();
    let top = inner.split('/').next().unwrap_or("");
    mount == "data" && !matches!(top, "genesis" | "efi" | "system volume information" | "ventoy")
}

/// Seals `contents` with the file key, if it's open.
pub fn seal(contents: &[u8]) -> Option<Vec<u8>> {
    let key = (*KEY.lock())?;
    let mut nonce = [0u8; NONCE];
    random::secure(&mut nonce);
    let mut out = Vec::with_capacity(contents.len() + OVERHEAD);
    out.extend_from_slice(MAGIC);
    out.extend_from_slice(&nonce);
    out.extend(Aead::chacha20_poly1305(&key).seal(&nonce, MAGIC, contents));
    Some(out)
}

/// Whether `bytes` (a file as kept on the drive) is sealed.
pub fn is_sealed(bytes: &[u8]) -> bool {
    bytes.starts_with(MAGIC) && bytes.len() >= OVERHEAD
}

/// A file as kept on the drive, opened if it's sealed (as it is otherwise).
pub fn open(bytes: Vec<u8>) -> fs::Result<Vec<u8>> {
    if !is_sealed(&bytes) {
        return Ok(bytes);
    }
    let key = (*KEY.lock()).ok_or("that file is encrypted, and your files aren't unlocked")?;
    let nonce: &[u8; NONCE] = bytes[MAGIC.len()..MAGIC.len() + NONCE].try_into().unwrap();
    Aead::chacha20_poly1305(&key).open(nonce, MAGIC, &bytes[MAGIC.len() + NONCE..]).ok_or("that file is damaged, or was changed outside Genesis")
}

/// Seals every file already on the data drive (but Genesis's own), in the
/// background.
fn seal_everything(_: usize) {
    let mut files = Vec::new();
    gather("/data", 0, &mut files);
    let total = files.len();
    *PROGRESS.lock() = Some((0, total));
    for (done, path) in files.iter().enumerate() {
        let _ = fs::seal_in_place(path);
        *PROGRESS.lock() = Some((done + 1, total));
    }
    *PROGRESS.lock() = None;
}

fn gather(folder: &str, depth: usize, files: &mut Vec<String>) {
    if depth > 16 {
        return;
    }
    for entry in fs::list(folder).unwrap_or_default() {
        if entry.name.is_empty() || entry.name == "." || entry.name == ".." || entry.name.contains('/') {
            continue;
        }
        let path = format!("{folder}/{}", entry.name);
        let inner = path.trim_start_matches("/data/");
        if !applies("data", inner) {
            continue;
        }
        if entry.is_dir {
            gather(&path, depth + 1, files);
        } else if (entry.size as u64) <= LARGEST {
            files.push(path.to_string());
        }
    }
}
