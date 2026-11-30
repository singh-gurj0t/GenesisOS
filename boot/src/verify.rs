//! Checking Genesis's files before running them. With Secure Boot on, the
//! firmware (through shim) has checked this bootloader's signature; this
//! carries the check on to everything it loads. `\genesis\manifest.txt`
//! lists the kernel's and every program's SHA-256 hash, and
//! `\genesis\manifest.sig` signs that list with Genesis's key, whose public
//! half is built into the bootloader (see build.rs). So a kernel or program
//! changed (or added) on the drive is noticed.

use alloc::string::String;
use alloc::vec::Vec;

use genesis_tls::rsa::PublicKey;
use genesis_tls::sha2::{Hash, Sha256};
use uefi::runtime::{self, VariableVendor};
use uefi::cstr16;

include!(concat!(env!("OUT_DIR"), "/signing_key.rs"));

/// The signed list: each file's hash, and its path inside `\genesis`
/// (lowercase).
pub struct Manifest {
    entries: Vec<([u8; 32], String)>,
}

impl Manifest {
    /// Reads the list from its text and signature, if Genesis's key signed
    /// it. `Ok(None)` means this bootloader was built without a key, so
    /// there's nothing to check against.
    pub fn read(text: Option<&[u8]>, signature: Option<&[u8]>) -> Result<Option<Manifest>, &'static str> {
        let Some((n, e)) = SIGNING_KEY else { return Ok(None) };
        let (Some(text), Some(signature)) = (text, signature) else {
            return Err("the list of Genesis's files (\\genesis\\manifest.txt and .sig) is missing");
        };
        if !(PublicKey { n, e }).verify_pkcs1(Hash::Sha256, text, signature) {
            return Err("the list of Genesis's files isn't signed with Genesis's key");
        }
        let text = core::str::from_utf8(text).map_err(|_| "the list of Genesis's files is damaged")?;
        let mut entries = Vec::new();
        for line in text.lines().map(str::trim).filter(|line| !line.is_empty() && !line.starts_with('#')) {
            let (hex, path) = line.split_once(' ').ok_or("the list of Genesis's files is damaged")?;
            let mut hash = [0u8; 32];
            if hex.len() != 64 {
                return Err("the list of Genesis's files is damaged");
            }
            for (byte, pair) in hash.iter_mut().zip(hex.as_bytes().chunks(2)) {
                let digit = |c: u8| (c as char).to_digit(16);
                *byte = (digit(pair[0]).ok_or("the list of Genesis's files is damaged")? << 4 | digit(pair[1]).ok_or("the list of Genesis's files is damaged")?) as u8;
            }
            entries.push((hash, path.trim().to_ascii_lowercase()));
        }
        Ok(Some(Manifest { entries }))
    }

    /// Whether `contents` is the file at `path` (inside `\genesis`) that the
    /// list names.
    pub fn matches(&self, path: &str, contents: &[u8]) -> bool {
        let path = path.to_ascii_lowercase();
        let hash = Sha256::digest(contents);
        self.entries.iter().any(|(listed, name)| *name == path && *listed == hash)
    }
}

/// Whether the firmware has Secure Boot on (its `SecureBoot` variable is 1).
pub fn secure_boot_on() -> bool {
    let mut buffer = [0u8; 4];
    matches!(runtime::get_variable(cstr16!("SecureBoot"), &VariableVendor::GLOBAL_VARIABLE, &mut buffer), Ok((value, _)) if value.first() == Some(&1))
}
