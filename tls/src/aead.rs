//! The two ways TLS 1.3 records are encrypted here: AES-128-GCM (NIST SP
//! 800-38D) and ChaCha20-Poly1305 (RFC 8439). Each seals a record with a
//! 16-byte tag that opening checks, so a changed record is noticed.
//!
//! The AES here uses table lookups, which can leak timing on a shared
//! machine; ChaCha20 doesn't, which is why it's offered first.

use alloc::vec::Vec;

/// The AES S-box, worked out from its definition (the inverse in GF(2^8),
/// then an affine map) rather than typed in.
const SBOX: [u8; 256] = {
    let mut table = [0u8; 256];
    let (mut p, mut q) = (1u8, 1u8);
    loop {
        // p times 3, and q divided by 3, so q is always p's inverse.
        p = p ^ (p << 1) ^ if p & 0x80 != 0 { 0x1B } else { 0 };
        q ^= q << 1;
        q ^= q << 2;
        q ^= q << 4;
        if q & 0x80 != 0 {
            q ^= 0x09;
        }
        let x = q ^ q.rotate_left(1) ^ q.rotate_left(2) ^ q.rotate_left(3) ^ q.rotate_left(4);
        table[p as usize] = x ^ 0x63;
        if p == 1 {
            break;
        }
    }
    table[0] = 0x63;
    table
};

/// The S-box backwards, for decrypting.
const INVERSE_SBOX: [u8; 256] = {
    let mut table = [0u8; 256];
    let mut i = 0;
    while i < 256 {
        table[SBOX[i] as usize] = i as u8;
        i += 1;
    }
    table
};

fn xtime(x: u8) -> u8 {
    (x << 1) ^ if x & 0x80 != 0 { 0x1B } else { 0 }
}

/// Multiplication in AES's GF(2^8).
fn multiply(mut x: u8, mut y: u8) -> u8 {
    let mut product = 0;
    while y != 0 {
        if y & 1 != 0 {
            product ^= x;
        }
        x = xtime(x);
        y >>= 1;
    }
    product
}

/// AES-128 (FIPS 197). GCM only ever encrypts with it; Wi-Fi's key wrap
/// (WPA2's group keys) decrypts too.
pub struct Aes128 {
    round_keys: [[u8; 16]; 11],
}

impl Aes128 {
    pub fn new(key: &[u8; 16]) -> Aes128 {
        let mut words = [[0u8; 4]; 44];
        for (i, word) in words.iter_mut().take(4).enumerate() {
            word.copy_from_slice(&key[4 * i..4 * i + 4]);
        }
        let mut round_constant = 1u8;
        for i in 4..44 {
            let mut t = words[i - 1];
            if i % 4 == 0 {
                t = [SBOX[t[1] as usize] ^ round_constant, SBOX[t[2] as usize], SBOX[t[3] as usize], SBOX[t[0] as usize]];
                round_constant = xtime(round_constant);
            }
            for j in 0..4 {
                words[i][j] = words[i - 4][j] ^ t[j];
            }
        }
        let mut round_keys = [[0u8; 16]; 11];
        for (round, round_key) in round_keys.iter_mut().enumerate() {
            for j in 0..4 {
                round_key[4 * j..4 * j + 4].copy_from_slice(&words[4 * round + j]);
            }
        }
        Aes128 { round_keys }
    }

    pub fn encrypt(&self, block: &mut [u8; 16]) {
        encrypt_rounds(&self.round_keys, block);
    }

    /// The inverse of [`encrypt`](Self::encrypt).
    pub fn decrypt(&self, block: &mut [u8; 16]) {
        decrypt_rounds(&self.round_keys, block);
    }
}

/// AES-256 (FIPS 197): for PDF's newest encryption.
pub struct Aes256 {
    round_keys: [[u8; 16]; 15],
}

