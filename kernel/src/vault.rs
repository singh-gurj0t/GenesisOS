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
//!
//! Files are sealed in pieces of 64 KiB, each with its own tag, so a big
//! file can be read (and checked) a piece at a time: a piece's nonce is the
//! file's own random prefix, the piece's number, and whether it's the last,
//! so pieces can't be reordered, swapped between files or cut off the end
//! without that being noticed (the STREAM construction). A nonce is never
//! used twice: adding to a sealed file seals it all again under a new
//! prefix (sealing its last piece again with more in it, under the same
//! nonce, would let someone with the old one, still in the freed clusters,
//! forge it). Files sealed before part 69 are sealed whole and are still
//! opened whole.

use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

use genesis_tls::aead::Aead;

use crate::sync::Mutex;
use crate::{crypto, fs, random, scheduler};

/// Where the sealed file key is kept.
pub const FILE: &str = "/data/genesis/vault.txt";
/// What a file sealed whole (before part 69) starts with, before its nonce
/// and contents.
const MAGIC: &[u8; 8] = b"GNSVLT01";
const NONCE: usize = 12;
/// What sealing whole adds to a file: the mark, the nonce and the tag.
const OVERHEAD: usize = MAGIC.len() + NONCE + Aead::TAG;
/// What a file sealed in pieces starts with, before its nonce prefix (7
/// bytes) and a byte kept 0: [`HEADER`] bytes in all.
const MAGIC_PIECES: &[u8; 8] = b"GNSVLT02";
pub const HEADER: usize = 16;
const PREFIX: usize = 7;
/// How much of a file each piece holds (the last, up to this much).
pub const PIECE: usize = 64 * 1024;
const SEALED_PIECE: usize = PIECE + Aead::TAG;

/// The file key, while signed in.
static KEY: Mutex<Option<[u8; 32]>> = Mutex::new(None);
/// Sealing what was on the drive before: files done, and how many.
static PROGRESS: Mutex<Option<(usize, usize)>> = Mutex::new(None);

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

const LOCKED: &str = "that file is encrypted, and your files aren't unlocked";
const DAMAGED: &str = "that file is damaged, or was changed outside Genesis";

/// How a file is kept on the drive.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Format {
    Plain,
    /// Sealed whole (before part 69): opened whole.
    Whole,
    /// Sealed in pieces.
    Pieces,
}

/// How the file of `stored` bytes that starts with `start` (its first
/// [`HEADER`] bytes, or all of it if shorter) is kept.
pub fn format(start: &[u8], stored: u64) -> Format {
    if start.starts_with(MAGIC_PIECES) && stored >= (HEADER + Aead::TAG) as u64 {
        Format::Pieces
    } else if start.starts_with(MAGIC) && stored >= OVERHEAD as u64 {
        Format::Whole
    } else {
        Format::Plain
    }
}

/// A file sealed whole, opened.
pub fn open_whole(bytes: &[u8]) -> fs::Result<Vec<u8>> {
    let key = (*KEY.lock()).ok_or(LOCKED)?;
    let nonce: &[u8; NONCE] = bytes.get(MAGIC.len()..MAGIC.len() + NONCE).ok_or(DAMAGED)?.try_into().unwrap();
    Aead::chacha20_poly1305(&key).open(nonce, MAGIC, &bytes[MAGIC.len() + NONCE..]).ok_or(DAMAGED)
}

/// Piece `index`'s nonce.
fn piece_nonce(prefix: &[u8; PREFIX], index: u32, last: bool) -> [u8; NONCE] {
    let mut nonce = [0u8; NONCE];
    nonce[..PREFIX].copy_from_slice(prefix);
    nonce[PREFIX..PREFIX + 4].copy_from_slice(&index.to_be_bytes());
    nonce[NONCE - 1] = last as u8;
    nonce
}

/// Seals a file a piece at a time, as it's written.
pub struct Sealer {
    key: [u8; 32],
    prefix: [u8; PREFIX],
    /// The next piece's number.
    index: u32,
    /// What isn't sealed yet: the piece being filled.
    pending: Vec<u8>,
}

