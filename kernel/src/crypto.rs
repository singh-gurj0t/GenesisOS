//! Hashing, for passwords: SHA-256 (FIPS 180-4), HMAC-SHA256 (RFC 2104)
//! and PBKDF2 (RFC 8018), which runs HMAC hundreds of thousands of times so
//! that guessing passwords against a stolen hash is slow. PBKDF2 is
//! `genesis_tls::pbkdf2`, with the processor's SHA instructions when it has
//! them and they pass the self-test: about five times faster, so signing in
//! takes a blink rather than most of a second.

use core::sync::atomic::{AtomicBool, Ordering::Relaxed};

use genesis_tls::pbkdf2::Pbkdf2;

use crate::cpu;

const K: [u32; 64] = [
    0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5, 0xd807aa98, 0x12835b01,
    0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc,
    0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147,
    0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85,
    0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070, 0x19a4c116, 0x1e376c08,
    0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3, 0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208,
    0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
];
const START: [u32; 8] = [0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab, 0x5be0cd19];

/// A SHA-256 hash in progress.
#[derive(Clone)]
pub struct Sha256 {
    state: [u32; 8],
    block: [u8; 64],
    filled: usize,
    length: u64,
}

impl Sha256 {
    pub fn new() -> Sha256 {
        Sha256 { state: START, block: [0; 64], filled: 0, length: 0 }
    }

    pub fn update(&mut self, mut data: &[u8]) {
        self.length += data.len() as u64;
        while !data.is_empty() {
            let take = (64 - self.filled).min(data.len());
            self.block[self.filled..self.filled + take].copy_from_slice(&data[..take]);
            self.filled += take;
            data = &data[take..];
            if self.filled == 64 {
                compress(&mut self.state, &self.block);
                self.filled = 0;
            }
        }
    }

    pub fn finish(mut self) -> [u8; 32] {
        let bits = self.length * 8;
        self.update(&[0x80]);
        while self.filled != 56 {
            self.update(&[0]);
        }
        self.update(&bits.to_be_bytes());
        let mut out = [0; 32];
        for (chunk, word) in out.chunks_mut(4).zip(self.state) {
            chunk.copy_from_slice(&word.to_be_bytes());
        }
        out
    }
}

fn compress(state: &mut [u32; 8], block: &[u8; 64]) {
    let mut w = [0u32; 64];
    for (i, chunk) in block.chunks(4).enumerate() {
        w[i] = u32::from_be_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]);
    }
    for i in 16..64 {
        let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
        let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
        w[i] = w[i - 16].wrapping_add(s0).wrapping_add(w[i - 7]).wrapping_add(s1);
    }
    let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut h] = *state;
    for i in 0..64 {
        let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
        let choose = (e & f) ^ (!e & g);
        let t1 = h.wrapping_add(s1).wrapping_add(choose).wrapping_add(K[i]).wrapping_add(w[i]);
        let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
        let majority = (a & b) ^ (a & c) ^ (b & c);
        let t2 = s0.wrapping_add(majority);
        (h, g, f, e, d, c, b, a) = (g, f, e, d.wrapping_add(t1), c, b, a, t1.wrapping_add(t2));
    }
    for (word, add) in state.iter_mut().zip([a, b, c, d, e, f, g, h]) {
        *word = word.wrapping_add(add);
    }
}

pub fn sha256(data: &[u8]) -> [u8; 32] {
    let mut hash = Sha256::new();
    hash.update(data);
    hash.finish()
}

/// HMAC-SHA256 with a key, set up once and used many times.
#[derive(Clone)]
struct Hmac {
    inner: Sha256,
    outer: Sha256,
}

impl Hmac {
    fn new(key: &[u8]) -> Hmac {
        let mut block = [0u8; 64];
        if key.len() > 64 {
            block[..32].copy_from_slice(&sha256(key));
        } else {
            block[..key.len()].copy_from_slice(key);
        }
        let (mut inner, mut outer) = (Sha256::new(), Sha256::new());
        inner.update(&block.map(|b| b ^ 0x36));
        outer.update(&block.map(|b| b ^ 0x5c));
        Hmac { inner, outer }
    }

    fn mac(&self, parts: &[&[u8]]) -> [u8; 32] {
        let mut inner = self.inner.clone();
        for part in parts {
            inner.update(part);
        }
        let mut outer = self.outer.clone();
        outer.update(&inner.finish());
        outer.finish()
    }
}

/// HMAC-SHA256 of `data` with `key`.
pub fn hmac_sha256(key: &[u8], data: &[u8]) -> [u8; 32] {
    Hmac::new(key).mac(&[data])
}

