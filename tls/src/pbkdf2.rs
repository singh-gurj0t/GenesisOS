//! PBKDF2-HMAC-SHA256 (RFC 8018), for passwords. It runs HMAC hundreds of
//! thousands of times, so that guessing passwords against what's kept is
//! slow; checking the right one is slow too, so it's made as fast as it can
//! honestly be:
//!
//! - Every round is SHA-256 of one block, twice (HMAC's inner and outer
//!   hashes, their key blocks done once at the start), on words made
//!   directly, with nothing to copy or pad.
//! - Processors with SHA instructions (SHA-NI: Intel's since Ice Lake and
//!   Alder Lake, AMD's since Zen) do each block several times faster
//!   ([`Pbkdf2::run_ni`]); the result is the same.
//!
//! It goes in steps, so a kernel that doesn't keep threads' vector
//! registers can run each step with interrupts off.

use crate::hmac::hmac_sha256;
use crate::sha2::{K256, compress_words};

const START: [u32; 8] = [0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab, 0x5be0cd19];

/// PBKDF2-HMAC-SHA256 being worked out: one 32-byte block (all Genesis
/// needs).
pub struct Pbkdf2 {
    /// SHA-256's state after HMAC's inner and outer key blocks.
    inner: [u32; 8],
    outer: [u32; 8],
    /// The last round's HMAC, and all of them so far XORed together.
    last: [u32; 8],
    sum: [u32; 8],
    /// Rounds still to do.
    left: u32,
}

impl Pbkdf2 {
    /// Starts it, doing the first of `rounds`.
    pub fn new(password: &[u8], salt: &[u8], rounds: u32) -> Pbkdf2 {
        let mut key = [0u8; 64];
        if password.len() > 64 {
            key[..32].copy_from_slice(&crate::sha2::Sha256::digest(password));
        } else {
            key[..password.len()].copy_from_slice(password);
        }
        let after_key = |pad: u8| {
            let mut words = [0u32; 16];
            for (word, bytes) in words.iter_mut().zip(key.chunks(4)) {
                *word = u32::from_be_bytes([bytes[0] ^ pad, bytes[1] ^ pad, bytes[2] ^ pad, bytes[3] ^ pad]);
            }
            let mut state = START;
            compress_words(&mut state, &words);
            wipe(&mut words);
            state
        };
        let (inner, outer) = (after_key(0x36), after_key(0x5c));
        wipe_bytes(&mut key);
        let first = hmac_sha256(password, &[salt, &1u32.to_be_bytes()]);
        let mut last = [0u32; 8];
        for (word, bytes) in last.iter_mut().zip(first.chunks(4)) {
            *word = u32::from_be_bytes(bytes.try_into().unwrap());
        }
        Pbkdf2 { inner, outer, last, sum: last, left: rounds.saturating_sub(1) }
    }

    /// Does up to `rounds` more rounds, in plain Rust. Returns whether it's
    /// finished.
    pub fn run(&mut self, rounds: u32) -> bool {
        self.rounds(rounds, compress_words)
    }

    /// Like [`run`](Self::run), with the processor's SHA instructions.
    ///
    /// # Safety
    /// The processor must have them, and SSSE3 and SSE4.1 (CPUID leaf 7's
    /// EBX bit 29, leaf 1's ECX bits 9 and 19), with SSE turned on; and
    /// nothing else may use the vector registers on this core until it
    /// returns (it leaves them zeroed).
    #[cfg(target_arch = "x86_64")]
    pub unsafe fn run_ni(&mut self, rounds: u32) -> bool {
        self.rounds(rounds, |state, words| {
            // SAFETY: as the caller promised; the routine reads 16 words and
            // reads and writes 8, and K256 is 16-byte aligned.
            unsafe { genesis_tls_sha256_ni(state.as_mut_ptr(), words.as_ptr(), K.0.as_ptr()) }
        })
    }

