//! BigInt: whole numbers of any size (`123n`), kept as a sign and 32-bit
//! limbs (least significant first), with arithmetic, comparisons, shifts,
//! bitwise operations (as two's complement, as JavaScript defines them)
//! and conversion to and from text and numbers.

use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;
use core::cmp::Ordering;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BigInt {
    pub negative: bool,
    /// Least significant first, no zero limbs at the top (zero is empty).
    pub limbs: Vec<u32>,
}

fn trim(limbs: &mut Vec<u32>) {
    while limbs.last() == Some(&0) {
        limbs.pop();
    }
}

fn cmp_mag(a: &[u32], b: &[u32]) -> Ordering {
    if a.len() != b.len() {
        return a.len().cmp(&b.len());
    }
    for i in (0..a.len()).rev() {
        if a[i] != b[i] {
            return a[i].cmp(&b[i]);
        }
    }
    Ordering::Equal
}

fn add_mag(a: &[u32], b: &[u32]) -> Vec<u32> {
    let (long, short) = if a.len() >= b.len() { (a, b) } else { (b, a) };
    let mut out = Vec::with_capacity(long.len() + 1);
    let mut carry = 0u64;
    for i in 0..long.len() {
        let sum = long[i] as u64 + *short.get(i).unwrap_or(&0) as u64 + carry;
        out.push(sum as u32);
        carry = sum >> 32;
    }
    if carry > 0 {
        out.push(carry as u32);
    }
    out
}

/// a - b, for |a| >= |b|.
fn sub_mag(a: &[u32], b: &[u32]) -> Vec<u32> {
    let mut out = Vec::with_capacity(a.len());
    let mut borrow = 0i64;
    for i in 0..a.len() {
        let mut diff = a[i] as i64 - *b.get(i).unwrap_or(&0) as i64 - borrow;
        borrow = 0;
        if diff < 0 {
            diff += 1 << 32;
            borrow = 1;
        }
        out.push(diff as u32);
    }
    trim(&mut out);
    out
}

fn mul_mag(a: &[u32], b: &[u32]) -> Vec<u32> {
    if a.is_empty() || b.is_empty() {
        return Vec::new();
    }
    let mut out = vec![0u32; a.len() + b.len()];
    for (i, &x) in a.iter().enumerate() {
        let mut carry = 0u64;
        for (j, &y) in b.iter().enumerate() {
            let t = out[i + j] as u64 + x as u64 * y as u64 + carry;
            out[i + j] = t as u32;
            carry = t >> 32;
        }
        let mut k = i + b.len();
        while carry > 0 {
            let t = out[k] as u64 + carry;
            out[k] = t as u32;
            carry = t >> 32;
            k += 1;
        }
    }
    trim(&mut out);
    out
}

/// Divides by a single limb: (quotient, remainder).
fn div_small(a: &[u32], d: u32) -> (Vec<u32>, u32) {
    let mut out = vec![0u32; a.len()];
    let mut rem = 0u64;
    for i in (0..a.len()).rev() {
        let cur = (rem << 32) | a[i] as u64;
        out[i] = (cur / d as u64) as u32;
        rem = cur % d as u64;
    }
    trim(&mut out);
    (out, rem as u32)
}