/// Bytes as lowercase hex.
pub fn to_hex(bytes: &[u8]) -> alloc::string::String {
    bytes.iter().map(|b| alloc::format!("{b:02x}")).collect()
}

/// Hex into `out`, which it must fill exactly.
pub fn from_hex(text: &str, out: &mut [u8]) -> Option<()> {
    let digits: alloc::vec::Vec<u8> = text.bytes().map(|c| (c as char).to_digit(16).map(|d| d as u8)).collect::<Option<_>>()?;
    if digits.len() != out.len() * 2 {
        return None;
    }
    for (byte, pair) in out.iter_mut().zip(digits.chunks(2)) {
        *byte = pair[0] << 4 | pair[1];
    }
    Some(())
}

/// Whether PBKDF2 uses the processor's SHA instructions: it has them, and
/// they gave the same answers as plain Rust in `self_test`.
static SHA_INSTRUCTIONS: AtomicBool = AtomicBool::new(false);

/// Rounds done at a time with the SHA instructions, with interrupts off
/// (about 30 microseconds).
const STEP: u32 = 256;

/// PBKDF2-HMAC-SHA256, one 32-byte block.
pub fn pbkdf2(password: &[u8], salt: &[u8], rounds: u32) -> [u8; 32] {
    pbkdf2_with(password, salt, rounds, SHA_INSTRUCTIONS.load(Relaxed))
}

fn pbkdf2_with(password: &[u8], salt: &[u8], rounds: u32, sha_instructions: bool) -> [u8; 32] {
    let mut work = Pbkdf2::new(password, salt, rounds);
    if sha_instructions {
        // SAFETY: the processor has them (`has_sha_instructions`), and every
        // core turns SSE on before it runs any threads
        // (`vectors::enable_this_cpu`). The kernel itself keeps nothing in
        // the vector registers, so each step runs with interrupts off:
        // nothing else runs on this core until it's done, a program
        // thread's own registers (in a system call) are saved around it,
        // and it leaves them zeroed.
        while !crate::vectors::with_registers(|| unsafe { work.run_ni(STEP) }) {}
    } else {
        work.run(u32::MAX);
    }
    work.result()
}

/// Whether the processor has SHA instructions, and SSSE3 and SSE4.1, which
/// the routine for them uses too.
fn has_sha_instructions() -> bool {
    if cpu::cpuid(0).0 < 7 {
        return false;
    }
    let features = cpu::cpuid(1).2;
    let extended = cpu::cpuid(7).1;
    features & (1 << 9) != 0 && features & (1 << 19) != 0 && extended & (1 << 29) != 0
}

/// Whether PBKDF2 is using the processor's SHA instructions.
pub fn uses_sha_instructions() -> bool {
    SHA_INSTRUCTIONS.load(Relaxed)
}

/// Compares two hashes in the same time whatever they hold, so timing
/// gives nothing away.
pub fn same(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |diff, (x, y)| diff | (x ^ y)) == 0
}

/// Checks the hashing against published test vectors.
pub fn self_test() -> bool {
    let abc = [
        0xba, 0x78, 0x16, 0xbf, 0x8f, 0x01, 0xcf, 0xea, 0x41, 0x41, 0x40, 0xde, 0x5d, 0xae, 0x22, 0x23, 0xb0, 0x03, 0x61, 0xa3,
        0x96, 0x17, 0x7a, 0x9c, 0xb4, 0x10, 0xff, 0x61, 0xf2, 0x00, 0x15, 0xad,
    ];
    // PBKDF2-HMAC-SHA256("password", "salt", 2 rounds).
    let two_rounds = [
        0xae, 0x4d, 0x0c, 0x95, 0xaf, 0x6b, 0x46, 0xd3, 0x2d, 0x0a, 0xdf, 0xf9, 0x28, 0xf0, 0x6d, 0xd0, 0x2a, 0x30, 0x3f, 0x8e,
        0xf3, 0xc2, 0x51, 0xdf, 0xd6, 0xe2, 0xd8, 0x5a, 0x95, 0x47, 0x4c, 0x43,
    ];
    let plain = sha256(b"abc") == abc && pbkdf2_with(b"password", b"salt", 2, false) == two_rounds;
    // The SHA instructions are used only if they agree with plain Rust (a
    // wrong answer would lock everyone out).
    if plain && has_sha_instructions() {
        let salt = b"0123456789abcdef";
        let agree = pbkdf2_with(b"password", b"salt", 2, true) == two_rounds
            && pbkdf2_with(b"Genesis", salt, 1000, true) == pbkdf2_with(b"Genesis", salt, 1000, false);
        SHA_INSTRUCTIONS.store(agree, Relaxed);
    }
    plain
}