impl Aes256 {
    pub fn new(key: &[u8; 32]) -> Aes256 {
        let mut words = [[0u8; 4]; 60];
        for (i, word) in words.iter_mut().take(8).enumerate() {
            word.copy_from_slice(&key[4 * i..4 * i + 4]);
        }
        let mut round_constant = 1u8;
        for i in 8..60 {
            let mut t = words[i - 1];
            if i % 8 == 0 {
                t = [SBOX[t[1] as usize] ^ round_constant, SBOX[t[2] as usize], SBOX[t[3] as usize], SBOX[t[0] as usize]];
                round_constant = xtime(round_constant);
            } else if i % 8 == 4 {
                t = [SBOX[t[0] as usize], SBOX[t[1] as usize], SBOX[t[2] as usize], SBOX[t[3] as usize]];
            }
            for j in 0..4 {
                words[i][j] = words[i - 8][j] ^ t[j];
            }
        }
        let mut round_keys = [[0u8; 16]; 15];
        for (round, round_key) in round_keys.iter_mut().enumerate() {
            for j in 0..4 {
                round_key[4 * j..4 * j + 4].copy_from_slice(&words[4 * round + j]);
            }
        }
        Aes256 { round_keys }
    }

    pub fn encrypt(&self, block: &mut [u8; 16]) {
        encrypt_rounds(&self.round_keys, block);
    }

    pub fn decrypt(&self, block: &mut [u8; 16]) {
        decrypt_rounds(&self.round_keys, block);
    }
}

/// AES's rounds, as many as there are round keys less one (10 or 14).
fn encrypt_rounds(round_keys: &[[u8; 16]], block: &mut [u8; 16]) {
    let rounds = round_keys.len() - 1;
    {
        let add = |block: &mut [u8; 16], key: &[u8; 16]| block.iter_mut().zip(key).for_each(|(b, k)| *b ^= k);
        add(block, &round_keys[0]);
        for round in 1..=rounds {
            // SubBytes and ShiftRows (row r turns left by r).
            let s = *block;
            for column in 0..4 {
                for row in 0..4 {
                    block[row + 4 * column] = SBOX[s[row + 4 * ((column + row) % 4)] as usize];
                }
            }
            if round < rounds {
                for column in block.chunks_mut(4) {
                    let [a0, a1, a2, a3] = [column[0], column[1], column[2], column[3]];
                    column[0] = xtime(a0) ^ xtime(a1) ^ a1 ^ a2 ^ a3;
                    column[1] = a0 ^ xtime(a1) ^ xtime(a2) ^ a2 ^ a3;
                    column[2] = a0 ^ a1 ^ xtime(a2) ^ xtime(a3) ^ a3;
                    column[3] = xtime(a0) ^ a0 ^ a1 ^ a2 ^ xtime(a3);
                }
            }
            add(block, &round_keys[round]);
        }
    }
}

fn decrypt_rounds(round_keys: &[[u8; 16]], block: &mut [u8; 16]) {
    let rounds = round_keys.len() - 1;
    {
        let add = |block: &mut [u8; 16], key: &[u8; 16]| block.iter_mut().zip(key).for_each(|(b, k)| *b ^= k);
        add(block, &round_keys[rounds]);
        for round in (0..rounds).rev() {
            // ShiftRows and SubBytes undone (row r turns right by r).
            let s = *block;
            for column in 0..4 {
                for row in 0..4 {
                    block[row + 4 * column] = INVERSE_SBOX[s[row + 4 * ((column + 4 - row) % 4)] as usize];
                }
            }
            add(block, &round_keys[round]);
            if round > 0 {
                for column in block.chunks_mut(4) {
                    let [a0, a1, a2, a3] = [column[0], column[1], column[2], column[3]];
                    column[0] = multiply(a0, 14) ^ multiply(a1, 11) ^ multiply(a2, 13) ^ multiply(a3, 9);
                    column[1] = multiply(a0, 9) ^ multiply(a1, 14) ^ multiply(a2, 11) ^ multiply(a3, 13);
                    column[2] = multiply(a0, 13) ^ multiply(a1, 9) ^ multiply(a2, 14) ^ multiply(a3, 11);
                    column[3] = multiply(a0, 11) ^ multiply(a1, 13) ^ multiply(a2, 9) ^ multiply(a3, 14);
                }
            }
        }
    }
}

