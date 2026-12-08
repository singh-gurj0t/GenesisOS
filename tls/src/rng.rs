//! A random number generator for keys: ChaCha20 run from a 256-bit key,
//! which is replaced from its own output every time ("fast key erasure"),
//! so what it gave out before can't be worked out from its state later.
//! Whoever owns it seeds it, and stirs in more entropy when there is some.

use crate::aead::chacha20_block;
use crate::sha2::Sha256;

pub struct Rng {
    key: [u8; 32],
}

impl Rng {
    /// A generator seeded with `entropy` (hashed, so it can be any length).
    pub fn new(entropy: &[u8]) -> Rng {
        Rng { key: Sha256::digest(entropy) }
    }

    /// Mixes in more entropy.
    pub fn stir(&mut self, entropy: &[u8]) {
        let mut hash = Sha256::new();
        hash.update(&self.key);
        hash.update(entropy);
        self.key = hash.finish();
    }

    pub fn fill(&mut self, out: &mut [u8]) {
        let nonce = [0u8; 12];
        let first = chacha20_block(&self.key, 0, &nonce);
        let next_key: [u8; 32] = first[..32].try_into().unwrap();
        let (head, rest) = out.split_at_mut(out.len().min(32));
        head.copy_from_slice(&first[32..32 + head.len()]);
        for (counter, chunk) in rest.chunks_mut(64).enumerate() {
            chunk.copy_from_slice(&chacha20_block(&self.key, counter as u32 + 1, &nonce)[..chunk.len()]);
        }
        self.key = next_key;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn never_repeats() {
        let mut rng = Rng::new(b"seed");
        let (mut a, mut b) = ([0u8; 100], [0u8; 100]);
        rng.fill(&mut a);
        rng.fill(&mut b);
        assert_ne!(a, b);
        assert_ne!(a, [0; 100]);
        // The same seed gives the same numbers.
        let mut again = Rng::new(b"seed");
        let mut c = [0u8; 100];
        again.fill(&mut c);
        assert_eq!(a, c);
    }
}