    fn rounds(&mut self, rounds: u32, compress: impl Fn(&mut [u32; 8], &[u32; 16])) -> bool {
        let rounds = rounds.min(self.left);
        // The block after the key block: a 32-byte hash, padded as the
        // end of 96 bytes.
        let mut block = [0u32; 16];
        block[8] = 0x8000_0000;
        block[15] = 96 * 8;
        for _ in 0..rounds {
            block[..8].copy_from_slice(&self.last);
            let mut inner = self.inner;
            compress(&mut inner, &block);
            block[..8].copy_from_slice(&inner);
            let mut outer = self.outer;
            compress(&mut outer, &block);
            self.last = outer;
            for (sum, word) in self.sum.iter_mut().zip(outer) {
                *sum ^= word;
            }
        }
        wipe(&mut block);
        self.left -= rounds;
        self.left == 0
    }

    /// The rounds still to do.
    pub fn left(&self) -> u32 {
        self.left
    }

    /// The result (once [`run`](Self::run) has said it's finished).
    pub fn result(&self) -> [u8; 32] {
        let mut out = [0u8; 32];
        for (bytes, word) in out.chunks_mut(4).zip(self.sum) {
            bytes.copy_from_slice(&word.to_be_bytes());
        }
        out
    }
}

impl Drop for Pbkdf2 {
    fn drop(&mut self) {
        for words in [&mut self.inner, &mut self.outer, &mut self.last, &mut self.sum] {
            wipe(words);
        }
    }
}

/// Zeroes what came from the password, in a way the compiler keeps.
fn wipe(words: &mut [u32]) {
    for word in words {
        // SAFETY: a valid, aligned pointer to one of the words.
        unsafe { core::ptr::write_volatile(word, 0) };
    }
}

fn wipe_bytes(bytes: &mut [u8]) {
    for byte in bytes {
        // SAFETY: as in `wipe`.
        unsafe { core::ptr::write_volatile(byte, 0) };
    }
}

/// SHA-256's constants, 16-byte aligned for the SHA routine.
#[repr(C, align(16))]
struct Aligned([u32; 64]);

static K: Aligned = Aligned(K256);

#[cfg(target_arch = "x86_64")]
unsafe extern "sysv64" {
    /// SHA-256 of one block, given as its 16 words, on `state` (a to h).
    fn genesis_tls_sha256_ni(state: *mut u32, words: *const u32, k: *const u32);
}