/// Multiplication in GCM's GF(2^128), its bits taken most significant
/// first.
fn gf_multiply(x: u128, y: u128) -> u128 {
    let mut z = 0;
    let mut v = y;
    for i in 0..128 {
        if (x >> (127 - i)) & 1 == 1 {
            z ^= v;
        }
        v = if v & 1 == 1 { (v >> 1) ^ (0xE1 << 120) } else { v >> 1 };
    }
    z
}

fn ghash(h: u128, aad: &[u8], ciphertext: &[u8]) -> u128 {
    let mut y = 0;
    for data in [aad, ciphertext] {
        for chunk in data.chunks(16) {
            let mut block = [0u8; 16];
            block[..chunk.len()].copy_from_slice(chunk);
            y = gf_multiply(y ^ u128::from_be_bytes(block), h);
        }
    }
    let lengths = ((aad.len() as u128 * 8) << 64) | ciphertext.len() as u128 * 8;
    gf_multiply(y ^ lengths, h)
}

/// The keystream from ChaCha20 block `counter`.
pub fn chacha20_block(key: &[u8; 32], counter: u32, nonce: &[u8; 12]) -> [u8; 64] {
    let word = |bytes: &[u8]| u32::from_le_bytes(bytes.try_into().unwrap());
    let mut initial = [0u32; 16];
    initial[..4].copy_from_slice(&[0x6170_7865, 0x3320_646e, 0x7962_2d32, 0x6b20_6574]);
    for i in 0..8 {
        initial[4 + i] = word(&key[4 * i..4 * i + 4]);
    }
    initial[12] = counter;
    for i in 0..3 {
        initial[13 + i] = word(&nonce[4 * i..4 * i + 4]);
    }
    let mut s = initial;
    let quarter = |s: &mut [u32; 16], a: usize, b: usize, c: usize, d: usize| {
        s[a] = s[a].wrapping_add(s[b]);
        s[d] = (s[d] ^ s[a]).rotate_left(16);
        s[c] = s[c].wrapping_add(s[d]);
        s[b] = (s[b] ^ s[c]).rotate_left(12);
        s[a] = s[a].wrapping_add(s[b]);
        s[d] = (s[d] ^ s[a]).rotate_left(8);
        s[c] = s[c].wrapping_add(s[d]);
        s[b] = (s[b] ^ s[c]).rotate_left(7);
    };
    for _ in 0..10 {
        quarter(&mut s, 0, 4, 8, 12);
        quarter(&mut s, 1, 5, 9, 13);
        quarter(&mut s, 2, 6, 10, 14);
        quarter(&mut s, 3, 7, 11, 15);
        quarter(&mut s, 0, 5, 10, 15);
        quarter(&mut s, 1, 6, 11, 12);
        quarter(&mut s, 2, 7, 8, 13);
        quarter(&mut s, 3, 4, 9, 14);
    }
    let mut out = [0u8; 64];
    for i in 0..16 {
        out[4 * i..4 * i + 4].copy_from_slice(&s[i].wrapping_add(initial[i]).to_le_bytes());
    }
    out
}

fn chacha20_xor(key: &[u8; 32], counter: u32, nonce: &[u8; 12], data: &mut [u8]) {
    for (i, chunk) in data.chunks_mut(64).enumerate() {
        let stream = chacha20_block(key, counter.wrapping_add(i as u32), nonce);
        chunk.iter_mut().zip(stream).for_each(|(byte, s)| *byte ^= s);
    }
}

