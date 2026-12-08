//! Checking RSA signatures (RFC 8017): PKCS #1 v1.5, which certificates
//! are mostly signed with, and PSS, which TLS 1.3 servers sign with.

use alloc::vec::Vec;

use crate::bignum::{Big, Modulus};
use crate::sha2::Hash;

/// An RSA public key: modulus and exponent, big-endian.
pub struct PublicKey<'a> {
    pub n: &'a [u8],
    pub e: &'a [u8],
}

impl PublicKey<'_> {
    pub fn bits(&self) -> usize {
        Big::from_be_bytes(self.n).bits()
    }

    /// signature^e mod n, as many bytes as n has; `None` if the signature
    /// isn't a number below n of that size.
    fn open(&self, signature: &[u8]) -> Option<Vec<u8>> {
        let n = Big::from_be_bytes(self.n);
        let length = n.bits().div_ceil(8);
        // Keys under 2048 bits are too weak to count on, and over 8192 no
        // real certificate has: a huge one would take days to check.
        if !(2048..=8192).contains(&n.bits()) || signature.len() != length {
            return None;
        }
        // The exponent: odd, at least 3, and small (65537 in practice); a
        // huge one would also take forever.
        let e = self.e.iter().skip_while(|&&b| b == 0).copied().collect::<Vec<u8>>();
        if e.len() > 4 || e.last().is_none_or(|&low| low & 1 == 0) || (e.len() == 1 && e[0] < 3) {
            return None;
        }
        let modulus = Modulus::new(&n)?;
        let s = Big::from_be_bytes(signature);
        if s >= n {
            return None;
        }
        let base = modulus.to_montgomery(&modulus.reduce(&s)?);
        let m = modulus.from_montgomery(&modulus.pow(&base, &Big::from_be_bytes(self.e)));
        Some(Big(m).to_be_bytes(length))
    }

    /// PKCS #1 v1.5: the signature opens to 00 01 FF..FF 00, then which
    /// hash, then the message's hash.
    pub fn verify_pkcs1(&self, hash: Hash, message: &[u8], signature: &[u8]) -> bool {
        let Some(opened) = self.open(signature) else { return false };
        let prefix: &[u8] = match hash {
            Hash::Sha256 => &[0x30, 0x31, 0x30, 0x0d, 0x06, 0x09, 0x60, 0x86, 0x48, 0x01, 0x65, 0x03, 0x04, 0x02, 0x01, 0x05, 0x00, 0x04, 0x20],
            Hash::Sha384 => &[0x30, 0x41, 0x30, 0x0d, 0x06, 0x09, 0x60, 0x86, 0x48, 0x01, 0x65, 0x03, 0x04, 0x02, 0x02, 0x05, 0x00, 0x04, 0x30],
            Hash::Sha512 => &[0x30, 0x51, 0x30, 0x0d, 0x06, 0x09, 0x60, 0x86, 0x48, 0x01, 0x65, 0x03, 0x04, 0x02, 0x03, 0x05, 0x00, 0x04, 0x40],
        };
        let digest = hash.digest(message);
        let padding = opened.len().saturating_sub(3 + prefix.len() + digest.len());
        if padding < 8 {
            return false;
        }
        let mut expected = Vec::with_capacity(opened.len());
        expected.extend_from_slice(&[0, 1]);
        expected.resize(2 + padding, 0xFF);
        expected.push(0);
        expected.extend_from_slice(prefix);
        expected.extend_from_slice(&digest);
        expected == opened
    }

    /// PSS, with MGF1 and a salt as long as the hash (as TLS 1.3 requires).
    pub fn verify_pss(&self, hash: Hash, message: &[u8], signature: &[u8]) -> bool {
        let Some(opened) = self.open(signature) else { return false };
        let length = hash.length();
        let bits = self.bits() - 1;
        let em_length = bits.div_ceil(8);
        // The encoded message is the last em_length bytes.
        let (extra, em) = opened.split_at(opened.len() - em_length);
        if extra.iter().any(|&b| b != 0) || em_length < 2 * length + 2 || em.last() != Some(&0xBC) {
            return false;
        }
        let (masked, h) = em[..em_length - 1].split_at(em_length - length - 1);
        let unused_bits = 8 * em_length - bits;
        if unused_bits > 0 && masked[0] >> (8 - unused_bits) != 0 {
            return false;
        }
        let mut db: Vec<u8> = masked.iter().zip(mgf1(hash, h, masked.len())).map(|(a, b)| a ^ b).collect();
        db[0] &= 0xFF >> unused_bits;
        // Zeros, then 01, then the salt.
        let zeros = db.len() - length - 1;
        if db[..zeros].iter().any(|&b| b != 0) || db[zeros] != 1 {
            return false;
        }
        let salt = &db[zeros + 1..];
        let mut m = Vec::with_capacity(8 + 2 * length);
        m.extend_from_slice(&[0; 8]);
        m.extend_from_slice(&hash.digest(message));
        m.extend_from_slice(salt);
        hash.digest(&m) == h
    }
}

/// MGF1: `length` bytes from hashing `seed` with a counter.
fn mgf1(hash: Hash, seed: &[u8], length: usize) -> Vec<u8> {
    let mut out = Vec::with_capacity(length + 64);
    let mut counter = 0u32;
    while out.len() < length {
        let mut input = seed.to_vec();
        input.extend_from_slice(&counter.to_be_bytes());
        out.extend_from_slice(&hash.digest(&input));
        counter += 1;
    }
    out.truncate(length);
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hex;
    use crate::testdata::*;

    #[test]
    fn signatures_from_windows() {
        let (n, e) = (hex(RSA_N), hex(RSA_E));
        let key = PublicKey { n: &n, e: &e };
        assert_eq!(key.bits(), 2048);
        assert!(key.verify_pkcs1(Hash::Sha256, MESSAGE, &hex(RSA_PKCS1_SHA256)));
        assert!(key.verify_pss(Hash::Sha256, MESSAGE, &hex(RSA_PSS_SHA256)));
        assert!(key.verify_pss(Hash::Sha384, MESSAGE, &hex(RSA_PSS_SHA384)));
        // Anything else is refused.
        assert!(!key.verify_pkcs1(Hash::Sha256, b"Genesis signature tesT", &hex(RSA_PKCS1_SHA256)));
        assert!(!key.verify_pss(Hash::Sha256, MESSAGE, &hex(RSA_PKCS1_SHA256)));
        assert!(!key.verify_pkcs1(Hash::Sha384, MESSAGE, &hex(RSA_PKCS1_SHA256)));
        let mut changed = hex(RSA_PSS_SHA256);
        changed[100] ^= 4;
        assert!(!key.verify_pss(Hash::Sha256, MESSAGE, &changed));
    }
}