/// Knuth's algorithm D: (quotient, remainder) of magnitudes.
fn div_mag(a: &[u32], b: &[u32]) -> (Vec<u32>, Vec<u32>) {
    if cmp_mag(a, b) == Ordering::Less {
        return (Vec::new(), a.to_vec());
    }
    if b.len() == 1 {
        let (q, r) = div_small(a, b[0]);
        return (q, if r == 0 { Vec::new() } else { vec![r] });
    }
    let shift = b[b.len() - 1].leading_zeros();
    let b = shl_mag(b, shift as usize);
    let mut a = shl_mag(a, shift as usize);
    if a.len() == a.len() {
        a.push(0);
    }
    let n = b.len();
    let m = a.len() - n - 1;
    let mut q = vec![0u32; m + 1];
    let top = b[n - 1] as u64;
    let second = b[n - 2] as u64;
    for j in (0..=m).rev() {
        let num = ((a[j + n] as u64) << 32) | a[j + n - 1] as u64;
        let mut qhat = num / top;
        let mut rhat = num % top;
        while qhat >= 1 << 32 || qhat * second > ((rhat << 32) | a[j + n - 2] as u64) {
            qhat -= 1;
            rhat += top;
            if rhat >= 1 << 32 {
                break;
            }
        }
        // a[j..j+n+1] -= qhat * b
        let mut borrow = 0i64;
        let mut carry = 0u64;
        for i in 0..n {
            let p = qhat * b[i] as u64 + carry;
            carry = p >> 32;
            let t = a[i + j] as i64 - borrow - (p & 0xFFFF_FFFF) as i64;
            a[i + j] = t as u32;
            borrow = if t < 0 { 1 } else { 0 };
        }
        let t = a[j + n] as i64 - borrow - carry as i64;
        a[j + n] = t as u32;
        if t < 0 {
            // Added back once: qhat was one too big.
            qhat -= 1;
            let mut carry = 0u64;
            for i in 0..n {
                let s = a[i + j] as u64 + b[i] as u64 + carry;
                a[i + j] = s as u32;
                carry = s >> 32;
            }
            a[j + n] = a[j + n].wrapping_add(carry as u32);
        }
        q[j] = qhat as u32;
    }
    trim(&mut q);
    a.truncate(n);
    let mut r = shr_mag(&a, shift as usize);
    trim(&mut r);
    (q, r)
}

fn shl_mag(a: &[u32], bits: usize) -> Vec<u32> {
    if a.is_empty() {
        return Vec::new();
    }
    let (words, bits) = (bits / 32, bits % 32);
    let mut out = vec![0u32; words];
    if bits == 0 {
        out.extend_from_slice(a);
    } else {
        let mut carry = 0u32;
        for &x in a {
            out.push((x << bits) | carry);
            carry = x >> (32 - bits);
        }
        if carry > 0 {
            out.push(carry);
        }
    }
    trim(&mut out);
    out
}

fn shr_mag(a: &[u32], bits: usize) -> Vec<u32> {
    let (words, bits) = (bits / 32, bits % 32);
    if words >= a.len() {
        return Vec::new();
    }
    let a = &a[words..];
    let mut out = Vec::with_capacity(a.len());
    if bits == 0 {
        out.extend_from_slice(a);
    } else {
        for i in 0..a.len() {
            let high = if i + 1 < a.len() { a[i + 1] << (32 - bits) } else { 0 };
            out.push((a[i] >> bits) | high);
        }
    }
    trim(&mut out);
    out
}

impl BigInt {
    pub fn zero() -> BigInt {
        BigInt { negative: false, limbs: Vec::new() }
    }

    fn make(negative: bool, mut limbs: Vec<u32>) -> BigInt {
        trim(&mut limbs);
        let negative = negative && !limbs.is_empty();
        BigInt { negative, limbs }
    }

    pub fn from_i64(n: i64) -> BigInt {
        let m = n.unsigned_abs();
        BigInt::make(n < 0, vec![m as u32, (m >> 32) as u32])
    }

    pub fn from_u64(n: u64) -> BigInt {
        BigInt::make(false, vec![n as u32, (n >> 32) as u32])
    }

    /// An integral number (the caller checks it's whole and finite).
    pub fn from_f64(n: f64) -> BigInt {
        let negative = n < 0.0;
        let n = n.abs();
        if n < 18446744073709551616.0 {
            let mut b = BigInt::from_u64(n as u64);
            b.negative = negative && !b.limbs.is_empty();
            return b;
        }
        let bits = n.to_bits();
        let exponent = ((bits >> 52) & 0x7FF) as i64 - 1075;
        let mantissa = (bits & ((1 << 52) - 1)) | (1 << 52);
        let m = BigInt::from_u64(mantissa);
        let mut out = BigInt::make(false, shl_mag(&m.limbs, exponent as usize));
        out.negative = negative;
        out
    }

    pub fn is_zero(&self) -> bool {
        self.limbs.is_empty()
    }

