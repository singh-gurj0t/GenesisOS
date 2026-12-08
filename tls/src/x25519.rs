//! X25519 (RFC 7748): the Diffie-Hellman key exchange on Curve25519 that
//! TLS 1.3 uses here. Numbers mod 2^255 - 19 are kept in five 51-bit
//! limbs; the Montgomery ladder runs the same steps whatever the key.

type Fe = [u64; 5];

const MASK: u64 = (1 << 51) - 1;

fn add(a: &Fe, b: &Fe) -> Fe {
    [a[0] + b[0], a[1] + b[1], a[2] + b[2], a[3] + b[3], a[4] + b[4]]
}

/// a - b, adding 2p first so nothing goes below zero.
fn sub(a: &Fe, b: &Fe) -> Fe {
    const TWO_P: Fe = [0xF_FFFF_FFFF_FFDA, 0xF_FFFF_FFFF_FFFE, 0xF_FFFF_FFFF_FFFE, 0xF_FFFF_FFFF_FFFE, 0xF_FFFF_FFFF_FFFE];
    carry([a[0] + TWO_P[0] - b[0], a[1] + TWO_P[1] - b[1], a[2] + TWO_P[2] - b[2], a[3] + TWO_P[3] - b[3], a[4] + TWO_P[4] - b[4]])
}

fn carry(mut a: Fe) -> Fe {
    for i in 0..4 {
        a[i + 1] += a[i] >> 51;
        a[i] &= MASK;
    }
    a[0] += 19 * (a[4] >> 51);
    a[4] &= MASK;
    a
}

fn mul(a: &Fe, b: &Fe) -> Fe {
    let m = |x: u64, y: u64| x as u128 * y as u128;
    let b19 = [b[1] * 19, b[2] * 19, b[3] * 19, b[4] * 19];
    let t = [
        m(a[0], b[0]) + m(a[1], b19[3]) + m(a[2], b19[2]) + m(a[3], b19[1]) + m(a[4], b19[0]),
        m(a[0], b[1]) + m(a[1], b[0]) + m(a[2], b19[3]) + m(a[3], b19[2]) + m(a[4], b19[1]),
        m(a[0], b[2]) + m(a[1], b[1]) + m(a[2], b[0]) + m(a[3], b19[3]) + m(a[4], b19[2]),
        m(a[0], b[3]) + m(a[1], b[2]) + m(a[2], b[1]) + m(a[3], b[0]) + m(a[4], b19[3]),
        m(a[0], b[4]) + m(a[1], b[3]) + m(a[2], b[2]) + m(a[3], b[1]) + m(a[4], b[0]),
    ];
    let mut r = [0u64; 5];
    let mut c = 0u128;
    for i in 0..5 {
        let v = t[i] + c;
        r[i] = (v as u64) & MASK;
        c = v >> 51;
    }
    r[0] += (c as u64) * 19;
    carry(r)
}

fn square(a: &Fe) -> Fe {
    mul(a, a)
}

/// a^(p - 2) = 1/a.
fn invert(a: &Fe) -> Fe {
    // p - 2 = 2^255 - 21: bits 254..5 all set, then 01011.
    let mut result = [1, 0, 0, 0, 0];
    for bit in (0..255).rev() {
        result = square(&result);
        let set = bit >= 5 || (0b01011 >> bit) & 1 == 1;
        if set {
            result = mul(&result, a);
        }
    }
    result
}

fn from_bytes(bytes: &[u8; 32]) -> Fe {
    let word = |i: usize| u64::from_le_bytes(bytes[i..i + 8].try_into().unwrap());
    [word(0) & MASK, (word(6) >> 3) & MASK, (word(12) >> 6) & MASK, (word(19) >> 1) & MASK, (word(24) >> 12) & MASK]
}

