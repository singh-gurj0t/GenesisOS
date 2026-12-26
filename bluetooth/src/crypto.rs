//! The key functions of LE Secure Connections (Core 5.4, volume 3, part H,
//! 2.2): AES-CMAC (RFC 4493) and what's made of it, and the P-256 key
//! exchange, which is `tls`'s. Everything's most significant byte first
//! here, as the specification writes it; packets have it the other way
//! round.

use alloc::vec::Vec;

use genesis_tls::aead::Aes128;
use genesis_tls::ecdsa::{self, Curve};

/// An address as the key functions take it: its kind (1 for random), then
/// the address.
pub type FullAddress = [u8; 7];

/// AES-CMAC of `message`.
pub fn aes_cmac(key: &[u8; 16], message: &[u8]) -> [u8; 16] {
    let aes = Aes128::new(key);
    // The last block is mixed with a key of its own, made by doubling in
    // GF(2^128): once if it's whole, twice if it had to be filled up.
    let double = |block: [u8; 16]| {
        let value = u128::from_be_bytes(block);
        (value << 1 ^ if value >> 127 != 0 { 0x87 } else { 0 }).to_be_bytes()
    };
    let mut zero = [0u8; 16];
    aes.encrypt(&mut zero);
    let mut last_key = double(zero);
    let whole = !message.is_empty() && message.len().is_multiple_of(16);
    let split = if whole { message.len() - 16 } else { message.len() / 16 * 16 };
    let mut last = [0u8; 16];
    last[..message.len() - split].copy_from_slice(&message[split..]);
    if !whole {
        last[message.len() - split] = 0x80;
        last_key = double(last_key);
    }
    let mut state = [0u8; 16];
    let mix = |state: &mut [u8; 16], block: &[u8]| state.iter_mut().zip(block).for_each(|(s, b)| *s ^= b);
    for block in message[..split].chunks(16) {
        mix(&mut state, block);
        aes.encrypt(&mut state);
    }
    mix(&mut state, &last);
    mix(&mut state, &last_key);
    aes.encrypt(&mut state);
    state
}

/// What each side promises its random number with: `u` and `v` are the x
/// coordinates of the public keys (the promising side's first), `z` a bit
/// of the passkey (0 when there's none).
pub fn f4(u: &[u8; 32], v: &[u8; 32], x: &[u8; 16], z: u8) -> [u8; 16] {
    aes_cmac(x, &[&u[..], v, &[z]].concat())
}

/// The keys: one for the last check, and the long-term key; from the shared
/// secret, both random numbers and both addresses (the central's first).
pub fn f5(secret: &[u8; 32], n1: &[u8; 16], n2: &[u8; 16], a1: &FullAddress, a2: &FullAddress) -> ([u8; 16], [u8; 16]) {
    const SALT: [u8; 16] = [0x6C, 0x88, 0x83, 0x91, 0xAA, 0xF5, 0xA5, 0x38, 0x60, 0x37, 0x0B, 0xDB, 0x5A, 0x60, 0x83, 0xBE];
    let t = aes_cmac(&SALT, secret);
    // A counter, "btle", all of it, and how many bits are made (256).
    let key = |counter: u8| aes_cmac(&t, &[&[counter][..], b"btle", n1, n2, a1, a2, &[0x01, 0x00]].concat());
    (key(0), key(1))
}

/// The last check: that both saw the same exchange. `io` is what the
/// checking side said it can do (its authentication requirements, its
/// out-of-band flag, its input and output).
pub fn f6(key: &[u8; 16], n1: &[u8; 16], n2: &[u8; 16], r: &[u8; 16], io: [u8; 3], a1: &FullAddress, a2: &FullAddress) -> [u8; 16] {
    aes_cmac(key, &[&n1[..], n2, r, &io, a1, a2].concat())
}

