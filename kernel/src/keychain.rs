//! Secrets Genesis keeps for you: the passwords of the Wi-Fi networks
//! you've joined, and the keys of the Bluetooth devices you've paired, so
//! both come back by themselves.
//!
//! They're kept on the data drive (`genesis/keychain.txt`), sealed with
//! ChaCha20-Poly1305 under a key made from your password the way the files'
//! key is (its PBKDF2, then HMAC with a label of its own), so only your
//! password opens them. The key is made when you sign in and kept in memory
//! only, and they're sealed again when the password changes. Until you sign
//! in, none of them can be read. (Without a password, the key is made from
//! an empty one: they're kept, but not secret.)

use alloc::string::String;
use alloc::vec::Vec;

use genesis_tls::aead::Aead;

use crate::sync::Mutex;
use crate::{crypto, fs, random};

pub const FILE: &str = "/data/genesis/keychain.txt";
const FOLDER: &str = "/data/genesis";
/// What the file starts with, before its nonce and sealed contents.
const MAGIC: &[u8; 8] = b"GNSKEY01";
const NONCE: usize = 12;
const LABEL: &[u8] = b"Genesis keychain key";
/// How many secrets it keeps (the oldest go first).
const MOST: usize = 64;

struct Keychain {
    key: [u8; 32],
    /// Name and secret, the most recently kept first.
    entries: Vec<(String, String)>,
    /// The file there couldn't be opened with this key: it isn't written
    /// over (it may yet open with the right password).
    unreadable: bool,
}

static KEYCHAIN: Mutex<Option<Keychain>> = Mutex::new(None);

/// Zeroes a secret before it's let go.
fn wipe(text: &mut String) {
    // SAFETY: zero bytes are still UTF-8; volatile, so it isn't skipped.
    for byte in unsafe { text.as_bytes_mut() } {
        unsafe { core::ptr::write_volatile(byte, 0) };
    }
    text.clear();
}

fn key_for(stretched: &[u8; 32]) -> [u8; 32] {
    crypto::hmac_sha256(stretched, LABEL)
}

/// Opens the keychain at sign-in, with the password's PBKDF2.
pub fn unlock(stretched: &[u8; 32]) {
    let key = key_for(stretched);
    let (entries, unreadable) = match fs::read(FILE) {
        Ok(bytes) => match open(&key, &bytes) {
            Some(entries) => (entries, false),
            None => (Vec::new(), true),
        },
        Err(_) => (Vec::new(), false),
    };
    let mut keychain = KEYCHAIN.lock();
    if let Some(old) = keychain.as_mut() {
        old.entries.iter_mut().for_each(|(_, secret)| wipe(secret));
    }
    *keychain = Some(Keychain { key, entries, unreadable });
}

/// The password changed (to one stretched as given): everything's sealed
/// again for it.
pub fn rekey(stretched: &[u8; 32]) -> Result<(), &'static str> {
    let key = key_for(stretched);
    let mut keychain = KEYCHAIN.lock();
    match keychain.as_mut() {
        Some(keychain) if !keychain.unreadable => {
            keychain.key = key;
            if keychain.entries.is_empty() { Ok(()) } else { save(keychain) }
        }
        // Not signed in (the account being made), or the old one couldn't
        // be read: start afresh.
        _ => {
            *keychain = Some(Keychain { key, entries: Vec::new(), unreadable: false });
            Ok(())
        }
    }
}

/// The secret kept as `name`.
pub fn get(name: &str) -> Option<String> {
    let keychain = KEYCHAIN.lock();
    keychain.as_ref()?.entries.iter().find(|(n, _)| n == name).map(|(_, secret)| secret.clone())
}

/// Whether a secret is kept as `name`.
pub fn has(name: &str) -> bool {
    KEYCHAIN.lock().as_ref().is_some_and(|k| k.entries.iter().any(|(n, _)| n == name))
}

/// The names kept that start with `prefix`, the most recently kept first.
pub fn names(prefix: &str) -> Vec<String> {
    let keychain = KEYCHAIN.lock();
    keychain.as_ref().map_or(Vec::new(), |k| k.entries.iter().filter(|(n, _)| n.starts_with(prefix)).map(|(n, _)| n.clone()).collect())
}

/// Keeps `secret` as `name` (replacing what was kept as it), and saves.
pub fn set(name: &str, secret: &str) -> Result<(), &'static str> {
    let mut keychain = KEYCHAIN.lock();
    let keychain = keychain.as_mut().ok_or("you aren't signed in")?;
    if keychain.unreadable {
        return Err("the keychain on the drive couldn't be opened");
    }
    if let Some(at) = keychain.entries.iter().position(|(n, _)| n == name) {
        let (_, mut old) = keychain.entries.remove(at);
        wipe(&mut old);
    }
    keychain.entries.insert(0, (String::from(name), String::from(secret)));
    while keychain.entries.len() > MOST {
        if let Some((_, mut old)) = keychain.entries.pop() {
            wipe(&mut old);
        }
    }
    save(keychain)
}

/// Forgets what's kept as `name`.
pub fn remove(name: &str) -> Result<(), &'static str> {
    let mut keychain = KEYCHAIN.lock();
    let keychain = keychain.as_mut().ok_or("you aren't signed in")?;
    let Some(at) = keychain.entries.iter().position(|(n, _)| n == name) else { return Ok(()) };
    let (_, mut old) = keychain.entries.remove(at);
    wipe(&mut old);
    save(keychain)
}

/// One line per secret: its name and the secret, both in hex (either may
/// hold anything).
fn save(keychain: &Keychain) -> Result<(), &'static str> {
    let mut text = String::new();
    for (name, secret) in &keychain.entries {
        text.push_str(&crypto::to_hex(name.as_bytes()));
        text.push(' ');
        text.push_str(&crypto::to_hex(secret.as_bytes()));
        text.push('\n');
    }
    let mut nonce = [0u8; NONCE];
    random::secure(&mut nonce);
    let mut file = Vec::with_capacity(MAGIC.len() + NONCE + text.len() + Aead::TAG);
    file.extend_from_slice(MAGIC);
    file.extend_from_slice(&nonce);
    file.extend(Aead::chacha20_poly1305(&keychain.key).seal(&nonce, MAGIC, text.as_bytes()));
    wipe(&mut text);
    if !fs::is_dir(FOLDER) {
        fs::make_dir(FOLDER)?;
    }
    fs::write_guarded(FILE, &file)
}

fn open(key: &[u8; 32], bytes: &[u8]) -> Option<Vec<(String, String)>> {
    if !bytes.starts_with(MAGIC) || bytes.len() < MAGIC.len() + NONCE + Aead::TAG {
        return None;
    }
    let nonce: &[u8; NONCE] = bytes[MAGIC.len()..MAGIC.len() + NONCE].try_into().ok()?;
    let mut text = String::from_utf8(Aead::chacha20_poly1305(key).open(nonce, MAGIC, &bytes[MAGIC.len() + NONCE..])?).ok()?;
    let mut entries = Vec::new();
    for line in text.lines() {
        let Some((name, secret)) = line.split_once(' ') else { continue };
        let decode = |hex: &str| {
            let mut bytes = alloc::vec![0u8; hex.len() / 2];
            crypto::from_hex(hex, &mut bytes)?;
            String::from_utf8(bytes).ok()
        };
        if let (Some(name), Some(secret)) = (decode(name), decode(secret)) {
            entries.push((name, secret));
        }
    }
    wipe(&mut text);
    Some(entries)
}
