//! Encrypted PDFs (ISO 32000-1, 7.6; ISO 32000-2's revision 6): the
//! standard security handler, opened with the empty user password (most
//! encrypted PDFs only use it to set permissions). RC4 (revisions 2-4),
//! AES-128 (crypt filter AESV2) and AES-256 (revisions 5 and 6, AESV3).

use alloc::vec::Vec;

use genesis_tls::aead::{Aes128, Aes256};
use genesis_tls::sha2::{Hash, Sha256};

use crate::object::{Dict, Object};

/// The 32 bytes a password is padded with.
const PAD: [u8; 32] = [
    0x28, 0xBF, 0x4E, 0x5E, 0x4E, 0x75, 0x8A, 0x41, 0x64, 0x00, 0x4E, 0x56, 0xFF, 0xFA, 0x01, 0x08, 0x2E, 0x2E, 0x00, 0xB6, 0xD0, 0x68, 0x3E, 0x80, 0x2F, 0x0C, 0xA9, 0xFE, 0x64, 0x53, 0x69, 0x7A,
];

#[derive(Clone, Copy, Debug, PartialEq)]
enum Method {
    Rc4,
    Aes128,
    Aes256,
    None,
}

pub struct Crypt {
    key: Vec<u8>,
    strings: Method,
    streams: Method,
    revision: i64,
}

/// MD5 (RFC 1321).
pub fn md5(data: &[u8]) -> [u8; 16] {
    const S: [u32; 64] = [7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22, 5, 9, 14, 20, 5, 9, 14, 20, 5, 9, 14, 20, 5, 9, 14, 20, 4, 11, 16, 23, 4, 11, 16, 23, 4, 11, 16, 23, 4, 11, 16, 23, 6, 10, 15, 21, 6, 10, 15, 21, 6, 10, 15, 21, 6, 10, 15, 21];
    // floor(abs(sin(i + 1)) * 2^32), as RFC 1321 lists them.
    const K: [u32; 64] = [
        0xd76aa478, 0xe8c7b756, 0x242070db, 0xc1bdceee, 0xf57c0faf, 0x4787c62a, 0xa8304613, 0xfd469501, 0x698098d8, 0x8b44f7af, 0xffff5bb1, 0x895cd7be, 0x6b901122, 0xfd987193, 0xa679438e, 0x49b40821, 0xf61e2562, 0xc040b340, 0x265e5a51, 0xe9b6c7aa, 0xd62f105d, 0x02441453, 0xd8a1e681,
        0xe7d3fbc8, 0x21e1cde6, 0xc33707d6, 0xf4d50d87, 0x455a14ed, 0xa9e3e905, 0xfcefa3f8, 0x676f02d9, 0x8d2a4c8a, 0xfffa3942, 0x8771f681, 0x6d9d6122, 0xfde5380c, 0xa4beea44, 0x4bdecfa9, 0xf6bb4b60, 0xbebfbc70, 0x289b7ec6, 0xeaa127fa, 0xd4ef3085, 0x04881d05, 0xd9d4d039, 0xe6db99e5,
        0x1fa27cf8, 0xc4ac5665, 0xf4292244, 0x432aff97, 0xab9423a7, 0xfc93a039, 0x655b59c3, 0x8f0ccc92, 0xffeff47d, 0x85845dd1, 0x6fa87e4f, 0xfe2ce6e0, 0xa3014314, 0x4e0811a1, 0xf7537e82, 0xbd3af235, 0x2ad7d2bb, 0xeb86d391,
    ];
    let mut message = data.to_vec();
    message.push(0x80);
    while message.len() % 64 != 56 {
        message.push(0);
    }
    message.extend_from_slice(&((data.len() as u64).wrapping_mul(8)).to_le_bytes());
    let mut h: [u32; 4] = [0x67452301, 0xefcdab89, 0x98badcfe, 0x10325476];
    for chunk in message.chunks(64) {
        let m: [u32; 16] = core::array::from_fn(|i| u32::from_le_bytes(chunk[4 * i..4 * i + 4].try_into().unwrap()));
        let [mut a, mut b, mut c, mut d] = h;
        for i in 0..64 {
            let (f, g) = match i / 16 {
                0 => ((b & c) | (!b & d), i),
                1 => ((d & b) | (!d & c), (5 * i + 1) % 16),
                2 => (b ^ c ^ d, (3 * i + 5) % 16),
                _ => (c ^ (b | !d), (7 * i) % 16),
            };
            let f = f.wrapping_add(a).wrapping_add(K[i]).wrapping_add(m[g]);
            a = d;
            d = c;
            c = b;
            b = b.wrapping_add(f.rotate_left(S[i]));
        }
        for (x, y) in h.iter_mut().zip([a, b, c, d]) {
            *x = x.wrapping_add(y);
        }
    }
    let mut out = [0u8; 16];
    for (i, word) in h.iter().enumerate() {
        out[4 * i..4 * i + 4].copy_from_slice(&word.to_le_bytes());
    }
    out
}

