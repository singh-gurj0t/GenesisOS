//! TLS 1.3 and 1.2, the encryption under HTTPS, and the cryptography they
//! need.
//!
//! - [`sha2`], [`hmac`]: SHA-256, SHA-384 and SHA-512; HMAC, HKDF and TLS
//!   1.2's PRF.
//! - [`pbkdf2`]: PBKDF2-HMAC-SHA256, for passwords (Genesis's sign-in),
//!   with the processor's SHA instructions where it has them.
//! - [`aead`]: AES-128-GCM and ChaCha20-Poly1305, which encrypt records.
//! - [`x25519`]: the key exchange most servers take.
//! - [`bignum`], [`rsa`], [`ecdsa`]: checking signatures (RSA, and ECDSA on
//!   P-256 and P-384), and key exchange on P-256 and P-384.
//! - [`der`], [`x509`]: reading certificates, and checking a server's chain
//!   of them up to a root certificate Genesis trusts ([`roots`]).
//! - [`client`]: the TLS client itself, which turns bytes from the
//!   network into the server's plaintext and back. It does no I/O itself.
//! - [`rng`]: a ChaCha20 random number generator, for keys.

#![cfg_attr(not(test), no_std)]

extern crate alloc;

pub mod aead;
pub mod bignum;
pub mod client;
pub mod der;
pub mod ecdsa;
pub mod hmac;
pub mod pbkdf2;
pub mod rng;
pub mod roots;
pub mod rsa;
pub mod sha2;
pub mod x25519;
pub mod x509;

pub use client::Client;

#[cfg(test)]
mod testdata;

/// Hex to bytes, for tests.
#[cfg(test)]
pub(crate) fn hex(text: &str) -> alloc::vec::Vec<u8> {
    let digits: alloc::vec::Vec<u8> = text.bytes().filter(|b| b.is_ascii_hexdigit()).collect();
    digits.chunks(2).map(|pair| u8::from_str_radix(core::str::from_utf8(pair).unwrap(), 16).unwrap()).collect()
}