fn to_bytes(a: &Fe) -> [u8; 32] {
    // Carry twice, then subtract p if it's still p or more.
    let mut a = carry(carry(*a));
    let mut q = (a[0] + 19) >> 51;
    for limb in &a[1..] {
        q = (limb + q) >> 51;
    }
    a[0] += 19 * q;
    for i in 0..4 {
        a[i + 1] += a[i] >> 51;
        a[i] &= MASK;
    }
    a[4] &= MASK;
    let packed = [a[0] | a[1] << 51, a[1] >> 13 | a[2] << 38, a[2] >> 26 | a[3] << 25, a[3] >> 39 | a[4] << 12];
    let mut out = [0u8; 32];
    for (chunk, word) in out.chunks_mut(8).zip(packed) {
        chunk.copy_from_slice(&word.to_le_bytes());
    }
    out
}

/// Swaps a and b if `swap` is 1, the same way either way.
fn conditional_swap(a: &mut Fe, b: &mut Fe, swap: u64) {
    let mask = 0u64.wrapping_sub(swap);
    for i in 0..5 {
        let t = mask & (a[i] ^ b[i]);
        a[i] ^= t;
        b[i] ^= t;
    }
}

/// X25519: `scalar` times the point with x coordinate `u`.
pub fn x25519(scalar: &[u8; 32], u: &[u8; 32]) -> [u8; 32] {
    let mut k = *scalar;
    k[0] &= 248;
    k[31] &= 127;
    k[31] |= 64;
    let x1 = from_bytes(u);
    let (mut x2, mut z2, mut x3, mut z3) = ([1, 0, 0, 0, 0], [0; 5], x1, [1, 0, 0, 0, 0]);
    let mut swap = 0;
    for t in (0..255).rev() {
        let bit = ((k[t / 8] >> (t % 8)) & 1) as u64;
        swap ^= bit;
        conditional_swap(&mut x2, &mut x3, swap);
        conditional_swap(&mut z2, &mut z3, swap);
        swap = bit;
        let a = add(&x2, &z2);
        let aa = square(&a);
        let b = sub(&x2, &z2);
        let bb = square(&b);
        let e = sub(&aa, &bb);
        let c = add(&x3, &z3);
        let d = sub(&x3, &z3);
        let da = mul(&d, &a);
        let cb = mul(&c, &b);
        x3 = square(&add(&da, &cb));
        z3 = mul(&x1, &square(&sub(&da, &cb)));
        x2 = mul(&aa, &bb);
        z2 = mul(&e, &carry(add(&aa, &mul(&[121_665, 0, 0, 0, 0], &e))));
    }
    conditional_swap(&mut x2, &mut x3, swap);
    conditional_swap(&mut z2, &mut z3, swap);
    to_bytes(&mul(&x2, &invert(&z2)))
}

/// The public key for `secret`.
pub fn public_key(secret: &[u8; 32]) -> [u8; 32] {
    let mut base = [0u8; 32];
    base[0] = 9;
    x25519(secret, &base)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hex;

    fn bytes(text: &str) -> [u8; 32] {
        hex(text).try_into().unwrap()
    }

    #[test]
    fn rfc7748() {
        // Section 5.2.
        let out = x25519(&bytes("a546e36bf0527c9d3b16154b82465edd62144c0ac1fc5a18506a2244ba449ac4"), &bytes("e6db6867583030db3594c1a424b15f7c726624ec26b3353b10a903a6d0ab1c4c"));
        assert_eq!(out, bytes("c3da55379de9c6908e94ea4df28d084f32eccf03491c71f754b4075577a28552"));
        // Section 6.1: Alice and Bob.
        let alice = bytes("77076d0a7318a57d3c16c17251b26645df4c2f87ebc0992ab177fba51db92c2a");
        let bob = bytes("5dab087e624a8a4b79e17f8b83800ee66f3bb1292618b6fd1c2f8b27ff88e0eb");
        assert_eq!(public_key(&alice), bytes("8520f0098930a754748b7ddcb43ef75a0dbf3a0d26381af4eba4a98eaa9b4e6a"));
        assert_eq!(public_key(&bob), bytes("de9edb7d7b7dc1b4d35b61c2ece435373f8343c85b78674dadfc7e146f882b4f"));
        let shared = bytes("4a5d9d5ba4ce2de1728e3bf480350f25e07e21c947d19e3376f09b3c1e161742");
        assert_eq!(x25519(&alice, &public_key(&bob)), shared);
        assert_eq!(x25519(&bob, &public_key(&alice)), shared);
    }
}