/// RC4 (its own inverse).
pub fn rc4(key: &[u8], data: &[u8]) -> Vec<u8> {
    let mut s: [u8; 256] = core::array::from_fn(|i| i as u8);
    let mut j = 0u8;
    for i in 0..256 {
        j = j.wrapping_add(s[i]).wrapping_add(key[i % key.len()]);
        s.swap(i, j as usize);
    }
    let (mut i, mut j) = (0u8, 0u8);
    data.iter()
        .map(|&b| {
            i = i.wrapping_add(1);
            j = j.wrapping_add(s[i as usize]);
            s.swap(i as usize, j as usize);
            b ^ s[s[i as usize].wrapping_add(s[j as usize]) as usize]
        })
        .collect()
}

fn aes128_cbc_decrypt(key: &[u8], data: &[u8]) -> Vec<u8> {
    let Ok(key) = <[u8; 16]>::try_from(&key[..16.min(key.len())]) else { return Vec::new() };
    cbc_decrypt(data, |b| Aes128::new(&key).decrypt(b))
}

fn aes256_cbc_decrypt(key: &[u8], data: &[u8]) -> Vec<u8> {
    let Ok(key) = <[u8; 32]>::try_from(key) else { return Vec::new() };
    let aes = Aes256::new(&key);
    cbc_decrypt(data, |b| aes.decrypt(b))
}

/// CBC: the first 16 bytes are the IV; PKCS#5 padding is taken off.
fn cbc_decrypt(data: &[u8], mut decrypt: impl FnMut(&mut [u8; 16])) -> Vec<u8> {
    if data.len() < 32 || !data.len().is_multiple_of(16) {
        return Vec::new();
    }
    let mut previous: [u8; 16] = data[..16].try_into().unwrap();
    let mut out = Vec::with_capacity(data.len() - 16);
    for chunk in data[16..].as_chunks::<16>().0 {
        let mut block = *chunk;
        decrypt(&mut block);
        for (b, p) in block.iter_mut().zip(previous) {
            *b ^= p;
        }
        out.extend_from_slice(&block);
        previous = *chunk;
    }
    let pad = *out.last().unwrap_or(&0) as usize;
    if (1..=16).contains(&pad) && out.len() >= pad {
        out.truncate(out.len() - pad);
    }
    out
}

/// AES-128-CBC encryption without padding (revision 6's hash).
fn aes128_cbc_encrypt(key: &[u8; 16], iv: &[u8; 16], data: &[u8]) -> Vec<u8> {
    let aes = Aes128::new(key);
    let mut previous = *iv;
    let mut out = Vec::with_capacity(data.len());
    for chunk in data.as_chunks::<16>().0 {
        let mut block = *chunk;
        for (b, p) in block.iter_mut().zip(previous) {
            *b ^= p;
        }
        aes.encrypt(&mut block);
        out.extend_from_slice(&block);
        previous = block;
    }
    out
}