/// Poly1305 (in 26-bit limbs, as in poly1305-donna).
fn poly1305(key: &[u8; 32], message: &[u8]) -> [u8; 16] {
    let word = |bytes: &[u8]| u32::from_le_bytes(bytes[..4].try_into().unwrap());
    const MASK: u32 = 0x3ff_ffff;
    let r = [
        word(&key[0..]) & 0x3ff_ffff,
        (word(&key[3..]) >> 2) & 0x3ff_ff03,
        (word(&key[6..]) >> 4) & 0x3ff_c0ff,
        (word(&key[9..]) >> 6) & 0x3f0_3fff,
        (word(&key[12..]) >> 8) & 0x00f_ffff,
    ]
    .map(u64::from);
    let s = [r[1] * 5, r[2] * 5, r[3] * 5, r[4] * 5];
    let mut h = [0u32; 5];
    for chunk in message.chunks(16) {
        let mut block = [0u8; 17];
        block[..chunk.len()].copy_from_slice(chunk);
        block[chunk.len()] = 1;
        h[0] += word(&block[0..]) & MASK;
        h[1] += (word(&block[3..]) >> 2) & MASK;
        h[2] += (word(&block[6..]) >> 4) & MASK;
        h[3] += (word(&block[9..]) >> 6) & MASK;
        h[4] += (word(&block[12..]) >> 8) | (block[16] as u32) << 24;
        let h64 = h.map(u64::from);
        let mut d = [
            h64[0] * r[0] + h64[1] * s[3] + h64[2] * s[2] + h64[3] * s[1] + h64[4] * s[0],
            h64[0] * r[1] + h64[1] * r[0] + h64[2] * s[3] + h64[3] * s[2] + h64[4] * s[1],
            h64[0] * r[2] + h64[1] * r[1] + h64[2] * r[0] + h64[3] * s[3] + h64[4] * s[2],
            h64[0] * r[3] + h64[1] * r[2] + h64[2] * r[1] + h64[3] * r[0] + h64[4] * s[3],
            h64[0] * r[4] + h64[1] * r[3] + h64[2] * r[2] + h64[3] * r[1] + h64[4] * r[0],
        ];
        let mut carry = 0;
        for i in 0..5 {
            d[i] += carry;
            carry = d[i] >> 26;
            h[i] = (d[i] as u32) & MASK;
        }
        h[0] += carry as u32 * 5;
        let carry = h[0] >> 26;
        h[0] &= MASK;
        h[1] += carry;
    }
    // Carry all the way round, then take h - p if h is p or more.
    let mut carry = 0;
    for i in 1..5 {
        h[i] += carry;
        carry = h[i] >> 26;
        h[i] &= MASK;
    }
    h[0] += carry * 5;
    let carry = h[0] >> 26;
    h[0] &= MASK;
    h[1] += carry;
    let mut g = [0u32; 5];
    let mut carry = 5;
    for i in 0..4 {
        g[i] = h[i] + carry;
        carry = g[i] >> 26;
        g[i] &= MASK;
    }
    g[4] = h[4].wrapping_add(carry).wrapping_sub(1 << 26);
    let use_g = (g[4] >> 31).wrapping_sub(1);
    for i in 0..5 {
        h[i] = (h[i] & !use_g) | (g[i] & use_g);
    }
    let words = [h[0] | h[1] << 26, h[1] >> 6 | h[2] << 20, h[2] >> 12 | h[3] << 14, h[3] >> 18 | h[4] << 8];
    let mut out = [0u8; 16];
    let mut f = 0u64;
    for i in 0..4 {
        f = words[i] as u64 + word(&key[16 + 4 * i..]) as u64 + (f >> 32);
        out[4 * i..4 * i + 4].copy_from_slice(&(f as u32).to_le_bytes());
    }
    out
}

/// Compares in time that doesn't depend on where they differ.
fn same(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0, |difference, (x, y)| difference | (x ^ y)) == 0
}

/// A record cipher with its key.
pub enum Aead {
    Aes128Gcm(Aes128),
    ChaCha20Poly1305([u8; 32]),
}

impl Aead {
    pub const TAG: usize = 16;

    pub fn aes128_gcm(key: &[u8]) -> Aead {
        Aead::Aes128Gcm(Aes128::new(key.try_into().expect("AES-128 keys are 16 bytes")))
    }

    pub fn chacha20_poly1305(key: &[u8]) -> Aead {
        Aead::ChaCha20Poly1305(key.try_into().expect("ChaCha20 keys are 32 bytes"))
    }