/// The number both sides show, six digits of it.
pub fn g2(u: &[u8; 32], v: &[u8; 32], x: &[u8; 16], y: &[u8; 16]) -> u32 {
    let made = aes_cmac(x, &[&u[..], v, y].concat());
    u32::from_be_bytes([made[12], made[13], made[14], made[15]]) % 1_000_000
}

/// The part of a private address made from the rest of it: how a device
/// that changes its address is known again by its identity key.
pub fn ah(key: &[u8; 16], random: [u8; 3]) -> [u8; 3] {
    let mut block = [0u8; 16];
    block[13..].copy_from_slice(&random);
    Aes128::new(key).encrypt(&mut block);
    [block[13], block[14], block[15]]
}

/// Whether two values are the same, in a time that doesn't say where they
/// differ.
pub fn same(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0, |all, (x, y)| all | (x ^ y)) == 0
}

/// A key pair for one pairing.
pub struct KeyPair {
    secret: [u8; 32],
    /// x, then y.
    pub public: [u8; 64],
}

impl KeyPair {
    pub fn new(random: &mut dyn FnMut(&mut [u8])) -> KeyPair {
        loop {
            // (All but one in 2^32 make a key.)
            let mut secret = [0u8; 32];
            random(&mut secret);
            if let Some(pair) = KeyPair::from_secret(secret) {
                return pair;
            }
        }
    }

    pub fn from_secret(secret: [u8; 32]) -> Option<KeyPair> {
        let point = ecdsa::ecdh_public_key(Curve::P256, &secret)?;
        Some(KeyPair { secret, public: point.get(1..)?.try_into().ok()? })
    }

    /// The secret shared with whoever has the private half of `theirs`;
    /// `None` if that isn't a point on the curve (sending one that isn't is
    /// a way to find a key out: CVE-2018-5383).
    pub fn shared(&self, theirs: &[u8; 64]) -> Option<[u8; 32]> {
        let point: Vec<u8> = [&[4u8][..], theirs].concat();
        ecdsa::ecdh_shared_secret(Curve::P256, &self.secret, &point)?.try_into().ok()
    }
}

/// The x coordinate of a public key.
pub fn x_of(public: &[u8; 64]) -> [u8; 32] {
    core::array::from_fn(|i| public[i])
}

/// The public half of the specification's debug key: its private half is
/// printed there, so nothing exchanged with it is secret.
pub const DEBUG_X: [u8; 32] = [
    0x20, 0xB0, 0x03, 0xD2, 0xF2, 0x97, 0xBE, 0x2C, 0x5E, 0x2C, 0x83, 0xA7, 0xE9, 0xF9, 0xA5, 0xB9, 0xEF, 0xF4, 0x91, 0x11, 0xAC, 0xF4, 0xFD, 0xDB,
    0xCC, 0x03, 0x01, 0x48, 0x0E, 0x35, 0x9D, 0xE6,
];