/// ISO 32000-2's algorithm 2.B: revision 6's hash of a password with a
/// salt (and, for the owner, the user's key).
fn hash_r6(password: &[u8], salt: &[u8], user: &[u8]) -> Vec<u8> {
    let mut k = Sha256::digest(&[password, salt, user].concat()).to_vec();
    let mut round = 0;
    loop {
        let k1: Vec<u8> = [password, &k, user].concat().repeat(64);
        let e = aes128_cbc_encrypt(k[..16].try_into().unwrap(), k[16..32].try_into().unwrap(), &k1);
        let sum: u32 = e[..16].iter().map(|&b| b as u32).sum();
        k = match sum % 3 {
            0 => Hash::Sha256.digest(&e),
            1 => Hash::Sha384.digest(&e),
            _ => Hash::Sha512.digest(&e),
        };
        round += 1;
        if round >= 64 && (*e.last().unwrap() as u32) <= round - 32 {
            break;
        }
    }
    k.truncate(32);
    k
}

fn method(name: Option<&[u8]>) -> Method {
    match name {
        Some(b"V2") => Method::Rc4,
        Some(b"AESV2") => Method::Aes128,
        Some(b"AESV3") => Method::Aes256,
        Some(b"None") => Method::None,
        _ => Method::Rc4,
    }
}

