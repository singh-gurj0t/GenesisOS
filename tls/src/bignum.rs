//! Big unsigned integers, just what checking RSA and ECDSA signatures
//! needs: arithmetic modulo an odd number, done in Montgomery form (where
//! multiplying needs no division). Nothing here is secret, so it needn't
//! run in constant time.

use alloc::vec;
use alloc::vec::Vec;
use core::cmp::Ordering;

/// A number, as 64-bit limbs, least significant first.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Big(pub Vec<u64>);

impl Big {
    pub fn from_be_bytes(bytes: &[u8]) -> Big {
        let mut limbs = vec![0u64; bytes.len().div_ceil(8).max(1)];
        for (i, &byte) in bytes.iter().rev().enumerate() {
            limbs[i / 8] |= (byte as u64) << (8 * (i % 8));
        }
        Big(limbs).normalized()
    }

    pub fn from_hex(text: &str) -> Big {
        let digits: Vec<u8> = text.bytes().filter(|b| b.is_ascii_hexdigit()).collect();
        let mut bytes = Vec::new();
        let start = digits.len() % 2;
        if start == 1 {
            bytes.push((digits[0] as char).to_digit(16).unwrap() as u8);
        }
        for pair in digits[start..].chunks(2) {
            bytes.push(((pair[0] as char).to_digit(16).unwrap() * 16 + (pair[1] as char).to_digit(16).unwrap()) as u8);
        }
        Big::from_be_bytes(&bytes)
    }

    /// The low `length` bytes, most significant first.
    pub fn to_be_bytes(&self, length: usize) -> Vec<u8> {
        (0..length).rev().map(|i| self.0.get(i / 8).map_or(0, |limb| (limb >> (8 * (i % 8))) as u8)).collect()
    }

    fn normalized(mut self) -> Big {
        while self.0.len() > 1 && self.0.last() == Some(&0) {
            self.0.pop();
        }
        self
    }

    pub fn is_zero(&self) -> bool {
        self.0.iter().all(|&limb| limb == 0)
    }

    pub fn bits(&self) -> usize {
        let top = self.0.iter().rposition(|&limb| limb != 0);
        top.map_or(0, |i| i * 64 + 64 - self.0[i].leading_zeros() as usize)
    }

    pub fn bit(&self, i: usize) -> bool {
        self.0.get(i / 64).is_some_and(|limb| (limb >> (i % 64)) & 1 == 1)
    }

    /// `length` limbs, padded with zeros.
    fn limbs(&self, length: usize) -> Vec<u64> {
        let mut limbs = self.0.clone();
        limbs.resize(length, 0);
        limbs
    }
}

impl PartialOrd for Big {
    fn partial_cmp(&self, other: &Big) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for Big {
    fn cmp(&self, other: &Big) -> Ordering {
        let length = self.0.len().max(other.0.len());
        compare(&self.limbs(length), &other.limbs(length))
    }
}

/// Compares numbers with the same number of limbs.
fn compare(a: &[u64], b: &[u64]) -> Ordering {
    for i in (0..a.len()).rev() {
        match a[i].cmp(&b[i]) {
            Ordering::Equal => {}
            order => return order,
        }
    }
    Ordering::Equal
}

/// a -= b (same lengths); returns the borrow.
fn subtract(a: &mut [u64], b: &[u64]) -> bool {
    let mut borrow = false;
    for (x, &y) in a.iter_mut().zip(b) {
        let (difference, b1) = x.overflowing_sub(y);
        let (difference, b2) = difference.overflowing_sub(borrow as u64);
        *x = difference;
        borrow = b1 || b2;
    }
    borrow
}

/// a += b (same lengths); returns the carry.
fn add(a: &mut [u64], b: &[u64]) -> bool {
    let mut carry = false;
    for (x, &y) in a.iter_mut().zip(b) {
        let (sum, c1) = x.overflowing_add(y);
        let (sum, c2) = sum.overflowing_add(carry as u64);
        *x = sum;
        carry = c1 || c2;
    }
    carry
}

/// Arithmetic modulo an odd number n. Numbers in and out have as many
/// limbs as n, and "Montgomery form" means times R = 2^(64 limbs), mod n.
pub struct Modulus {
    pub n: Vec<u64>,
    /// -1/n mod 2^64.
    n0_inverse: u64,
    /// R² mod n, for going into Montgomery form.
    r2: Vec<u64>,
}

impl Modulus {
    pub fn new(n: &Big) -> Option<Modulus> {
        let n = n.clone().normalized();
        if n.0[0] & 1 == 0 || n.bits() < 2 {
            return None;
        }
        let n = n.0;
        // Newton's method doubles the correct bits each round: 1/n mod 2^64.
        let mut inverse = 1u64;
        for _ in 0..6 {
            inverse = inverse.wrapping_mul(2u64.wrapping_sub(n[0].wrapping_mul(inverse)));
        }
        // R² mod n, by doubling 1 that many times.
        let mut r2 = vec![0u64; n.len()];
        r2[0] = 1;
        for _ in 0..2 * 64 * n.len() {
            let copy = r2.clone();
            let carry = add(&mut r2, &copy);
            if carry || compare(&r2, &n) != Ordering::Less {
                subtract(&mut r2, &n);
            }
        }
        Some(Modulus { n0_inverse: inverse.wrapping_neg(), r2, n })
    }

    pub fn limbs(&self) -> usize {
        self.n.len()
    }