    /// GCM's tag over `ciphertext`, and the counter block keystream starts
    /// after.
    fn gcm_tag(aes: &Aes128, nonce: &[u8; 12], aad: &[u8], ciphertext: &[u8]) -> [u8; 16] {
        let mut h = [0u8; 16];
        aes.encrypt(&mut h);
        let mut j0 = [0u8; 16];
        j0[..12].copy_from_slice(nonce);
        j0[15] = 1;
        aes.encrypt(&mut j0);
        (ghash(u128::from_be_bytes(h), aad, ciphertext) ^ u128::from_be_bytes(j0)).to_be_bytes()
    }

    fn gcm_xor(aes: &Aes128, nonce: &[u8; 12], data: &mut [u8]) {
        for (i, chunk) in data.chunks_mut(16).enumerate() {
            let mut block = [0u8; 16];
            block[..12].copy_from_slice(nonce);
            block[12..].copy_from_slice(&(i as u32 + 2).to_be_bytes());
            aes.encrypt(&mut block);
            chunk.iter_mut().zip(block).for_each(|(byte, k)| *byte ^= k);
        }
    }

    fn poly1305_tag(key: &[u8; 32], nonce: &[u8; 12], aad: &[u8], ciphertext: &[u8]) -> [u8; 16] {
        let one_time: [u8; 32] = chacha20_block(key, 0, nonce)[..32].try_into().unwrap();
        let mut data = Vec::with_capacity(aad.len() + ciphertext.len() + 48);
        for part in [aad, ciphertext] {
            data.extend_from_slice(part);
            data.resize(data.len().div_ceil(16) * 16, 0);
        }
        data.extend_from_slice(&(aad.len() as u64).to_le_bytes());
        data.extend_from_slice(&(ciphertext.len() as u64).to_le_bytes());
        poly1305(&one_time, &data)
    }

    /// Encrypts `plaintext`, followed by its tag.
    pub fn seal(&self, nonce: &[u8; 12], aad: &[u8], plaintext: &[u8]) -> Vec<u8> {
        // (Room for the tag from the start: appending it to a vector of
        // exactly the plaintext's size would double it, which for a big
        // file being sealed is a big allocation.)
        let mut out = Vec::with_capacity(plaintext.len() + Self::TAG);
        out.extend_from_slice(plaintext);
        let tag = match self {
            Aead::Aes128Gcm(aes) => {
                Self::gcm_xor(aes, nonce, &mut out);
                Self::gcm_tag(aes, nonce, aad, &out)
            }
            Aead::ChaCha20Poly1305(key) => {
                chacha20_xor(key, 1, nonce, &mut out);
                Self::poly1305_tag(key, nonce, aad, &out)
            }
        };
        out.extend_from_slice(&tag);
        out
    }