impl Crypt {
    /// The handler for `encrypt` (the Encrypt dictionary), with the empty
    /// user password, or why it can't be opened.
    pub fn new(encrypt: &Dict, id: &[u8]) -> Result<Crypt, &'static str> {
        let get = |k: &[u8]| encrypt.get(k);
        if get(b"Filter").and_then(Object::as_name) != Some(b"Standard") {
            return Err("it's encrypted in a way Genesis can't open yet");
        }
        let int = |k: &[u8], d: i64| get(k).and_then(Object::as_i64).unwrap_or(d);
        let bytes = |k: &[u8]| get(k).and_then(Object::as_bytes).unwrap_or(&[]).to_vec();
        let (version, revision) = (int(b"V", 0), int(b"R", 2));
        let (o, u) = (bytes(b"O"), bytes(b"U"));
        let p = int(b"P", 0) as i32;
        let encrypt_metadata = get(b"EncryptMetadata") != Some(&Object::Bool(false));
        // Which method strings and streams use (V4 and V5: by crypt filter).
        let (strings, streams) = if version >= 4 {
            let filters = get(b"CF").and_then(Object::as_dict);
            let filter = |key: &[u8]| -> Method {
                let name = get(key).and_then(Object::as_name).unwrap_or(b"Identity");
                if name == b"Identity" {
                    return Method::None;
                }
                method(filters.and_then(|f| f.get(name)).and_then(Object::as_dict).and_then(|d| d.get(b"CFM")).and_then(Object::as_name))
            };
            (filter(b"StrF"), filter(b"StmF"))
        } else {
            (Method::Rc4, Method::Rc4)
        };
        if revision >= 5 {
            // AES-256: the file key is UE, decrypted with the password's hash.
            if u.len() < 48 {
                return Err("its encryption is damaged");
            }
            let hash = |salt: &[u8]| if revision == 5 { Sha256::digest(salt).to_vec() } else { hash_r6(b"", salt, b"") };
            if hash(&u[32..40]) != u[..32] {
                return Err("it needs a password to open, which Genesis can't ask for yet");
            }
            let ue = bytes(b"UE");
            let key_key: [u8; 32] = hash(&u[40..48]).try_into().map_err(|_| "its encryption is damaged")?;
            if ue.len() != 32 {
                return Err("its encryption is damaged");
            }
            // UE is two blocks of CBC with a zero IV and no padding.
            let aes = Aes256::new(&key_key);
            let mut previous = [0u8; 16];
            let mut key = Vec::with_capacity(32);
            for chunk in ue.as_chunks::<16>().0 {
                let mut block = *chunk;
                aes.decrypt(&mut block);
                key.extend(block.iter().zip(previous).map(|(b, p)| b ^ p));
                previous = *chunk;
            }
            return Ok(Crypt { key, strings, streams, revision });
        }
        // Revisions 2 to 4: an MD5 of the padded password, O, P and the ID.
        let length = if revision == 2 { 5 } else { (int(b"Length", 40) / 8).clamp(5, 16) as usize };
        let mut input = PAD.to_vec();
        input.extend_from_slice(&o[..o.len().min(32)]);
        input.extend_from_slice(&p.to_le_bytes());
        input.extend_from_slice(id);
        if revision >= 4 && !encrypt_metadata {
            input.extend_from_slice(&[0xFF; 4]);
        }
        let mut key = md5(&input).to_vec();
        if revision >= 3 {
            for _ in 0..50 {
                key = md5(&key[..length]).to_vec();
            }
        }
        key.truncate(length);
        // Is the user password really empty?
        let check = if revision == 2 {
            rc4(&key, &PAD) == u[..u.len().min(32)]
        } else {
            let mut x = rc4(&key, &md5(&[&PAD[..], id].concat()));
            for i in 1..20u8 {
                let k: Vec<u8> = key.iter().map(|b| b ^ i).collect();
                x = rc4(&k, &x);
            }
            u.len() >= 16 && x[..16] == u[..16]
        };
        if !check {
            return Err("it needs a password to open, which Genesis can't ask for yet");
        }
        Ok(Crypt { key, strings, streams, revision })
    }

    /// The key for object `number` (generation `generation`).
    fn object_key(&self, number: u32, generation: u16, aes: bool) -> Vec<u8> {
        if self.revision >= 5 {
            return self.key.clone();
        }
        let mut input = self.key.clone();
        input.extend_from_slice(&number.to_le_bytes()[..3]);
        input.extend_from_slice(&generation.to_le_bytes());
        if aes {
            input.extend_from_slice(b"sAlT");
        }
        let mut key = md5(&input).to_vec();
        key.truncate((self.key.len() + 5).min(16));
        key
    }

    fn decrypt(&self, method: Method, number: u32, generation: u16, data: &[u8]) -> Vec<u8> {
        match method {
            Method::None => data.to_vec(),
            Method::Rc4 => rc4(&self.object_key(number, generation, false), data),
            Method::Aes128 => aes128_cbc_decrypt(&self.object_key(number, generation, true), data),
            Method::Aes256 => aes256_cbc_decrypt(&self.key, data),
        }
    }

    pub fn decrypt_string(&self, number: u32, generation: u16, data: &[u8]) -> Vec<u8> {
        self.decrypt(self.strings, number, generation, data)
    }

    pub fn decrypt_stream(&self, number: u32, generation: u16, data: &[u8]) -> Vec<u8> {
        self.decrypt(self.streams, number, generation, data)
    }

    /// Every string in `object` decrypted (not a stream's data).
    pub fn decrypt_strings(&self, number: u32, generation: u16, object: &mut Object) {
        match object {
            Object::String(s) => *s = self.decrypt_string(number, generation, s),
            Object::Array(items) => items.iter_mut().for_each(|o| self.decrypt_strings(number, generation, o)),
            Object::Dict(d) => d.0.iter_mut().for_each(|(_, o)| self.decrypt_strings(number, generation, o)),
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn md5_vectors() {
        let hex = |d: [u8; 16]| d.iter().map(|b| alloc::format!("{b:02x}")).collect::<alloc::string::String>();
        assert_eq!(hex(md5(b"")), "d41d8cd98f00b204e9800998ecf8427e");
        assert_eq!(hex(md5(b"abc")), "900150983cd24fb0d6963f7d28e17f72");
        assert_eq!(hex(md5(b"12345678901234567890123456789012345678901234567890123456789012345678901234567890")), "57edf4a22be3c955ac49da2e2107b67a");
    }

    #[test]
    fn rc4_vector() {
        // RFC 6229's first key, the first bytes of its keystream.
        let out = rc4(&[1, 2, 3, 4, 5], &[0; 8]);
        assert_eq!(out, [0xb2, 0x39, 0x63, 0x05, 0xf0, 0x3d, 0xc0, 0x27]);
    }
}
