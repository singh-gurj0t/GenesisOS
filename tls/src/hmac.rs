//! HMAC-SHA256 (RFC 2104) and HKDF (RFC 5869), with TLS 1.3's way of
//! labelling what HKDF derives (RFC 8446, section 7.1), and TLS 1.2's PRF.

use alloc::vec::Vec;

use crate::sha2::Sha256;

/// HMAC-SHA256 of the concatenation of `parts`.
pub fn hmac_sha256(key: &[u8], parts: &[&[u8]]) -> [u8; 32] {
    let mut block = [0u8; 64];
    if key.len() > 64 {
        block[..32].copy_from_slice(&Sha256::digest(key));
    } else {
        block[..key.len()].copy_from_slice(key);
    }
    let mut inner = Sha256::new();
    inner.update(&block.map(|b| b ^ 0x36));
    for part in parts {
        inner.update(part);
    }
    let mut outer = Sha256::new();
    outer.update(&block.map(|b| b ^ 0x5c));
    outer.update(&inner.finish());
    outer.finish()
}

/// HKDF-Extract: a pseudorandom key from `input` and `salt`.
pub fn extract(salt: &[u8], input: &[u8]) -> [u8; 32] {
    hmac_sha256(salt, &[input])
}

/// HKDF-Expand: `length` bytes from `key`, for `info`.
pub fn expand(key: &[u8], info: &[u8], length: usize) -> Vec<u8> {
    let mut out = Vec::with_capacity(length);
    let mut previous: Vec<u8> = Vec::new();
    let mut counter = 1u8;
    while out.len() < length {
        let block = hmac_sha256(key, &[&previous, info, &[counter]]);
        out.extend_from_slice(&block);
        previous = block.to_vec();
        counter += 1;
    }
    out.truncate(length);
    out
}

/// HKDF-Expand-Label: `length` bytes from `secret` for `label` (to which
/// "tls13 " is added) and `context`.
pub fn expand_label(secret: &[u8], label: &str, context: &[u8], length: usize) -> Vec<u8> {
    let mut info = Vec::new();
    info.extend_from_slice(&(length as u16).to_be_bytes());
    info.push(6 + label.len() as u8);
    info.extend_from_slice(b"tls13 ");
    info.extend_from_slice(label.as_bytes());
    info.push(context.len() as u8);
    info.extend_from_slice(context);
    expand(secret, &info, length)
}

/// Derive-Secret: a secret from `secret` for `label` and a transcript hash.
pub fn derive_secret(secret: &[u8], label: &str, transcript_hash: &[u8]) -> [u8; 32] {
    expand_label(secret, label, transcript_hash, 32).try_into().unwrap()
}

/// TLS 1.2's PRF with SHA-256 (RFC 5246, section 5): `length` bytes from
/// `secret` for `label` and `seed`.
pub fn prf(secret: &[u8], label: &str, seed: &[u8], length: usize) -> Vec<u8> {
    let label = label.as_bytes();
    let mut out = Vec::with_capacity(length + 32);
    // A(1), A(2)... where A(i) = HMAC(secret, A(i-1)) and A(0) = label + seed.
    let mut a = hmac_sha256(secret, &[label, seed]);
    while out.len() < length {
        out.extend_from_slice(&hmac_sha256(secret, &[&a, label, seed]));
        a = hmac_sha256(secret, &[&a]);
    }
    out.truncate(length);
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hex;

    #[test]
    fn hmac() {
        // RFC 4231, test case 2.
        assert_eq!(hmac_sha256(b"Jefe", &[b"what do ya ", b"want for nothing?"]).to_vec(), hex("5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843"));
    }

    #[test]
    fn hkdf() {
        // RFC 5869, test case 1.
        let key = extract(&hex("000102030405060708090a0b0c"), &[0x0b; 22]);
        assert_eq!(key.to_vec(), hex("077709362c2e32df0ddc3f0dc47bba6390b6c73bb50f9c3122ec844ad7c2b3e5"));
        assert_eq!(
            expand(&key, &hex("f0f1f2f3f4f5f6f7f8f9"), 42),
            hex("3cb25f25faacd57a90434f64d0362f2a2d2d0a90cf1a5a4c5db02d56ecc4c5bf34007208d5b887185865")
        );
    }

    #[test]
    fn tls13_key_schedule() {
        // RFC 8448, the simple 1-RTT handshake.
        let early = extract(&[0; 32], &[0; 32]);
        assert_eq!(early.to_vec(), hex("33ad0a1c607ec03b09e6cd9893680ce210adf300aa1f2660e1b22e10f170f92a"));
        let derived = derive_secret(&early, "derived", &Sha256::digest(b""));
        assert_eq!(derived.to_vec(), hex("6f2615a108c702c5678f54fc9dbab69716c076189c48250cebeac3576c3611ba"));
        let shared = hex("8bd4054fb55b9d63fdfbacf9f04b9f0d35e6d63f537563efd46272900f89492d");
        let handshake = extract(&derived, &shared);
        assert_eq!(handshake.to_vec(), hex("1dc826e93606aa6fdc0aadc12f741b01046aa6b99f691ed221a9f0ca043fbeac"));
    }

    #[test]
    fn tls12_prf() {
        use crate::testdata::{PRF_OUT, PRF_SECRET, PRF_SEED};
        assert_eq!(prf(&hex(PRF_SECRET), "test label", &hex(PRF_SEED), 100), hex(PRF_OUT));
        assert_eq!(prf(&hex(PRF_SECRET), "test label", &hex(PRF_SEED), 12), hex(PRF_OUT)[..12]);
    }
}