    /// Checks and decrypts what `seal` made; `None` if it was changed.
    pub fn open(&self, nonce: &[u8; 12], aad: &[u8], sealed: &[u8]) -> Option<Vec<u8>> {
        let (ciphertext, tag) = sealed.split_at(sealed.len().checked_sub(Self::TAG)?);
        let expected = match self {
            Aead::Aes128Gcm(aes) => Self::gcm_tag(aes, nonce, aad, ciphertext),
            Aead::ChaCha20Poly1305(key) => Self::poly1305_tag(key, nonce, aad, ciphertext),
        };
        if !same(&expected, tag) {
            return None;
        }
        let mut out = ciphertext.to_vec();
        match self {
            Aead::Aes128Gcm(aes) => Self::gcm_xor(aes, nonce, &mut out),
            Aead::ChaCha20Poly1305(key) => chacha20_xor(key, 1, nonce, &mut out),
        }
        Some(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hex;

    #[test]
    fn aes_256() {
        // FIPS-197, appendix C.3.
        let key: [u8; 32] = hex("000102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f").try_into().unwrap();
        let aes = Aes256::new(&key);
        let mut block: [u8; 16] = hex("00112233445566778899aabbccddeeff").try_into().unwrap();
        aes.encrypt(&mut block);
        assert_eq!(block.to_vec(), hex("8ea2b7ca516745bfeafc49904b496089"));
        aes.decrypt(&mut block);
        assert_eq!(block.to_vec(), hex("00112233445566778899aabbccddeeff"));
    }

    #[test]
    fn aes() {
        // FIPS-197, appendix C.1.
        let aes = Aes128::new(&hex("000102030405060708090a0b0c0d0e0f").try_into().unwrap());
        let mut block: [u8; 16] = hex("00112233445566778899aabbccddeeff").try_into().unwrap();
        aes.encrypt(&mut block);
        assert_eq!(block.to_vec(), hex("69c4e0d86a7b0430d8cdb78070b4c55a"));
        aes.decrypt(&mut block);
        assert_eq!(block.to_vec(), hex("00112233445566778899aabbccddeeff"));
        // And back, for blocks of all kinds.
        let mut seed = 7u8;
        for _ in 0..200 {
            let original: [u8; 16] = core::array::from_fn(|_| {
                seed = seed.wrapping_mul(97).wrapping_add(31);
                seed
            });
            let mut block = original;
            aes.encrypt(&mut block);
            aes.decrypt(&mut block);
            assert_eq!(block, original);
        }
    }

    #[test]
    fn aes_gcm() {
        // The GCM specification's test cases 2 and 4.
        let zero = Aead::aes128_gcm(&[0; 16]);
        let sealed = zero.seal(&[0; 12], &[], &[0; 16]);
        assert_eq!(sealed, hex("0388dace60b6a392f328c2b971b2fe78 ab6e47d42cec13bdf53a67b21257bddf"));

        let aead = Aead::aes128_gcm(&hex("feffe9928665731c6d6a8f9467308308"));
        let nonce: [u8; 12] = hex("cafebabefacedbaddecaf888").try_into().unwrap();
        let aad = hex("feedfacedeadbeeffeedfacedeadbeefabaddad2");
        let plaintext = hex(
            "d9313225f88406e5a55909c5aff5269a86a7a9531534f7da2e4c303d8a318a721c3c0c95956809532fcf0e2449a6b525b16aedf5aa0de657ba637b39",
        );
        let sealed = aead.seal(&nonce, &aad, &plaintext);
        let expected = hex(
            "42831ec2217774244b7221b784d0d49ce3aa212f2c02a4e035c17e2329aca12e21d514b25466931c7d8f6a5aac84aa051ba30b396a0aac973d58e091 5bc94fbc3221a5db94fae95ae7121a47",
        );
        assert_eq!(sealed, expected);
        assert_eq!(aead.open(&nonce, &aad, &sealed), Some(plaintext));
        let mut changed = sealed.clone();
        changed[3] ^= 1;
        assert_eq!(aead.open(&nonce, &aad, &changed), None);
    }

    #[test]
    fn chacha20_poly1305() {
        // RFC 8439, section 2.8.2.
        let aead = Aead::chacha20_poly1305(&(0x80..=0x9f).collect::<Vec<u8>>());
        let nonce: [u8; 12] = hex("070000004041424344454647").try_into().unwrap();
        let aad = hex("50515253c0c1c2c3c4c5c6c7");
        let plaintext = b"Ladies and Gentlemen of the class of '99: If I could offer you only one tip for the future, sunscreen would be it.";
        let sealed = aead.seal(&nonce, &aad, plaintext);
        let expected = hex(
            "d31a8d34648e60db7b86afbc53ef7ec2a4aded51296e08fea9e2b5a736ee62d63dbea45e8ca9671282fafb69da92728b1a71de0a9e060b2905d6a5b67ecd3b3692ddbd7f2d778b8c9803aee328091b58fab324e4fad675945585808b4831d7bc3ff4def08e4b7a9de576d26586cec64b6116 1ae10b594f09e26a7e902ecbd0600691",
        );
        assert_eq!(sealed, expected);
        assert_eq!(aead.open(&nonce, &aad, &sealed).as_deref(), Some(&plaintext[..]));
    }
}