impl Sealer {
    /// Starts a sealed file, if the file key is open: the sealer, and the
    /// header the file starts with.
    pub fn new() -> Option<(Sealer, [u8; HEADER])> {
        let key = (*KEY.lock())?;
        let mut prefix = [0u8; PREFIX];
        random::secure(&mut prefix);
        let mut header = [0u8; HEADER];
        header[..MAGIC_PIECES.len()].copy_from_slice(MAGIC_PIECES);
        header[MAGIC_PIECES.len()..MAGIC_PIECES.len() + PREFIX].copy_from_slice(&prefix);
        Some((Sealer { key, prefix, index: 0, pending: Vec::new() }, header))
    }

    /// Adds `data` to the file, putting what's sealed of it in `out`: all
    /// but the last piece, which waits for more (or for `finish`).
    pub fn push(&mut self, mut data: &[u8], out: &mut Vec<u8>) -> fs::Result<()> {
        while !data.is_empty() {
            if self.pending.len() == PIECE {
                self.seal_piece(false, out)?;
            }
            let take = (PIECE - self.pending.len()).min(data.len());
            self.pending.extend_from_slice(&data[..take]);
            data = &data[take..];
        }
        Ok(())
    }

    /// Seals the last piece into `out`.
    pub fn finish(mut self, out: &mut Vec<u8>) -> fs::Result<()> {
        self.seal_piece(true, out)
    }

    fn seal_piece(&mut self, last: bool, out: &mut Vec<u8>) -> fs::Result<()> {
        if self.index == u32::MAX {
            return Err("that file is too big to encrypt");
        }
        let nonce = piece_nonce(&self.prefix, self.index, last);
        out.extend(Aead::chacha20_poly1305(&self.key).seal(&nonce, MAGIC_PIECES, &self.pending));
        self.pending.clear();
        self.index += 1;
        Ok(())
    }
}

/// `contents` sealed in pieces, if the file key is open.
pub fn seal(contents: &[u8]) -> Option<Vec<u8>> {
    let (mut sealer, header) = Sealer::new()?;
    let mut out = Vec::with_capacity(HEADER + contents.len() + (contents.len() / PIECE + 1) * Aead::TAG);
    out.extend_from_slice(&header);
    sealer.push(contents, &mut out).ok()?;
    sealer.finish(&mut out).ok()?;
    Some(out)
}

/// A file sealed in pieces, for opening a piece at a time.
pub struct Pieces {
    key: [u8; 32],
    prefix: [u8; PREFIX],
    count: u64,
    size: u64,
}

impl Pieces {
    /// For a sealed file of `stored` bytes that starts with `header`.
    pub fn new(header: &[u8], stored: u64) -> fs::Result<Pieces> {
        let key = (*KEY.lock()).ok_or(LOCKED)?;
        let prefix: [u8; PREFIX] = header.get(MAGIC_PIECES.len()..MAGIC_PIECES.len() + PREFIX).ok_or(DAMAGED)?.try_into().unwrap();
        let body = stored.checked_sub(HEADER as u64).ok_or(DAMAGED)?;
        let count = body.div_ceil(SEALED_PIECE as u64).max(1);
        // Every piece has its tag; the last may hold nothing else.
        let last = body.checked_sub((count - 1) * SEALED_PIECE as u64).ok_or(DAMAGED)?;
        if last < Aead::TAG as u64 {
            return Err(DAMAGED);
        }
        Ok(Pieces { key, prefix, count, size: body - count * Aead::TAG as u64 })
    }

    /// The file's size, opened.
    pub fn size(&self) -> u64 {
        self.size
    }

    /// Where piece `index` is in the file as stored, and how long it is
    /// there.
    pub fn place(&self, index: u64) -> (u64, usize) {
        let start = HEADER as u64 + index * SEALED_PIECE as u64;
        let len = if index + 1 < self.count { SEALED_PIECE } else { (self.size - index * PIECE as u64) as usize + Aead::TAG };
        (start, len)
    }

    /// Opens piece `index`, as stored (`sealed`).
    pub fn open(&self, index: u64, sealed: &[u8]) -> fs::Result<Vec<u8>> {
        let nonce = piece_nonce(&self.prefix, index as u32, index + 1 == self.count);
        Aead::chacha20_poly1305(&self.key).open(&nonce, MAGIC_PIECES, sealed).ok_or(DAMAGED)
    }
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
        let _ = fs::seal_kept(path);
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
            let _ = fs::seal_kept(&path);
            gather(&path, depth + 1, files);
        } else {
            files.push(path.to_string());
        }
    }
}