    /// The nearest number.
    pub fn to_f64(&self) -> f64 {
        if self.limbs.is_empty() {
            return 0.0;
        }
        let bits = self.limbs.len() * 32 - self.limbs.last().unwrap().leading_zeros() as usize;
        let value = if bits <= 64 {
            let mut v = 0u64;
            for (i, &l) in self.limbs.iter().enumerate() {
                v |= (l as u64) << (32 * i);
            }
            v as f64
        } else if bits > 1100 {
            f64::INFINITY
        } else {
            // The top 64 bits (with a sticky bit for the rest), scaled.
            let shift = bits - 64;
            let top = shr_mag(&self.limbs, shift);
            let mut v = 0u64;
            for (i, &l) in top.iter().enumerate().take(2) {
                v |= (l as u64) << (32 * i);
            }
            let rest_nonzero = shl_mag(&top, shift) != self.limbs;
            if rest_nonzero {
                v |= 1;
            }
            (v as f64) * libm::pow(2.0, shift as f64)
        };
        if self.negative { -value } else { value }
    }

    pub fn to_i64_wrapping(&self) -> i64 {
        let mut v = 0u64;
        for (i, &l) in self.limbs.iter().enumerate().take(2) {
            v |= (l as u64) << (32 * i);
        }
        if self.negative { (v as i64).wrapping_neg() } else { v as i64 }
    }

    pub fn to_u64_wrapping(&self) -> u64 {
        self.to_i64_wrapping() as u64
    }

    pub fn neg(&self) -> BigInt {
        BigInt::make(!self.negative, self.limbs.clone())
    }

    pub fn add(&self, other: &BigInt) -> BigInt {
        if self.negative == other.negative {
            return BigInt::make(self.negative, add_mag(&self.limbs, &other.limbs));
        }
        match cmp_mag(&self.limbs, &other.limbs) {
            Ordering::Less => BigInt::make(other.negative, sub_mag(&other.limbs, &self.limbs)),
            _ => BigInt::make(self.negative, sub_mag(&self.limbs, &other.limbs)),
        }
    }

    pub fn sub(&self, other: &BigInt) -> BigInt {
        self.add(&other.neg())
    }

    pub fn mul(&self, other: &BigInt) -> BigInt {
        BigInt::make(self.negative != other.negative, mul_mag(&self.limbs, &other.limbs))
    }

    /// Truncating division and remainder; None when dividing by zero.
    pub fn div_rem(&self, other: &BigInt) -> Option<(BigInt, BigInt)> {
        if other.is_zero() {
            return None;
        }
        let (q, r) = div_mag(&self.limbs, &other.limbs);
        Some((BigInt::make(self.negative != other.negative, q), BigInt::make(self.negative, r)))
    }

    pub fn pow(&self, exponent: u32) -> BigInt {
        let mut result = BigInt::from_i64(1);
        let mut base = self.clone();
        let mut e = exponent;
        while e > 0 {
            if e & 1 == 1 {
                result = result.mul(&base);
            }
            e >>= 1;
            if e > 0 {
                base = base.mul(&base);
            }
        }
        result
    }

    pub fn shl(&self, bits: i64) -> BigInt {
        if bits < 0 {
            return self.shr(-bits);
        }
        BigInt::make(self.negative, shl_mag(&self.limbs, bits as usize))
    }

    /// Arithmetic shift right (rounds towards minus infinity).
    pub fn shr(&self, bits: i64) -> BigInt {
        if bits < 0 {
            return self.shl(-bits);
        }
        let shifted = shr_mag(&self.limbs, bits as usize);
        if self.negative {
            // floor: if any bit shifted out was set, add one to magnitude.
            let back = shl_mag(&shifted, bits as usize);
            let lost = back != self.limbs;
            let mag = if lost { add_mag(&shifted, &[1]) } else { shifted };
            return BigInt::make(true, mag);
        }
        BigInt::make(false, shifted)
    }

    pub fn cmp(&self, other: &BigInt) -> Ordering {
        match (self.negative, other.negative) {
            (false, true) => Ordering::Greater,
            (true, false) => Ordering::Less,
            (false, false) => cmp_mag(&self.limbs, &other.limbs),
            (true, true) => cmp_mag(&other.limbs, &self.limbs),
        }
    }