// The block routine (System V calling convention: state in rdi, words in
// rsi, the constants in rdx), as Intel describes for its SHA extensions.
// The instructions work on the state as two halves, A B E F and C D G H,
// four rounds per pair of `sha256rnds2` (the second taking the upper half
// of xmm0), while `sha256msg1` and `sha256msg2` work out the next words.
// The words come in as numbers already (not bytes), so there's no byte
// swapping.
#[cfg(target_arch = "x86_64")]
core::arch::global_asm!(
    ".globl genesis_tls_sha256_ni",
    "genesis_tls_sha256_ni:",
    "movdqu xmm1, [rdi]", // a b c d (a in the lowest lane)
    "movdqu xmm2, [rdi + 16]", // e f g h
    "pshufd xmm7, xmm1, 0xB1", // high to low: C D A B
    "pshufd xmm2, xmm2, 0x1B", // E F G H
    "movdqa xmm1, xmm7",
    "palignr xmm1, xmm2, 8", // A B E F
    "pblendw xmm2, xmm7, 0xF0", // C D G H
    "movdqa xmm8, xmm1",
    "movdqa xmm9, xmm2",
    // Rounds 0 to 3
    "movdqu xmm3, [rsi + 0]",
    "movdqa xmm0, xmm3",
    "paddd xmm0, [rdx + 0]",
    "sha256rnds2 xmm2, xmm1, xmm0",
    "pshufd xmm0, xmm0, 0x0E",
    "sha256rnds2 xmm1, xmm2, xmm0",
    // Rounds 4 to 7
    "movdqu xmm4, [rsi + 16]",
    "movdqa xmm0, xmm4",
    "paddd xmm0, [rdx + 16]",
    "sha256rnds2 xmm2, xmm1, xmm0",
    "pshufd xmm0, xmm0, 0x0E",
    "sha256rnds2 xmm1, xmm2, xmm0",
    "sha256msg1 xmm3, xmm4",
    // Rounds 8 to 11
    "movdqu xmm5, [rsi + 32]",
    "movdqa xmm0, xmm5",
    "paddd xmm0, [rdx + 32]",
    "sha256rnds2 xmm2, xmm1, xmm0",
    "pshufd xmm0, xmm0, 0x0E",
    "sha256rnds2 xmm1, xmm2, xmm0",
    "sha256msg1 xmm4, xmm5",
    // Rounds 12 to 15
    "movdqu xmm6, [rsi + 48]",
    "movdqa xmm0, xmm6",
    "paddd xmm0, [rdx + 48]",
    "sha256rnds2 xmm2, xmm1, xmm0",
    "movdqa xmm7, xmm6",
    "palignr xmm7, xmm5, 4",
    "paddd xmm3, xmm7",
    "sha256msg2 xmm3, xmm6",
    "pshufd xmm0, xmm0, 0x0E",
    "sha256rnds2 xmm1, xmm2, xmm0",
    "sha256msg1 xmm5, xmm6",
    // Rounds 16 to 19
    "movdqa xmm0, xmm3",
    "paddd xmm0, [rdx + 64]",
    "sha256rnds2 xmm2, xmm1, xmm0",
    "movdqa xmm7, xmm3",
    "palignr xmm7, xmm6, 4",
    "paddd xmm4, xmm7",
    "sha256msg2 xmm4, xmm3",
    "pshufd xmm0, xmm0, 0x0E",
    "sha256rnds2 xmm1, xmm2, xmm0",
    "sha256msg1 xmm6, xmm3",
    // Rounds 20 to 23
    "movdqa xmm0, xmm4",
    "paddd xmm0, [rdx + 80]",
    "sha256rnds2 xmm2, xmm1, xmm0",
    "movdqa xmm7, xmm4",
    "palignr xmm7, xmm3, 4",
    "paddd xmm5, xmm7",
    "sha256msg2 xmm5, xmm4",
    "pshufd xmm0, xmm0, 0x0E",
    "sha256rnds2 xmm1, xmm2, xmm0",
    "sha256msg1 xmm3, xmm4",
    // Rounds 24 to 27
    "movdqa xmm0, xmm5",
    "paddd xmm0, [rdx + 96]",
    "sha256rnds2 xmm2, xmm1, xmm0",
    "movdqa xmm7, xmm5",
    "palignr xmm7, xmm4, 4",
    "paddd xmm6, xmm7",
    "sha256msg2 xmm6, xmm5",
    "pshufd xmm0, xmm0, 0x0E",
    "sha256rnds2 xmm1, xmm2, xmm0",
    "sha256msg1 xmm4, xmm5",
    // Rounds 28 to 31
    "movdqa xmm0, xmm6",
    "paddd xmm0, [rdx + 112]",
    "sha256rnds2 xmm2, xmm1, xmm0",
    "movdqa xmm7, xmm6",
    "palignr xmm7, xmm5, 4",
    "paddd xmm3, xmm7",
    "sha256msg2 xmm3, xmm6",
    "pshufd xmm0, xmm0, 0x0E",
    "sha256rnds2 xmm1, xmm2, xmm0",
    "sha256msg1 xmm5, xmm6",
    // Rounds 32 to 35
    "movdqa xmm0, xmm3",
    "paddd xmm0, [rdx + 128]",
    "sha256rnds2 xmm2, xmm1, xmm0",
    "movdqa xmm7, xmm3",
    "palignr xmm7, xmm6, 4",
    "paddd xmm4, xmm7",
    "sha256msg2 xmm4, xmm3",
    "pshufd xmm0, xmm0, 0x0E",
    "sha256rnds2 xmm1, xmm2, xmm0",
    "sha256msg1 xmm6, xmm3",
    // Rounds 36 to 39
    "movdqa xmm0, xmm4",
    "paddd xmm0, [rdx + 144]",
    "sha256rnds2 xmm2, xmm1, xmm0",
    "movdqa xmm7, xmm4",
    "palignr xmm7, xmm3, 4",
    "paddd xmm5, xmm7",
    "sha256msg2 xmm5, xmm4",
    "pshufd xmm0, xmm0, 0x0E",
    "sha256rnds2 xmm1, xmm2, xmm0",
    "sha256msg1 xmm3, xmm4",
    // Rounds 40 to 43
    "movdqa xmm0, xmm5",
    "paddd xmm0, [rdx + 160]",
    "sha256rnds2 xmm2, xmm1, xmm0",
    "movdqa xmm7, xmm5",
    "palignr xmm7, xmm4, 4",
    "paddd xmm6, xmm7",
    "sha256msg2 xmm6, xmm5",
    "pshufd xmm0, xmm0, 0x0E",
    "sha256rnds2 xmm1, xmm2, xmm0",
    "sha256msg1 xmm4, xmm5",
    // Rounds 44 to 47
    "movdqa xmm0, xmm6",
    "paddd xmm0, [rdx + 176]",
    "sha256rnds2 xmm2, xmm1, xmm0",
    "movdqa xmm7, xmm6",
    "palignr xmm7, xmm5, 4",
    "paddd xmm3, xmm7",
    "sha256msg2 xmm3, xmm6",
    "pshufd xmm0, xmm0, 0x0E",
    "sha256rnds2 xmm1, xmm2, xmm0",
    "sha256msg1 xmm5, xmm6",
    // Rounds 48 to 51
    "movdqa xmm0, xmm3",
    "paddd xmm0, [rdx + 192]",
    "sha256rnds2 xmm2, xmm1, xmm0",
    "movdqa xmm7, xmm3",
    "palignr xmm7, xmm6, 4",
    "paddd xmm4, xmm7",
    "sha256msg2 xmm4, xmm3",
    "pshufd xmm0, xmm0, 0x0E",
    "sha256rnds2 xmm1, xmm2, xmm0",
    "sha256msg1 xmm6, xmm3",
    // Rounds 52 to 55
    "movdqa xmm0, xmm4",
    "paddd xmm0, [rdx + 208]",
    "sha256rnds2 xmm2, xmm1, xmm0",
    "movdqa xmm7, xmm4",
    "palignr xmm7, xmm3, 4",
    "paddd xmm5, xmm7",
    "sha256msg2 xmm5, xmm4",
    "pshufd xmm0, xmm0, 0x0E",
    "sha256rnds2 xmm1, xmm2, xmm0",
    // Rounds 56 to 59
    "movdqa xmm0, xmm5",
    "paddd xmm0, [rdx + 224]",
    "sha256rnds2 xmm2, xmm1, xmm0",
    "movdqa xmm7, xmm5",
    "palignr xmm7, xmm4, 4",
    "paddd xmm6, xmm7",
    "sha256msg2 xmm6, xmm5",
    "pshufd xmm0, xmm0, 0x0E",
    "sha256rnds2 xmm1, xmm2, xmm0",
    // Rounds 60 to 63
    "movdqa xmm0, xmm6",
    "paddd xmm0, [rdx + 240]",
    "sha256rnds2 xmm2, xmm1, xmm0",
    "pshufd xmm0, xmm0, 0x0E",
    "sha256rnds2 xmm1, xmm2, xmm0",
    // Adding the state it came in with, and back to a..h
    "paddd xmm1, xmm8",
    "paddd xmm2, xmm9",
    "pshufd xmm1, xmm1, 0x1B", // F E B A
    "pshufd xmm2, xmm2, 0xB1", // D C H G
    "movdqa xmm7, xmm1",
    "pblendw xmm1, xmm2, 0xF0", // D C B A
    "palignr xmm2, xmm7, 8", // H G F E
    "movdqu [rdi], xmm1",
    "movdqu [rdi + 16], xmm2",
    // Nothing of it left in the vector registers
    "pxor xmm0, xmm0",
    "pxor xmm1, xmm1",
    "pxor xmm2, xmm2",
    "pxor xmm3, xmm3",
    "pxor xmm4, xmm4",
    "pxor xmm5, xmm5",
    "pxor xmm6, xmm6",
    "pxor xmm7, xmm7",
    "pxor xmm8, xmm8",
    "pxor xmm9, xmm9",
    "ret",
);

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hex;

    fn pbkdf2(password: &[u8], salt: &[u8], rounds: u32) -> alloc::vec::Vec<u8> {
        let mut work = Pbkdf2::new(password, salt, rounds);
        assert!(work.run(u32::MAX));
        work.result().to_vec()
    }

    /// Ones worked out by Python's hashlib.pbkdf2_hmac.
    const KNOWN: [(&[u8], &[u8], u32, &str); 4] = [
        (b"password", b"salt", 1, "120fb6cffcf8b32c43e7225256c4f837a86548c92ccc35480805987cb70be17b"),
        (b"password", b"salt", 2, "ae4d0c95af6b46d32d0adff928f06dd02a303f8ef3c251dfd6e2d85a95474c43"),
        (b"password", b"salt", 4096, "c5e478d59288c841aa530db6845c4c8d962893a001ce4e11a4963873aa98134a"),
        (
            b"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
            b"pepper and a longer salt than usual, past one block of sixty-four bytes",
            1000,
            "30e5f500a714963352574b7ad6ddf004ed4e008279c36d6e6168a06193c96f6b",
        ),
    ];

    #[test]
    fn known_answers() {
        for (password, salt, rounds, expected) in KNOWN {
            assert_eq!(pbkdf2(password, salt, rounds), hex(expected), "{rounds} rounds");
        }
        // In steps of any size, the same.
        let mut work = Pbkdf2::new(b"password", b"salt", 4096);
        let mut steps = 1;
        while !work.run(7) {
            steps += 1;
        }
        assert_eq!(steps, 4095_u32.div_ceil(7));
        assert_eq!(work.left(), 0);
        assert_eq!(work.result().to_vec(), hex(KNOWN[2].3));
    }

    fn has_ni() -> bool {
        std::is_x86_feature_detected!("sha") && std::is_x86_feature_detected!("sse4.1") && std::is_x86_feature_detected!("ssse3")
    }

    #[test]
    fn sha_instructions_give_the_same() {
        if !has_ni() {
            std::eprintln!("This processor has no SHA instructions: not tested.");
            return;
        }
        // Single blocks, from random states and words.
        let mut seed = 0x9e3779b97f4a7c15u64;
        let mut next = || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed as u32
        };
        for _ in 0..20_000 {
            let mut state = [0u32; 8].map(|_| next());
            let words = [0u32; 16].map(|_| next());
            let mut expected = state;
            compress_words(&mut expected, &words);
            unsafe { genesis_tls_sha256_ni(state.as_mut_ptr(), words.as_ptr(), K.0.as_ptr()) };
            assert_eq!(state, expected);
        }
        // Whole PBKDF2s, in steps.
        for (password, salt, rounds, expected) in KNOWN {
            let mut work = Pbkdf2::new(password, salt, rounds);
            while !unsafe { work.run_ni(100) } {}
            assert_eq!(work.result().to_vec(), hex(expected), "{rounds} rounds");
        }
    }

    /// How long a sign-in's worth takes each way:
    ///   cargo test -p genesis-tls --release -- --ignored --nocapture speed
    #[test]
    #[ignore]
    fn speed() {
        let expected = hex("ab068d1067e8236369980faf7dadd48d6549768126ab88a893398cd14909c49e");
        let started = std::time::Instant::now();
        assert_eq!(pbkdf2(b"", b"0123456789abcdef", 600_000), expected);
        std::eprintln!("600,000 rounds in plain Rust: {:?}", started.elapsed());
        if has_ni() {
            let started = std::time::Instant::now();
            let mut work = Pbkdf2::new(b"", b"0123456789abcdef", 600_000);
            while !unsafe { work.run_ni(512) } {}
            assert_eq!(work.result().to_vec(), expected);
            std::eprintln!("600,000 rounds with SHA instructions: {:?}", started.elapsed());
        }
    }
}