    /// `a` as this modulus's number of limbs, reduced mod n by subtracting
    /// (for numbers only a little bigger than n); `None` if it's far bigger.
    pub fn reduce(&self, a: &Big) -> Option<Vec<u64>> {
        if a.clone().normalized().0.len() > self.n.len() {
            return None;
        }
        let mut a = a.limbs(self.n.len());
        for _ in 0..4 {
            if compare(&a, &self.n) == Ordering::Less {
                return Some(a);
            }
            subtract(&mut a, &self.n);
        }
        None
    }

    /// a·b/R mod n (Montgomery multiplication, CIOS).
    pub fn mul(&self, a: &[u64], b: &[u64]) -> Vec<u64> {
        let s = self.n.len();
        let mut t = vec![0u64; s + 2];
        for &ai in a {
            let mut carry = 0u128;
            for j in 0..s {
                let sum = t[j] as u128 + ai as u128 * b[j] as u128 + carry;
                t[j] = sum as u64;
                carry = sum >> 64;
            }
            let sum = t[s] as u128 + carry;
            t[s] = sum as u64;
            t[s + 1] = (sum >> 64) as u64;
            let m = t[0].wrapping_mul(self.n0_inverse);
            let mut carry = (t[0] as u128 + m as u128 * self.n[0] as u128) >> 64;
            for j in 1..s {
                let sum = t[j] as u128 + m as u128 * self.n[j] as u128 + carry;
                t[j - 1] = sum as u64;
                carry = sum >> 64;
            }
            let sum = t[s] as u128 + carry;
            t[s - 1] = sum as u64;
            t[s] = t[s + 1] + (sum >> 64) as u64;
            t[s + 1] = 0;
        }
        let mut result = t[..s].to_vec();
        if t[s] != 0 || compare(&result, &self.n) != Ordering::Less {
            subtract(&mut result, &self.n);
        }
        result
    }

    pub fn to_montgomery(&self, a: &[u64]) -> Vec<u64> {
        self.mul(a, &self.r2)
    }

    pub fn from_montgomery(&self, a: &[u64]) -> Vec<u64> {
        let mut one = vec![0u64; self.n.len()];
        one[0] = 1;
        self.mul(a, &one)
    }

    /// 1 in Montgomery form.
    pub fn one(&self) -> Vec<u64> {
        let mut one = vec![0u64; self.n.len()];
        one[0] = 1;
        self.to_montgomery(&one)
    }

    pub fn add(&self, a: &[u64], b: &[u64]) -> Vec<u64> {
        let mut sum = a.to_vec();
        if add(&mut sum, b) || compare(&sum, &self.n) != Ordering::Less {
            subtract(&mut sum, &self.n);
        }
        sum
    }

    pub fn sub(&self, a: &[u64], b: &[u64]) -> Vec<u64> {
        let mut difference = a.to_vec();
        if subtract(&mut difference, b) {
            add(&mut difference, &self.n);
        }
        difference
    }

    /// base^exponent, base and result in Montgomery form.
    pub fn pow(&self, base: &[u64], exponent: &Big) -> Vec<u64> {
        let mut result = self.one();
        for i in (0..exponent.bits()).rev() {
            result = self.mul(&result, &result);
            if exponent.bit(i) {
                result = self.mul(&result, base);
            }
        }
        result
    }

    /// 1/a, for a prime modulus (Fermat: a^(n-2)), in Montgomery form.
    pub fn inverse(&self, a: &[u64]) -> Vec<u64> {
        let mut exponent = self.n.clone();
        let mut two = vec![0u64; self.n.len()];
        two[0] = 2;
        subtract(&mut exponent, &two);
        self.pow(a, &Big(exponent))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn modular_arithmetic() {
        // Mod 1000003 (prime): 123456^789 and inverses, worked out by hand
        // with plain u128 arithmetic.
        let p = 1_000_003u128;
        let m = Modulus::new(&Big(vec![p as u64])).unwrap();
        let mut expected = 1u128;
        for _ in 0..789 {
            expected = expected * 123_456 % p;
        }
        let base = m.to_montgomery(&[123_456]);
        assert_eq!(m.from_montgomery(&m.pow(&base, &Big(vec![789])))[0] as u128, expected);
        let inverse = m.from_montgomery(&m.inverse(&base))[0] as u128;
        assert_eq!(inverse * 123_456 % p, 1);
        // And with more than one limb: (2^64 + 5)·(2^70 + 3) mod a big prime
        // (2^127 - 1), against u128 arithmetic.
        let prime = Big(vec![u64::MAX, (1 << 63) - 1]);
        let m = Modulus::new(&prime).unwrap();
        let a = m.to_montgomery(&[5, 1]);
        let b = m.to_montgomery(&[3, 1 << 6]);
        let product = m.from_montgomery(&m.mul(&a, &b));
        let big_p = (1u128 << 127) - 1;
        let expected = mul_mod((1u128 << 64) + 5, (1u128 << 70) + 3, big_p);
        assert_eq!(product, vec![expected as u64, (expected >> 64) as u64]);
    }

    /// a·b mod p by doubling, for checking.
    fn mul_mod(a: u128, b: u128, p: u128) -> u128 {
        let (mut result, mut a, mut b) = (0u128, a % p, b);
        while b > 0 {
            if b & 1 == 1 {
                result = (result + a) % p;
            }
            a = (a * 2) % p;
            b >>= 1;
        }
        result
    }
}