    /// Compares with a number (NaN compares as None).
    pub fn cmp_f64(&self, n: f64) -> Option<Ordering> {
        if n.is_nan() {
            return None;
        }
        if n.is_infinite() {
            return Some(if n > 0.0 { Ordering::Less } else { Ordering::Greater });
        }
        let whole = libm::trunc(n);
        let ordering = self.cmp(&BigInt::from_f64(whole));
        if ordering == Ordering::Equal && whole != n {
            return Some(if n > whole { Ordering::Less } else { Ordering::Greater });
        }
        Some(ordering)
    }

    /// Two's complement limbs, `len` long.
    fn twos(&self, len: usize) -> Vec<u32> {
        let mut out = self.limbs.clone();
        out.resize(len, 0);
        if self.negative {
            for l in out.iter_mut() {
                *l = !*l;
            }
            for l in out.iter_mut() {
                let (v, overflow) = l.overflowing_add(1);
                *l = v;
                if !overflow {
                    break;
                }
            }
        }
        out
    }

    fn from_twos(mut limbs: Vec<u32>) -> BigInt {
        let negative = limbs.last().is_some_and(|&l| l & 0x8000_0000 != 0);
        if negative {
            for l in limbs.iter_mut() {
                *l = !*l;
            }
            for l in limbs.iter_mut() {
                let (v, overflow) = l.overflowing_add(1);
                *l = v;
                if !overflow {
                    break;
                }
            }
        }
        BigInt::make(negative, limbs)
    }

    fn bitwise(&self, other: &BigInt, op: impl Fn(u32, u32) -> u32) -> BigInt {
        let len = self.limbs.len().max(other.limbs.len()) + 1;
        let (a, b) = (self.twos(len), other.twos(len));
        BigInt::from_twos(a.iter().zip(&b).map(|(&x, &y)| op(x, y)).collect())
    }

    pub fn and(&self, other: &BigInt) -> BigInt {
        self.bitwise(other, |a, b| a & b)
    }

    pub fn or(&self, other: &BigInt) -> BigInt {
        self.bitwise(other, |a, b| a | b)
    }

    pub fn xor(&self, other: &BigInt) -> BigInt {
        self.bitwise(other, |a, b| a ^ b)
    }

    pub fn not(&self) -> BigInt {
        // ~x == -x - 1
        self.neg().sub(&BigInt::from_i64(1))
    }

    /// `BigInt.asUintN(bits, x)`.
    pub fn as_uint_n(&self, bits: u32) -> BigInt {
        let words = (bits as usize).div_ceil(32);
        let mut limbs = self.twos(words.max(self.limbs.len()) + 1);
        limbs.truncate(words);
        if bits % 32 != 0
            && let Some(last) = limbs.last_mut()
        {
            *last &= (1u32 << (bits % 32)) - 1;
        }
        BigInt::make(false, limbs)
    }

    /// `BigInt.asIntN(bits, x)`.
    pub fn as_int_n(&self, bits: u32) -> BigInt {
        if bits == 0 {
            return BigInt::zero();
        }
        let unsigned = self.as_uint_n(bits);
        let top = (bits - 1) as usize;
        let set = unsigned.limbs.get(top / 32).is_some_and(|&l| l & (1 << (top % 32)) != 0);
        if set { unsigned.sub(&BigInt::from_i64(1).shl(bits as i64)) } else { unsigned }
    }

    pub fn to_string_radix(&self, radix: u32) -> String {
        if self.limbs.is_empty() {
            return String::from("0");
        }
        let mut digits = Vec::new();
        let mut mag = self.limbs.clone();
        // Peel off as many digits at a time as fit in a limb.
        let mut chunk = radix;
        let mut per = 1;
        while (chunk as u64) * (radix as u64) < (1u64 << 32) {
            chunk *= radix;
            per += 1;
        }
        while !mag.is_empty() {
            let (q, mut r) = div_small(&mag, chunk);
            mag = q;
            for _ in 0..per {
                digits.push(core::char::from_digit(r % radix, radix).unwrap());
                r /= radix;
                if mag.is_empty() && r == 0 {
                    break;
                }
            }
        }
        while digits.len() > 1 && digits.last() == Some(&'0') {
            digits.pop();
        }
        if self.negative {
            digits.push('-');
        }
        digits.iter().rev().collect()
    }