/// A value's bytes the other way round: as packets have them, or back.
pub fn reversed<const N: usize>(bytes: &[u8; N]) -> [u8; N] {
    core::array::from_fn(|i| bytes[N - 1 - i])
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hex<const N: usize>(text: &str) -> [u8; N] {
        let digits: Vec<u8> = text.chars().filter_map(|c| c.to_digit(16)).map(|d| d as u8).collect();
        assert_eq!(digits.len(), 2 * N);
        core::array::from_fn(|i| digits[2 * i] << 4 | digits[2 * i + 1])
    }

    #[test]
    fn aes_cmac_as_in_rfc_4493() {
        // Section 4's four examples.
        let key = hex("2b7e1516 28aed2a6 abf71588 09cf4f3c");
        let message: [u8; 64] = hex(
            "6bc1bee2 2e409f96 e93d7e11 7393172a ae2d8a57 1e03ac9c 9eb76fac 45af8e51
             30c81c46 a35ce411 e5fbc119 1a0a52ef f69f2445 df4f9b17 ad2b417b e66c3710",
        );
        assert_eq!(aes_cmac(&key, &[]), hex("bb1d6929 e9593728 7fa37d12 9b756746"));
        assert_eq!(aes_cmac(&key, &message[..16]), hex("070a16b4 6b4d4144 f79bdd9d d04a287c"));
        assert_eq!(aes_cmac(&key, &message[..40]), hex("dfa66747 de9ae630 30ca3261 1497c827"));
        assert_eq!(aes_cmac(&key, &message), hex("51f0bebf 7e3b9d92 fc497417 79363cfe"));
    }

    // The specification's sample data (volume 3, part H, appendix D; its
    // keys from volume 2, part G, 7.1.2).
    const U: &str = "20b003d2f297be2c5e2c83a7e9f9a5b9eff49111acf4fddbcc0301480e359de6";
    const V: &str = "55188b3d32f6bb9a900afcfbeed4e72a59cb9ac2f19d7cfb6b4fdd49f47fc5fd";
    const N1: &str = "d5cb8454d177733effffb2ec712baeab";
    const N2: &str = "a6e8e7cc25a75f6e216583f7ff3dc4cf";
    const A1: &str = "0056123737bfce";
    const A2: &str = "00a713702dcfc1";
    const SECRET: &str = "ec0234a357c8ad05341010a60a397d9b99796b13b4f866f1868d34f373bfa698";

    #[test]
    fn the_key_functions_as_in_the_specification() {
        assert_eq!(f4(&hex(U), &hex(V), &hex(N1), 0), hex("f2c916f107a9bd1cf1eda1bea974872d"));
        let (check, long_term) = f5(&hex(SECRET), &hex(N1), &hex(N2), &hex(A1), &hex(A2));
        assert_eq!(long_term, hex("6986791169d7cd23980522b594750a38"));
        assert_eq!(check, hex("2965f176a1084a02fd3f6a20ce636e20"));
        let r = hex("12a3343bb453bb5408da42d20c2d0fc8");
        assert_eq!(f6(&check, &hex(N1), &hex(N2), &r, [0x01, 0x01, 0x02], &hex(A1), &hex(A2)), hex("e3c473989cd0e8c5d26c0b09da958f61"));
        assert_eq!(g2(&hex(U), &hex(V), &hex(N1), &hex(N2)), 0x2F9E_D5BA % 1_000_000);
        assert_eq!(ah(&hex("ec0234a357c8ad05341010a60a397d9b"), hex("708194")), hex("0dfbaa"));
    }

    #[test]
    fn the_key_exchange_as_in_the_specification() {
        let a = KeyPair::from_secret(hex("3f49f6d4a3c55f3874c9b3e3d2103f504aff607beb40b7995899b8a6cd3c1abd")).unwrap();
        let b = KeyPair::from_secret(hex("55188b3d32f6bb9a900afcfbeed4e72a59cb9ac2f19d7cfb6b4fdd49f47fc5fd")).unwrap();
        assert_eq!(x_of(&a.public), hex(U));
        assert_eq!(x_of(&a.public), DEBUG_X);
        assert_eq!(a.public[32..], hex::<32>("dc809c49652aeb6d63329abf5a52155c766345c28fed3024741c8ed01589d28b"));
        assert_eq!(x_of(&b.public), hex("1ea1f0f01faf1d9609592284f19e4c0047b58afd8615a69f559077b22faaa190"));
        assert_eq!(b.public[32..], hex::<32>("4c55f33e429dad377356703a9ab85160472d1130e28e36765f89aff915b1214a"));
        assert_eq!(a.shared(&b.public).unwrap(), hex(SECRET));
        assert_eq!(b.shared(&a.public).unwrap(), hex(SECRET));
        // A point that isn't on the curve: one bit of y changed; y all 0,
        // as the attack that found this out used.
        let mut off = b.public;
        off[63] ^= 1;
        assert_eq!(a.shared(&off), None);
        off[32..].fill(0);
        assert_eq!(a.shared(&off), None);
        assert_eq!(a.shared(&[0; 64]), None);
    }
}