    /// Digits in `radix` (no sign, no prefix); None if any isn't one.
    pub fn parse_radix(text: &str, radix: u32) -> Option<BigInt> {
        if text.is_empty() {
            return None;
        }
        let mut limbs: Vec<u32> = Vec::new();
        for c in text.chars() {
            if c == '_' {
                continue;
            }
            let d = c.to_digit(radix)?;
            // limbs = limbs * radix + d
            let mut carry = d as u64;
            for l in limbs.iter_mut() {
                let t = *l as u64 * radix as u64 + carry;
                *l = t as u32;
                carry = t >> 32;
            }
            if carry > 0 {
                limbs.push(carry as u32);
            }
        }
        Some(BigInt::make(false, limbs))
    }

    /// `BigInt("...")`: decimal, or 0x/0o/0b, with a sign for decimal,
    /// spaces around; None if it isn't one.
    pub fn parse(text: &str) -> Option<BigInt> {
        let text = text.trim_matches(|c: char| c.is_whitespace() || c == '\u{FEFF}');
        if text.is_empty() {
            return Some(BigInt::zero());
        }
        let lower = text.get(..2).map(|p| p.to_ascii_lowercase());
        let radix = match lower.as_deref() {
            Some("0x") => 16,
            Some("0o") => 8,
            Some("0b") => 2,
            _ => 10,
        };
        if radix != 10 {
            let b = BigInt::parse_radix(&text[2..], radix)?;
            return if text[2..].contains('_') { None } else { Some(b) };
        }
        let (negative, digits) = match text.as_bytes()[0] {
            b'-' => (true, &text[1..]),
            b'+' => (false, &text[1..]),
            _ => (false, text),
        };
        if digits.contains('_') {
            return None;
        }
        let mut b = BigInt::parse_radix(digits, 10)?;
        b.negative = negative && !b.is_zero();
        Some(b)
    }

    pub fn hash(&self) -> u32 {
        let mut h: u32 = if self.negative { 0x1234_5678 } else { 0x8765_4321 };
        for &l in &self.limbs {
            h = (h ^ l).wrapping_mul(0x0100_0193);
        }
        h | 1
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn big(text: &str) -> BigInt {
        BigInt::parse(text).unwrap()
    }

    #[test]
    fn arithmetic() {
        let a = big("123456789012345678901234567890");
        let b = big("987654321098765432109876543210");
        assert_eq!(a.add(&b).to_string_radix(10), "1111111110111111111011111111100");
        assert_eq!(a.sub(&b).to_string_radix(10), "-864197532086419753208641975320");
        assert_eq!(a.mul(&b).to_string_radix(10), "121932631137021795226185032733622923332237463801111263526900");
        let (q, r) = b.div_rem(&a).unwrap();
        assert_eq!((q.to_string_radix(10), r.to_string_radix(10)), ("8".into(), "9000000000900000000090".into()));
        let (q, r) = big("-7").div_rem(&big("2")).unwrap();
        assert_eq!((q.to_string_radix(10), r.to_string_radix(10)), ("-3".into(), "-1".into()));
        assert_eq!(big("2").pow(100).to_string_radix(10), "1267650600228229401496703205376");
        assert_eq!(big("255").to_string_radix(16), "ff");
        assert_eq!(big("-5").shr(1).to_string_radix(10), "-3");
        assert_eq!(big("-1").and(&big("255")).to_string_radix(10), "255");
        assert_eq!(big("5").not().to_string_radix(10), "-6");
        assert_eq!(big("-1").as_uint_n(64).to_string_radix(10), "18446744073709551615");
        assert_eq!(big("255").as_int_n(8).to_string_radix(10), "-1");
        assert_eq!(big("9007199254740993").to_f64(), 9007199254740992.0);
        assert_eq!(BigInt::from_f64(1e30).to_string_radix(10), "1000000000000000019884624838656");
        let huge = big("2").pow(200);
        let (q, r) = huge.div_rem(&big("12345678901234567890123")).unwrap();
        assert_eq!(q.mul(&big("12345678901234567890123")).add(&r), huge);
    }
}
